//! Read-only checkout status combining live local git reads with the room's
//! `pr-state.json` cache.

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::Serialize;

use crate::disk::paths::RuntimePaths;
use crate::forge::pr_state::{
    PrLink, PrQueueFact, PrReview, PrStateCache, PrStateSnapshot, ProbeFailureReason, RepoProbe,
    SettledMergeability, TargetStamp, read_pr_state_cache,
};
use crate::forge::{ForgeCli, RemoteRepo};
use crate::store::snapshot::{StackPr, WorktreeCi, WorktreePrState};

use super::{Result, read_marker_from_checkout_metadata};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum StatusSubject {
    Checkout(CheckoutInfo),
    Branch(String),
}

/// Read-only status of a git checkout or branch, serializable to the `rimz worktree status --json`
/// contract and summarizable for human CLI output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CheckoutLaneStatus {
    #[serde(flatten)]
    subject: StatusSubject,
    #[serde(skip)]
    has_local_head: bool,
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
    pub path: Option<&'a Path>,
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
        let (path, branch, dirty) = match &self.subject {
            StatusSubject::Checkout(checkout) => (
                Some(checkout.path.as_path()),
                checkout.branch.as_deref(),
                checkout.dirty,
            ),
            StatusSubject::Branch(branch) => (None, Some(branch.as_str()), false),
        };
        CheckoutLaneSummary {
            path,
            branch,
            dirty,
            pr: self.pr.as_ref().map(|pr| (pr.number, pr.state)),
            ci: self.ci.as_ref().map(|ci| {
                (
                    ci.state,
                    self.has_local_head && ci.sha.is_some() && !ci.current,
                )
            }),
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
    default_branch: Option<String>,
    base: Option<String>,
    ahead: Option<u32>,
    behind: Option<u32>,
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
    head_branch: Option<String>,
    cross_repo: Option<bool>,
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

const fn failure_reason_str(reason: ProbeFailureReason) -> &'static str {
    match reason {
        ProbeFailureReason::CliMissing => "cli-missing",
        ProbeFailureReason::Auth => "auth",
        ProbeFailureReason::Error => "error",
    }
}

/// Inspect a git checkout at `toplevel` (or cached branch row when `branch` is `Some`) using
/// live local git reads only (never forking a forge CLI and writing nothing), joined with
/// `cached` when supplied, else `runtime`'s `pr-state.json`.
pub fn checkout_status(
    toplevel: &Path,
    branch: Option<&str>,
    runtime: Option<&RuntimePaths>,
    cached: Option<&PrStateSnapshot>,
) -> Result<CheckoutLaneStatus> {
    let path = toplevel
        .canonicalize()
        .unwrap_or_else(|_| toplevel.to_path_buf());
    let origin = git_optional_line(&path, &["remote", "get-url", "origin"], 2)?;
    let forge = resolve_forge(origin.as_deref());
    let disk_cache = cached
        .is_none()
        .then(|| runtime.map(|rt| read_pr_state_cache(&rt.pr_state_path())))
        .flatten();
    let cache = cached.map(|snapshot| &snapshot.0).or(disk_cache.as_deref());
    if let Some(branch) = branch {
        let head = resolve_branch_head(&path, branch)?;
        return Ok(project_branch_status(branch, head.as_deref(), forge, cache));
    }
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
    let trunk = super::resolve_trunk(&path);
    let default_branch = trunk.as_ref().map(|trunk| trunk.default_branch.clone());
    let memo = super::LandedMemo::load(&path);
    let comparison = super::checkout_comparison_ref(&path, marker.as_ref(), trunk.as_ref(), &memo);
    let (ahead, behind) = match comparison.as_ref() {
        Some(comparison) => (
            super::rev_list_count(&path, &format!("{}..HEAD", comparison.git_ref)),
            super::rev_list_count(&path, &format!("HEAD..{}", comparison.git_ref)),
        ),
        None => (None, None),
    };
    let base = comparison.map(|comparison| comparison.display);
    let marker_created_at = marker.map(|marker| marker.created_at);
    Ok(project_status(
        CheckoutInfo {
            path,
            branch,
            head,
            default_branch,
            base,
            ahead,
            behind,
            owned,
            dirty,
        },
        marker_created_at,
        forge,
        cache,
    ))
}

fn resolve_branch_head(cwd: &Path, branch: &str) -> Result<Option<String>> {
    let local = format!("refs/heads/{branch}^{{commit}}");
    if let Some(oid) = git_optional_line(cwd, &["rev-parse", "--verify", "--quiet", &local], 1)? {
        return Ok(Some(oid));
    }
    let remote = format!("refs/remotes/origin/{branch}^{{commit}}");
    git_optional_line(cwd, &["rev-parse", "--verify", "--quiet", &remote], 1)
}

fn git_optional_line(cwd: &Path, args: &[&str], missing_code: i32) -> Result<Option<String>> {
    let output = super::git_raw_output(cwd, args)?;
    if output.status.code() == Some(missing_code) {
        return Ok(None);
    }
    let output = super::git_success(cwd, args, output)?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned))
}

