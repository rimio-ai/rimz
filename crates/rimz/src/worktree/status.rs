//! Read-only checkout status combining live local git reads with the room's
//! `pr-state.json` cache.

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::Serialize;

use crate::disk::paths::RuntimePaths;
use crate::forge::pr_state::{
    PrLink, PrQueueFact, PrReview, PrStateCache, PrStateSnapshot, ProbeFailureReason, RepoProbe,
    SettledMergeability, TargetStamp, UNSUPPORTED_REPO_KEY, read_pr_state_cache,
};
use crate::forge::{ForgeCli, RemoteRepo};
use crate::store::snapshot::{StackPr, WorktreeCi, WorktreePrState};

use super::{Result, WorktreeErr, read_marker_from_checkout_metadata};

/// Read-only status of a git checkout, serializable to the `rimz worktree status --json`
/// contract and summarizable for human CLI output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CheckoutLaneStatus {
    checkout: CheckoutInfo,
    forge: Option<ForgeInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    forge_missing: Option<ForgeMissing>,
    pr: Option<PrStatus>,
    ci: Option<CiStatus>,
    freshness: FreshnessStatus,
}

/// Summary fields the CLI human renderer formats without exposing internal JSON sub-types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckoutLaneSummary<'a> {
    pub path: &'a Path,
    pub branch: Option<&'a str>,
    pub dirty: bool,
    pub pr: Option<(Option<u64>, WorktreePrState)>,
    pub ci: Option<(WorktreeCi, bool)>,
    pub unread: Option<&'static str>,
    pub last_failure: Option<&'static str>,
}