fn resolve_forge(origin: Option<&str>) -> std::result::Result<(ForgeInfo, String), ForgeMissing> {
    let url = origin.ok_or(ForgeMissing::NoOrigin)?;
    let remote = RemoteRepo::parse(url).ok_or(ForgeMissing::UnsupportedHost)?;
    let (Some(cli), Some(repo)) = (remote.forge_cli(), remote.repo_slug()) else {
        return Err(ForgeMissing::UnsupportedHost);
    };
    let kind = match cli {
        ForgeCli::Gh => ForgeKind::Github,
        ForgeCli::Gt => ForgeKind::Gitea,
    };
    Ok((
        ForgeInfo {
            kind,
            host: remote.host().to_owned(),
            repo: repo.to_owned(),
            cli: cli.program(),
        },
        remote.repo_key(cli),
    ))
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
        head_branch: link.head_branch.clone(),
        cross_repo: link.cross_repo,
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
    fallback_ci: Option<(WorktreeCi, Option<&str>)>,
    expected_head: Option<&str>,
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
    let (state, sha) =
        link_ci.or_else(|| fallback_ci.map(|(state, sha)| (state, sha.map(str::to_owned))))?;
    let current = sha.as_deref().is_some_and(|sha| Some(sha) == expected_head);
    Some(CiStatus {
        state,
        sha,
        current,
    })
}

fn assemble_status<S>(
    subject: S,
    wrap: fn(S) -> StatusSubject,
    has_local_head: bool,
    forge: std::result::Result<(ForgeInfo, String), ForgeMissing>,
    cache: Option<&PrStateCache>,
    read: impl FnOnce(
        &S,
        &PrStateCache,
        &str,
        Option<&RepoProbe>,
    ) -> std::result::Result<(Option<PrStatus>, Option<CiStatus>), UnreadReason>,
) -> CheckoutLaneStatus {
    let (forge, forge_missing, last_ok_at, last_failure, reading) = match (forge, cache) {
        (Err(missing), _) => (None, Some(missing), None, None, Err(UnreadReason::NoForge)),
        (Ok((forge, _)), None) => (Some(forge), None, None, None, Err(UnreadReason::NoRoom)),
        (Ok((forge, repo_key)), Some(cache)) => {
            let repo_probe = cache.repos.get(&repo_key);
            let last_ok_at = repo_probe
                .and_then(RepoProbe::last_ok_at_ms)
                .and_then(timestamp_from_ms);
            let last_failure = repo_probe.and_then(probe_failure);
            let answered = repo_probe.filter(|_| last_ok_at.is_some());
            let reading = read(&subject, cache, &repo_key, answered);
            (Some(forge), None, last_ok_at, last_failure, reading)
        }
    };
    let (pr, ci, freshness) = match reading {
        Ok((pr, ci)) => (
            pr,
            ci,
            FreshnessStatus {
                state: FreshnessState::Read,
                reason: None,
                read_at: last_ok_at,
                last_ok_at,
                last_failure,
            },
        ),
        Err(reason) => (
            None,
            None,
            FreshnessStatus {
                state: FreshnessState::Unread,
                reason: Some(reason),
                read_at: None,
                last_ok_at,
                last_failure,
            },
        ),
    };
    CheckoutLaneStatus {
        subject: wrap(subject),
        has_local_head,
        forge,
        forge_missing,
        pr,
        ci,
        freshness,
    }
}

fn project_branch_status(
    branch: &str,
    head: Option<&str>,
    forge: std::result::Result<(ForgeInfo, String), ForgeMissing>,
    cache: Option<&PrStateCache>,
) -> CheckoutLaneStatus {
    assemble_status(
        branch.to_owned(),
        StatusSubject::Branch,
        head.is_some(),
        forge,
        cache,
        |branch, cache, repo_key, answered| {
            let row = answered
                .and_then(|_| cache.branches.get(repo_key))
                .and_then(|rows| rows.get(branch.as_str()))
                .filter(|row| !row.unread)
                .ok_or(UnreadReason::NotProbed)?;
            let link = row.pr.as_ref();
            Ok((
                link.map(project_pr),
                select_ci(
                    link,
                    row.ci.map(|state| (state, row.ci_sha.as_deref())),
                    head,
                ),
            ))
        },
    )
}

fn project_status(
    checkout: CheckoutInfo,
    marker_created_at: Option<Timestamp>,
    forge: std::result::Result<(ForgeInfo, String), ForgeMissing>,
    cache: Option<&PrStateCache>,
) -> CheckoutLaneStatus {
    let has_local_head = checkout.head.is_some();
    assemble_status(
        checkout,
        StatusSubject::Checkout,
        has_local_head,
        forge,
        cache,
        |checkout, cache, repo_key, answered| {
            let live_branch = checkout.branch.as_deref().ok_or(UnreadReason::Detached)?;
            let path_key = checkout.path.to_string_lossy();
            let bound =
                cache.path_repos.get(path_key.as_ref()).map(String::as_str) == Some(repo_key);
            let probe = answered.filter(|_| bound).ok_or(UnreadReason::NotProbed)?;
            let link = cache.states.get(path_key.as_ref());
            let seen = cache.target_seen.get(path_key.as_ref());
            // When the latest probe failed, `path_repos` may come from that failed pass and
            // `branch_ci` carries by path without a branch stamp; require `target_seen` to prove a
            // prior successful probe still covers this checkout.
            if !probe.ok && seen.is_none() {
                return Err(UnreadReason::NotProbed);
            }
            if branch_mismatch(live_branch, link, seen) {
                return Err(UnreadReason::BranchChanged);
            }
            if incarnation_mismatch(marker_created_at, link, seen) {
                return Err(UnreadReason::NotProbed);
            }
            let pr = link.map(project_pr);
            let fallback_ci = cache
                .branch_ci
                .get(path_key.as_ref())
                .copied()
                .map(|state| {
                    (
                        state,
                        cache
                            .branch_ci_sha
                            .get(path_key.as_ref())
                            .map(String::as_str),
                    )
                });
            let ci = select_ci(link, fallback_ci, checkout.head.as_deref());
            Ok((pr, ci))
        },
    )
}

#[cfg(test)]
mod tests;