impl CheckoutLaneStatus {
    /// Summary projection for the one-line human CLI view.
    pub fn summary(&self) -> CheckoutLaneSummary<'_> {
        let unread = self.freshness.reason.map(|reason| match reason {
            UnreadReason::NoForge => self
                .forge_missing
                .map_or(reason.as_str(), ForgeMissing::as_str),
            _ => reason.as_str(),
        });
        CheckoutLaneSummary {
            path: &self.checkout.path,
            branch: self.checkout.branch.as_deref(),
            dirty: self.checkout.dirty,
            pr: self.pr.as_ref().map(|pr| (pr.number, pr.state)),
            ci: self
                .ci
                .as_ref()
                .map(|ci| (ci.state, ci.sha.is_some() && !ci.current)),
            unread,
            last_failure: self
                .freshness
                .last_failure
                .as_ref()
                .map(|failure| failure_reason_str(failure.reason)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct CheckoutInfo {
    path: PathBuf,
    branch: Option<String>,
    head: Option<String>,
    owned: bool,
    dirty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum ForgeKind {
    Github,
    Gitea,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct ForgeInfo {
    kind: ForgeKind,
    host: String,
    repo: String,
    cli: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum ForgeMissing {
    NoOrigin,
    UnsupportedHost,
}

impl ForgeMissing {
    const fn as_str(self) -> &'static str {
        match self {
            Self::NoOrigin => "no-origin",
            Self::UnsupportedHost => "unsupported-host",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum MergeableStatus {
    Mergeable,
    Conflicting,
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
struct StatusPrStack {
    below: Vec<StackPr>,
    above: Vec<Vec<StackPr>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct PrStatus {
    number: Option<u64>,
    url: Option<String>,
    state: WorktreePrState,
    base: Option<String>,
    head: Option<String>,
    review: Option<PrReview>,
    mergeable: MergeableStatus,
    behind_by: Option<u64>,
    auto_merge: Option<bool>,
    queue: Option<PrQueueFact>,
    stack: StatusPrStack,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct CiStatus {
    state: WorktreeCi,
    sha: Option<String>,
    current: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum FreshnessState {
    Read,
    Unread,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum UnreadReason {
    NoForge,
    NoRoom,
    Detached,
    NotProbed,
    BranchChanged,
}

impl UnreadReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::NoForge => "no-forge",
            Self::NoRoom => "no-room",
            Self::Detached => "detached",
            Self::NotProbed => "not-probed",
            Self::BranchChanged => "branch-changed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct ProbeFailure {
    at: Timestamp,
    reason: ProbeFailureReason,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct FreshnessStatus {
    state: FreshnessState,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<UnreadReason>,
    read_at: Option<Timestamp>,
    last_ok_at: Option<Timestamp>,
    last_failure: Option<ProbeFailure>,
}

struct ForgeResolution {
    forge: Option<ForgeInfo>,
    missing: Option<ForgeMissing>,
    repo_key: Option<String>,
}

const fn failure_reason_str(reason: ProbeFailureReason) -> &'static str {
    match reason {
        ProbeFailureReason::CliMissing => "cli-missing",
        ProbeFailureReason::Auth => "auth",
        ProbeFailureReason::Error => "error",
    }
}

/// Inspect a git checkout at `toplevel` (live git reads only, never forking a forge CLI and
/// writing nothing) joined with `cached` when supplied, else `runtime`'s `pr-state.json`.
pub fn checkout_status(
    toplevel: &Path,
    runtime: Option<&RuntimePaths>,
    cached: Option<&PrStateSnapshot>,
) -> Result<CheckoutLaneStatus> {
    let path = toplevel
        .canonicalize()
        .unwrap_or_else(|_| toplevel.to_path_buf());
    let branch = match git_optional_line(&path, &["symbolic-ref", "-q", "HEAD"], 1)?
        .and_then(|reference| reference.strip_prefix("refs/heads/").map(str::to_owned))
    {
        Some(branch) => Some(branch),
        None => match super::git_admin_dir_from_checkout_metadata(&path)? {
            Some(git_dir) => super::rebase_branch(&git_dir)?,
            None => None,
        },
    };
    let head = git_optional_line(&path, &["rev-parse", "--verify", "--quiet", "HEAD"], 1)?;
    let dirty =
        !super::git_stdout(&path, ["--no-optional-locks", "status", "--porcelain"])?.is_empty();
    let marker = read_marker_from_checkout_metadata(&path)?;
    let owned = marker.is_some();
    let marker_created_at = marker.map(|marker| marker.created_at);
    let origin = git_optional_line(&path, &["remote", "get-url", "origin"], 2)?;
    let forge = resolve_forge(origin.as_deref());
    let disk_cache = cached
        .is_none()
        .then(|| runtime.map(|rt| read_pr_state_cache(&rt.pr_state_path())))
        .flatten();
    let cache = cached.map(|snapshot| &snapshot.0).or(disk_cache.as_ref());
    Ok(project_status(
        CheckoutInfo {
            path,
            branch,
            head,
            owned,
            dirty,
        },
        marker_created_at,
        forge,
        cache,
    ))
}

fn git_optional_line(cwd: &Path, args: &[&str], missing_code: i32) -> Result<Option<String>> {
    let output = crate::proc::git_command(cwd)
        .args(args)
        .env("LC_ALL", "C")
        .output()?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned));
    }
    if output.status.code() == Some(missing_code) {
        return Ok(None);
    }
    Err(WorktreeErr::Git {
        cwd: cwd.to_path_buf(),
        args: args.join(" "),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    })
}

fn resolve_forge(origin: Option<&str>) -> ForgeResolution {
    let Some(url) = origin else {
        return ForgeResolution {
            forge: None,
            missing: Some(ForgeMissing::NoOrigin),
            repo_key: None,
        };
    };
    let Some(remote) = RemoteRepo::parse(url) else {
        return ForgeResolution {
            forge: None,
            missing: Some(ForgeMissing::UnsupportedHost),
            repo_key: None,
        };
    };
    let (Some(cli), Some(repo)) = (remote.forge_cli(), remote.repo_slug()) else {
        return ForgeResolution {
            forge: None,
            missing: Some(ForgeMissing::UnsupportedHost),
            repo_key: None,
        };
    };
    let kind = match cli {
        ForgeCli::Gh => ForgeKind::Github,
        ForgeCli::Tea => ForgeKind::Gitea,
    };
    ForgeResolution {
        forge: Some(ForgeInfo {
            kind,
            host: remote.host().to_owned(),
            repo: repo.to_owned(),
            cli: cli.program(),
        }),
        missing: None,
        repo_key: Some(remote.repo_key(cli)),
    }
}

fn timestamp_from_ms(ms: u64) -> Option<Timestamp> {
    Timestamp::from_millisecond(i64::try_from(ms).ok()?).ok()
}

fn probe_failure(probe: &RepoProbe) -> Option<ProbeFailure> {
    if probe.ok {
        return None;
    }
    Some(ProbeFailure {
        at: timestamp_from_ms(probe.refreshed_at_ms)?,
        reason: probe.failure_reason.unwrap_or(ProbeFailureReason::Error),
    })
}

fn unread(
    checkout: CheckoutInfo,
    forge: ForgeResolution,
    reason: UnreadReason,
    last_ok_at: Option<Timestamp>,
    last_failure: Option<ProbeFailure>,
) -> CheckoutLaneStatus {
    CheckoutLaneStatus {
        checkout,
        forge: forge.forge,
        forge_missing: forge.missing,
        pr: None,
        ci: None,
        freshness: FreshnessStatus {
            state: FreshnessState::Unread,
            reason: Some(reason),
            read_at: None,
            last_ok_at,
            last_failure,
        },
    }
}

fn branch_mismatch(live_branch: &str, link: Option<&PrLink>, seen: Option<&TargetStamp>) -> bool {
    link.and_then(|link| link.branch.as_deref())
        .is_some_and(|cached| cached != live_branch)
        || seen.is_some_and(|stamp| stamp.branch != live_branch)
}

fn incarnation_mismatch(
    marker_created_at: Option<Timestamp>,
    link: Option<&PrLink>,
    seen: Option<&TargetStamp>,
) -> bool {
    link.and_then(|link| link.incarnation)
        .is_some_and(|cached| Some(cached) != marker_created_at)
        || seen
            .and_then(|stamp| stamp.incarnation)
            .is_some_and(|cached| Some(cached) != marker_created_at)
}

fn project_pr(link: &PrLink) -> PrStatus {
    let open = (link.state == WorktreePrState::Open)
        .then_some(link.open.as_ref())
        .flatten();
    let head = open
        .map(|facts| facts.head.as_str())
        .filter(|head| !head.is_empty())
        .map(str::to_owned);
    let mergeable = match link.current_mergeability() {
        Some(SettledMergeability::Mergeable(_)) => MergeableStatus::Mergeable,
        Some(SettledMergeability::Conflicting(_)) => MergeableStatus::Conflicting,
        None => MergeableStatus::Unknown,
    };
    PrStatus {
        number: link.number,
        url: link.url.clone(),
        state: link.state,
        base: open.and_then(|facts| facts.base.clone()),
        head,
        review: open.and_then(|facts| facts.review),
        mergeable,
        behind_by: open.and_then(|facts| facts.behind_by),
        // Gitea open links leave `head` empty because only `base` is fetched; keep
        // GitHub-only `auto_merge` unknown rather than reporting a misleading `false`.
        auto_merge: open
            .filter(|facts| !facts.head.is_empty())
            .map(|facts| facts.auto_merge),
        queue: link.queue().cloned(),
        stack: StatusPrStack {
            below: link.stack.below.clone(),
            above: link.stack.above.clone(),
        },
    }
}

fn select_ci(
    link: Option<&PrLink>,
    cache: &PrStateCache,
    path_key: &str,
    checkout_head: Option<&str>,
) -> Option<CiStatus> {
    let link_ci = link
        .filter(|link| matches!(link.state, WorktreePrState::Open | WorktreePrState::Merged))
        .and_then(|link| {
            let state = link.ci?;
            let is_merge_commit_ci = link.state == WorktreePrState::Merged
                && link.merge_sha.as_deref().is_some_and(|merge_sha| {
                    !merge_sha.is_empty() && link.ci_sha.as_deref() == Some(merge_sha)
                });
            (!is_merge_commit_ci).then(|| (state, link.ci_sha.clone()))
        });
    let (state, sha) = link_ci.or_else(|| {
        cache
            .branch_ci
            .get(path_key)
            .copied()
            .map(|state| (state, cache.branch_ci_sha.get(path_key).cloned()))
    })?;
    let current = sha.as_deref().is_some_and(|sha| Some(sha) == checkout_head);
    Some(CiStatus {
        state,
        sha,
        current,
    })
}

fn project_status(
    checkout: CheckoutInfo,
    marker_created_at: Option<Timestamp>,
    forge: ForgeResolution,
    cache: Option<&PrStateCache>,
) -> CheckoutLaneStatus {
    if forge.forge.is_none() {
        return unread(checkout, forge, UnreadReason::NoForge, None, None);
    }
    let Some(cache) = cache else {
        return unread(checkout, forge, UnreadReason::NoRoom, None, None);
    };
    let path_key = checkout.path.to_string_lossy();
    let live_repo_key = forge.repo_key.as_deref();
    let bound_repo = cache
        .path_repos
        .get(path_key.as_ref())
        .map(String::as_str)
        .filter(|repo| {
            !repo.is_empty() && *repo != UNSUPPORTED_REPO_KEY && live_repo_key == Some(*repo)
        });
    let repo_probe = bound_repo
        .or(live_repo_key)
        .and_then(|repo| cache.repos.get(repo));
    let last_ok_at = repo_probe
        .and_then(RepoProbe::last_ok_at_ms)
        .and_then(timestamp_from_ms);
    let last_failure = repo_probe.and_then(probe_failure);
    let Some(live_branch) = checkout.branch.as_deref() else {
        return unread(
            checkout,
            forge,
            UnreadReason::Detached,
            last_ok_at,
            last_failure,
        );
    };
    let Some(probe) = bound_repo.and_then(|repo| cache.repos.get(repo)) else {
        return unread(
            checkout,
            forge,
            UnreadReason::NotProbed,
            last_ok_at,
            last_failure,
        );
    };
    let Some(read_at) = probe.last_ok_at_ms().and_then(timestamp_from_ms) else {
        return unread(
            checkout,
            forge,
            UnreadReason::NotProbed,
            last_ok_at,
            last_failure,
        );
    };
    let link = cache.states.get(path_key.as_ref());
    let seen = cache.target_seen.get(path_key.as_ref());
    // When the latest probe failed, `bound_repo` may come from that failed pass and `branch_ci`
    // carries by path without a branch stamp; require `target_seen` to prove a prior successful
    // probe still covers this checkout.
    let covered_by_success = probe.ok || seen.is_some();
    if !covered_by_success {
        return unread(
            checkout,
            forge,
            UnreadReason::NotProbed,
            last_ok_at,
            last_failure,
        );
    }
    if branch_mismatch(live_branch, link, seen) {
        return unread(
            checkout,
            forge,
            UnreadReason::BranchChanged,
            last_ok_at,
            last_failure,
        );
    }
    if incarnation_mismatch(marker_created_at, link, seen) {
        return unread(
            checkout,
            forge,
            UnreadReason::NotProbed,
            last_ok_at,
            last_failure,
        );
    }
    let pr = link.map(project_pr);
    let ci = select_ci(link, cache, path_key.as_ref(), checkout.head.as_deref());
    CheckoutLaneStatus {
        checkout,
        forge: forge.forge,
        forge_missing: forge.missing,
        pr,
        ci,
        freshness: FreshnessStatus {
            state: FreshnessState::Read,
            reason: None,
            read_at: Some(read_at),
            last_ok_at,
            last_failure,
        },
    }
}

#[cfg(test)]
mod tests;
