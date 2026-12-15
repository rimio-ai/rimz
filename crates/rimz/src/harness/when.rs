//! State predicates for clock-evaluated loop conditions.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agents::account::{RateLimitsCache, read_accounts_cache, read_rate_limits_cache};
use crate::agents::{ProviderCapacity, RoomLoginSet, WindowSpan};
use crate::forge::pr_state::{
    PrLink, PrQueueFact, PrReview, PrStateCache, SettledMergeability, UNSUPPORTED_REPO_KEY,
};
use crate::ids::{AgentKind, LoginKey, LoginName};
use crate::store::snapshot::{WorktreeCi, WorktreePrState};

pub mod condition;

/// A room's last-known CI and PR readings. Absence of this source means unknown.
pub struct CiSource(Arc<PrStateCache>);

/// Satisfaction of a conjunction, counting repeated leaves separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ConditionCount {
    pub met: usize,
    pub total: usize,
    pub not_read: usize,
}

/// Why a forge clause has no reading in the cached probe result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnreadReason {
    NotChecked,
    NoForge,
    /// The scope checkout's HEAD is detached, so it has no branch for the forge to read.
    Detached,
    LookupFailing {
        last_tried: u64,
    },
    NoPr {
        branch: Option<String>,
    },
    NoCi {
        branch: Option<String>,
    },
    NoOpenPr {
        branch: Option<String>,
    },
    PrFactsUnavailable {
        branch: Option<String>,
    },
}

/// A `team.stage` condition key: the scope checkout's board, or with `[branch]` the board of the
/// checkout on that branch. Every reader of a `team.stage` term parses it here.
#[derive(Clone, Copy)]
pub(in crate::harness) struct TeamStageKey<'a> {
    branch: Option<&'a str>,
}

impl<'a> TeamStageKey<'a> {
    const NAME: &'static str = "team.stage";

    fn parse(key: &'a str) -> Option<Self> {
        let rest = key.strip_prefix(Self::NAME)?;
        if rest.is_empty() {
            return Some(Self { branch: None });
        }
        let branch = rest.strip_prefix('[')?.strip_suffix(']')?;
        Some(Self {
            branch: Some(branch),
        })
    }

    pub(in crate::harness) fn branch(self) -> Option<&'a str> {
        self.branch
    }

    /// The board's stage. A branch reads the checkout on it from the cached `git worktree list`
    /// rows, primary and linked alike, and reads nothing when no checkout is on that branch.
    fn read(self, scope: &Path) -> Option<String> {
        let checkout = match self.branch {
            None => scope.to_path_buf(),
            Some(branch) => crate::worktree::checkout_on_branch_cached(scope, branch)
                .unwrap_or_else(|error| {
                    tracing::debug!(%error, branch, "listing checkouts for team.stage");
                    None
                })?,
        };
        crate::harness::scratch::board_stage(&checkout).map(|stage| stage.name)
    }

    fn read_cached(self, scope: &Path) -> Option<String> {
        let checkout = match self.branch {
            None => scope.to_path_buf(),
            Some(branch) => crate::worktree::checkout_on_branch_if_cached(scope, branch)?,
        };
        crate::harness::scratch::board_stage(&checkout).map(|stage| stage.name)
    }
}

/// The condition keys read from the room's forge cache. This is the one place
/// that names them: the parser, the probe scopes, and the no-room hint ask it.
#[derive(Clone, Copy)]
enum ForgeKey<'a> {
    Ci(Option<&'a str>),
    Pr(Option<&'a str>),
    PrQueue(Option<&'a str>),
    PrMergeable(Option<&'a str>),
    PrReview(Option<&'a str>),
}

impl<'a> ForgeKey<'a> {
    fn all(branch: Option<&'a str>) -> [Self; 5] {
        [
            Self::Ci(branch),
            Self::Pr(branch),
            Self::PrQueue(branch),
            Self::PrMergeable(branch),
            Self::PrReview(branch),
        ]
    }

    fn name(self) -> &'static str {
        match self {
            Self::Ci(_) => "ci",
            Self::Pr(_) => "pr",
            Self::PrQueue(_) => "pr.queue",
            Self::PrMergeable(_) => "pr.mergeable",
            Self::PrReview(_) => "pr.review",
        }
    }

    fn parse(key: &'a str) -> Option<Self> {
        let (key, branch) = match key.split_once('[') {
            Some((key, branch)) => (key, Some(branch.strip_suffix(']')?)),
            None => (key, None),
        };
        Self::all(branch)
            .into_iter()
            .find(|candidate| candidate.name() == key)
    }

    fn branch(self) -> Option<&'a str> {
        match self {
            Self::Ci(branch)
            | Self::Pr(branch)
            | Self::PrQueue(branch)
            | Self::PrMergeable(branch)
            | Self::PrReview(branch) => branch,
        }
    }

    fn values(self) -> &'static [&'static str] {
        match self {
            Self::Ci(_) => &["passed", "failed", "pending", "none"],
            Self::Pr(_) => &["open", "merged", "closed", "none"],
            Self::PrQueue(_) => &["queued", "dequeued", "armed", "none"],
            Self::PrMergeable(_) => &["mergeable", "conflicting", "none"],
            Self::PrReview(_) => &["draft", "changes_requested", "required", "approved", "none"],
        }
    }

    /// The cached pull request this key reads, and the head's CI when no link carries it.
    fn link<'c>(
        self,
        cache: &'c PrStateCache,
        scope: &Path,
    ) -> Option<(Option<&'c PrLink>, Option<WorktreeCi>)> {
        let scope = scope.to_string_lossy();
        Some(if let Some(branch) = self.branch() {
            let repo = cache.path_repos.get(scope.as_ref())?;
            let row = cache.branches.get(repo)?.get(branch)?;
            (row.pr.as_ref(), row.ci)
        } else {
            (
                cache.states.get(scope.as_ref()),
                cache.branch_ci.get(scope.as_ref()).copied(),
            )
        })
    }

    fn read(self, cache: &PrStateCache, scope: &Path) -> Option<&'static str> {
        let (link, head_ci) = self.link(cache, scope)?;
        let open = link
            .filter(|link| link.state == WorktreePrState::Open)
            .and_then(|link| link.open.as_ref());
        match self {
            Self::Ci(_) => link
                .filter(|link| {
                    matches!(link.state, WorktreePrState::Open | WorktreePrState::Merged)
                })
                .and_then(|link| link.ci)
                .or(head_ci)
                .map(|ci| match ci {
                    WorktreeCi::Passing => "passed",
                    WorktreeCi::Failing => "failed",
                    WorktreeCi::Pending => "pending",
                }),
            Self::Pr(_) => link.map(|link| match link.state {
                WorktreePrState::Open => "open",
                WorktreePrState::Merged => "merged",
                WorktreePrState::Closed => "closed",
            }),
            Self::PrQueue(_) => link.map(|link| match link.queue() {
                Some(PrQueueFact::Queued { .. }) => "queued",
                Some(PrQueueFact::Dequeued { .. }) => "dequeued",
                None if open.is_some_and(|facts| facts.auto_merge) => "armed",
                None => "none",
            }),
            Self::PrMergeable(_) => link?.current_mergeability().map(|settled| match settled {
                SettledMergeability::Mergeable(_) => "mergeable",
                SettledMergeability::Conflicting(_) => "conflicting",
            }),
            Self::PrReview(_) => open?.review.map(|review| match review {
                PrReview::Draft => "draft",
                PrReview::ChangesRequested => "changes_requested",
                PrReview::Required => "required",
                PrReview::Approved => "approved",
                PrReview::None => "none",
            }),
        }
    }
}

/// The branch a forge key names (`pr[feature]` names `feature`); `None` for a forge key
/// that reads its scope's own checkout, and for any other key.
pub fn forge_branch(key: &str) -> Option<&str> {
    ForgeKey::parse(key)?.branch()
}

impl CiSource {
    /// `pr[<branch>]` read from `scope` as a condition reads it (`none` once a successful
    /// probe found no pull request, `None` while unread), with the cached number.
    pub fn branch_pr(&self, branch: &str, scope: &Path) -> (Option<&'static str>, Option<u64>) {
        let key = ForgeKey::Pr(Some(branch));
        let number = key.link(&self.0, scope).and_then(|(link, _)| link?.number);
        (self.reading(key, scope), number)
    }

    /// The cached PR number for this checkout, without probing the forge.
    pub fn pr_number(&self, scope: &Path) -> Option<u64> {
        self.0.states.get(scope.to_string_lossy().as_ref())?.number
    }

    /// The cached PR number behind forge key `key` read from `scope`, without probing.
    pub fn term_pr_number(&self, key: &str, scope: &Path) -> Option<u64> {
        ForgeKey::parse(key)?.link(&self.0, scope)?.0?.number
    }

    /// Explain an absent forge reading without changing condition truth.
    pub fn unread_reason(&self, key: &str, scope: &Path) -> Option<UnreadReason> {
        if self.reading(ForgeKey::parse(key)?, scope).is_some() {
            return None;
        }
        self.probe_unread_reason(key, scope)
    }

    /// Explain a missing forge reading from the probe, ignoring retained facts.
    pub(crate) fn probe_unread_reason(&self, key: &str, scope: &Path) -> Option<UnreadReason> {
        Some(self.probe_unread(ForgeKey::parse(key)?, scope))
    }

    /// A forge key's reading: its value, or `none` when the last successful probe found no PR,
    /// no CI, or no open PR to carry the fact. A probe that has not succeeded, and an open PR
    /// whose fact the forge has not reported, leave it unread.
    fn reading(&self, key: ForgeKey<'_>, scope: &Path) -> Option<&'static str> {
        key.read(&self.0, scope)
            .or_else(|| match self.probe_unread(key, scope) {
                UnreadReason::NoPr { .. }
                | UnreadReason::NoCi { .. }
                | UnreadReason::NoOpenPr { .. } => Some("none"),
                UnreadReason::NotChecked
                | UnreadReason::NoForge
                | UnreadReason::Detached
                | UnreadReason::LookupFailing { .. }
                | UnreadReason::PrFactsUnavailable { .. } => None,
            })
    }

    fn probe_unread(&self, key: ForgeKey<'_>, scope: &Path) -> UnreadReason {
        let path = scope.to_string_lossy();
        let Some(repo) = self.0.path_repos.get(path.as_ref()) else {
            return UnreadReason::NotChecked;
        };
        if repo.is_empty() || repo == UNSUPPORTED_REPO_KEY {
            if self.0.detached.contains(path.as_ref()) {
                return UnreadReason::Detached;
            }
            return UnreadReason::NoForge;
        }
        let Some(probe) = self.0.repos.get(repo) else {
            return UnreadReason::NotChecked;
        };
        if !probe.ok {
            return UnreadReason::LookupFailing {
                last_tried: probe.refreshed_at_ms,
            };
        }
        let link = match key.branch() {
            // A probe writes a row for every branch it looked at; no row is no look.
            Some(branch) => match self.0.branches.get(repo).and_then(|rows| rows.get(branch)) {
                Some(row) => row.pr.as_ref(),
                None => return UnreadReason::NotChecked,
            },
            None => self.0.states.get(path.as_ref()),
        };
        let branch = key.branch().map(str::to_owned);
        if link.is_none() && !matches!(key, ForgeKey::Ci(None)) {
            return UnreadReason::NoPr { branch };
        }
        match key {
            ForgeKey::Ci(_) | ForgeKey::Pr(_) => UnreadReason::NoCi { branch },
            ForgeKey::PrQueue(_) | ForgeKey::PrMergeable(_) | ForgeKey::PrReview(_) => {
                if link.is_some_and(|link| link.state != WorktreePrState::Open) {
                    UnreadReason::NoOpenPr { branch }
                } else {
                    UnreadReason::PrFactsUnavailable { branch }
                }
            }
        }
    }

    /// The successful probe time, available only when the latest attempt succeeded.
    pub fn checked_at(&self, scope: &Path) -> Option<Timestamp> {
        let repo = self.0.path_repos.get(scope.to_string_lossy().as_ref())?;
        if repo.is_empty() || repo == UNSUPPORTED_REPO_KEY {
            return None;
        }
        let probe = self.0.repos.get(repo).filter(|probe| probe.ok)?;
        Timestamp::from_millisecond(i64::try_from(probe.refreshed_at_ms).ok()?).ok()
    }

    /// The open PR's known head and the commit its CI verdict describes, if known.
    pub(in crate::harness) fn ci_commits(&self, scope: &Path) -> Option<(&str, Option<&str>)> {
        let link = self.0.states.get(scope.to_string_lossy().as_ref())?;
        if link.state != WorktreePrState::Open {
            return None;
        }
        let head = link.open.as_ref()?.head.as_str();
        if head.is_empty() {
            return None;
        }
        Some((head, link.ci_sha.as_deref().filter(|sha| !sha.is_empty())))
    }

    pub fn read(runtime: &crate::RuntimePaths) -> Self {
        Self(crate::forge::pr_state::read_pr_state_cache(
            &runtime.pr_state_path(),
        ))
    }

    /// Why bare `ci` must not decide in `scope` under the commit fence, if it must not.
    ///
    /// Compares the CI SHA with the cached PR head, and that head with a fresh local HEAD read
    /// after the cache. Settlement uses the PR head at `checked_at`, without re-reading under a
    /// lock: a later commit or push is a new fact for the next evaluation.
    pub(in crate::harness) fn ci_fence(&self, scope: &Path) -> Option<String> {
        let (pr_head, ci_sha) = self.ci_commits(scope)?;
        let local_head = head(scope);
        let on_pr = local_head
            .as_deref()
            .filter(|local| *local != pr_head)
            .and_then(|local| is_ancestor(scope, local, pr_head));
        ci_unread(pr_head, ci_sha, local_head.as_deref(), on_pr)
    }
}

/// The instant a forge reading must be probed at or after to decide, and the reason a key
/// probed before it shows.
#[derive(Clone, Copy)]
pub(in crate::harness) struct Floor<'a> {
    pub at: Timestamp,
    pub stale: &'a str,
}

/// Each of `forge_keys` whose reading must not decide, with its reason: every key unless the
/// last successful probe (`checked_at`) is at or after the floor, and bare `ci` when
/// `ci_fence` holds it. `probe_unread` words a key no successful probe covers.
pub(in crate::harness) fn forge_unread<'k>(
    forge_keys: impl IntoIterator<Item = &'k str>,
    checked_at: Option<Timestamp>,
    floor: Floor<'_>,
    ci_fence: Option<String>,
    probe_unread: impl Fn(&str) -> String,
) -> BTreeMap<String, String> {
    let fresh = checked_at.is_some_and(|at| at >= floor.at);
    forge_keys
        .into_iter()
        .filter_map(|key| {
            let reason = match (fresh, checked_at) {
                (false, Some(_)) => floor.stale.to_owned(),
                (false, None) => probe_unread(key),
                (true, _) if key == "ci" => ci_fence.clone()?,
                (true, _) => return None,
            };
            Some((key.to_owned(), reason))
        })
        .collect()
}

pub(in crate::harness) fn ci_unread(
    pr_head: &str,
    ci_sha: Option<&str>,
    local_head: Option<&str>,
    on_pr: Option<bool>,
) -> Option<String> {
    if pr_head.is_empty() {
        return None;
    }
    if let Some(local) = local_head.filter(|local| *local != pr_head)
        && on_pr == Some(false)
    {
        return Some(format!(
            "local HEAD {local:.7} is not on the PR, PR head {pr_head:.7}"
        ));
    }
    let ci_sha = ci_sha.filter(|sha| !sha.is_empty() && *sha != pr_head)?;
    Some(format!("read at {ci_sha:.7}, PR head {pr_head:.7}"))
}

/// The checkout's HEAD commit, read by `git rev-parse` within two seconds.
pub(in crate::harness) fn head(path: &Path) -> Option<String> {
    let output = crate::proc::run_bounded_git_output(
        path,
        &["rev-parse", "HEAD"],
        std::time::Duration::from_secs(2),
    )
    .ok()?;
    if output.timed_out || !output.status.success() {
        return None;
    }
    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
}

/// `Some(false)` only on a definite exit 1; an unknown object (128), any other exit, a timeout,
/// or a spawn error is `None`.
fn is_ancestor(path: &Path, commit: &str, tip: &str) -> Option<bool> {
    let output = crate::proc::run_bounded_git_output(
        path,
        &["merge-base", "--is-ancestor", "--", commit, tip],
        std::time::Duration::from_secs(2),
    )
    .ok()?;
    if output.timed_out {
        return None;
    }
    match output.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

enum WindowLoginSource<'a> {
    Runtime,
    Room {
        state: &'a crate::StatePaths,
        project_root: Option<&'a Path>,
        machine: &'a crate::config::MachineConfig,
    },
}

/// The stored kind-wide provider windows of every account, with the room's
/// account selection, read at most once and only when a `window.*` term asks
/// for one.
pub struct WindowReadings<'a> {
    runtime: Option<&'a crate::RuntimePaths>,
    login_source: WindowLoginSource<'a>,
    now: Timestamp,
    capacities: std::cell::OnceCell<(RoomLoginSet, BTreeMap<LoginKey, ProviderCapacity>)>,
}

impl<'a> WindowReadings<'a> {
    pub fn new(runtime: Option<&'a crate::RuntimePaths>, now: Timestamp) -> Self {
        Self {
            runtime,
            login_source: WindowLoginSource::Runtime,
            now,
            capacities: std::cell::OnceCell::new(),
        }
    }

    pub fn with_config(
        runtime: Option<&'a crate::RuntimePaths>,
        state: &'a crate::StatePaths,
        project_root: Option<&'a Path>,
        machine: &'a crate::config::MachineConfig,
        now: Timestamp,
    ) -> Self {
        Self {
            runtime,
            login_source: WindowLoginSource::Room {
                state,
                project_root,
                machine,
            },
            now,
            capacities: std::cell::OnceCell::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn fixed(now: Timestamp, capacities: BTreeMap<LoginKey, ProviderCapacity>) -> Self {
        Self {
            runtime: None,
            login_source: WindowLoginSource::Runtime,
            now,
            capacities: std::cell::OnceCell::from((RoomLoginSet::native(), capacities)),
        }
    }

    /// Percent of the `span` window left, projected to now, on `account` of
    /// `kind`, else on the room's account for it; a lifted window has no limit.
    fn left(
        &self,
        kind: &AgentKind,
        account: Option<&LoginName>,
        span: WindowSpan,
    ) -> Option<String> {
        Some(
            self.capacity(kind, account)?
                .window_reading(span, self.now)?
                .remaining_percentage?
                .to_string(),
        )
    }

    /// When each window a refill can satisfy next resets: each `window.*` term of `expr` that
    /// waits for room (a `>`/`>=`, or a negated `<`/`<=`) and that `readings` read false, on
    /// the window [`evaluate`] reads for it on `account` of `provider`. A lifted, undated, lapsed
    /// sliding, or longer-window-blocked window has none.
    pub fn resets(
        &self,
        expr: &WhenExpr,
        provider: Option<&AgentKind>,
        account: Option<&LoginName>,
        readings: &BTreeMap<String, Option<String>>,
    ) -> BTreeMap<String, Timestamp> {
        let Some(kind) = provider else {
            return BTreeMap::new();
        };
        expr.leaves()
            .filter(|(term, negated)| {
                let reading = readings.get(&term.key).and_then(Option::as_deref);
                term.waits_for_room(*negated) && term.truth(reading) == Some(*negated)
            })
            .filter_map(|(term, _)| {
                let span = window_span(&term.key)?;
                let capacity = self.capacity(kind, account)?;
                let reading = capacity.window_reading(span, self.now)?;
                let resets_at = reading.resets_at.filter(|at| *at > self.now)?;
                Some((term.key.clone(), resets_at))
            })
            .collect()
    }

    /// Stored capacity for `account` of `kind`, else the room's account for it.
    fn capacity(&self, kind: &AgentKind, account: Option<&LoginName>) -> Option<&ProviderCapacity> {
        let (room, capacities) = self.capacities.get_or_init(|| self.read());
        let key = match account {
            Some(name) => LoginKey::new(kind.clone(), name.clone()),
            None => room.default_key(kind)?,
        };
        capacities.get(&key)
    }

    fn read(&self) -> (RoomLoginSet, BTreeMap<LoginKey, ProviderCapacity>) {
        let Some(runtime) = self.runtime else {
            return (RoomLoginSet::native(), BTreeMap::new());
        };
        let accounts = read_accounts_cache(&runtime.shared_accounts_path());
        let capacities = read_rate_limits_cache(&RateLimitsCache::shared_path(runtime))
            .entries
            .into_iter()
            .filter(|(key, entry)| key.scope.is_kind_wide() && entry.scope.is_kind_wide())
            .map(|(key, entry)| {
                // A window from before the login's identity floor describes the
                // previous account.
                let floor = accounts
                    .logins
                    .get(&key.login)
                    .and_then(|record| record.stamps.floor_at_ms);
                let mut windows = entry.limits.windows;
                windows.retain(|window| {
                    floor
                        .zip(window.observed_at)
                        .is_none_or(|(floor, observed)| observed.as_millisecond() >= floor as i64)
                });
                (key.login, ProviderCapacity::from_windows(windows))
            })
            .collect();
        let room = match self.login_source {
            WindowLoginSource::Runtime => RoomLoginSet::for_runtime(runtime),
            WindowLoginSource::Room {
                state,
                project_root,
                machine,
            } => RoomLoginSet::resolve(&state.workspace_record, project_root, machine),
        };
        (room, capacities)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    /// The expression's three-valued truth: `None` is unknown.
    pub truth: Option<bool>,
    pub readings: BTreeMap<String, Option<String>>,
    /// Each forge key held unread by [`Verdict::freshen`], with its reason; each reads `None`.
    pub unread: BTreeMap<String, String>,
}

impl Verdict {
    /// Hold a loop condition's verdict to the forge freshness rule: every forge key is unread
    /// without a source or without a successful probe at or after `fired_at`, the task's fire
    /// stamp, and bare `ci` under the commit fence when `fence` is set. The fence's git reads
    /// run only for a true verdict on a fresh probe. Each unread key reads `None`, and the
    /// verdict's truth is the Kleene walk over what remains: an unread key leaves it unknown only
    /// where the known terms do not settle it. Pass `now` to age a failing lookup's reason.
    pub fn freshen(
        mut self,
        expr: &WhenExpr,
        scope: &Path,
        source: Option<&CiSource>,
        fired_at: Option<Timestamp>,
        now: Option<Timestamp>,
        fence: bool,
    ) -> Self {
        let forge_keys = expr
            .terms()
            .filter(|term| term.reads_forge())
            .map(|term| term.key.as_str())
            .collect::<BTreeSet<_>>();
        self.unread = match source {
            None => forge_keys
                .iter()
                .map(|key| ((*key).to_owned(), "no sidebar source".to_owned()))
                .collect(),
            Some(source) => {
                let checked_at = source.checked_at(scope);
                let floor = Floor {
                    at: fired_at.unwrap_or(Timestamp::MIN),
                    stale: "probed before the last fire or first sight",
                };
                let fence = (fence
                    && self.truth == Some(true)
                    && forge_keys.contains("ci")
                    && checked_at.is_some_and(|at| at >= floor.at))
                .then(|| source.ci_fence(scope))
                .flatten();
                forge_unread(forge_keys, checked_at, floor, fence, |key| {
                    condition::unread_reason(source.probe_unread_reason(key, scope), now)
                })
            }
        };
        for key in self.unread.keys() {
            self.readings.insert(key.clone(), None);
        }
        self.truth = expr.truth(&self.readings);
        self
    }

    /// Each forge term of `expr` that reads nothing, with its reason, on every surface that
    /// shows one: the room-closed words without a `source`, else the hold [`Self::freshen`]
    /// put on it, else the probe's reason for `scope`. Pass `now` to age a failing lookup's
    /// reason.
    pub fn unread_reasons(
        &self,
        expr: &WhenExpr,
        scope: &Path,
        source: Option<&CiSource>,
        now: Option<Timestamp>,
    ) -> BTreeMap<String, String> {
        expr.terms()
            .filter(|term| term.reads_forge())
            .filter(|term| self.readings.get(&term.key).is_none_or(Option::is_none))
            .filter_map(|term| {
                let reason = match (source, self.unread.get(&term.key)) {
                    (None, _) => condition::ROOM_CLOSED.to_owned(),
                    (Some(_), Some(reason)) => reason.clone(),
                    (Some(source), None) => {
                        condition::unread_reason(Some(source.unread_reason(&term.key, scope)?), now)
                    }
                };
                Some((term.key.clone(), reason))
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhenState {
    #[serde(default)]
    pub(super) fingerprint: Option<(String, Option<std::time::Duration>, std::path::PathBuf)>,
    pub since: Timestamp,
    pub fired: bool,
}

impl WhenState {
    pub(super) fn matches_condition(
        &self,
        expr: &WhenExpr,
        hold: Option<std::time::Duration>,
        run_dir: &Path,
    ) -> bool {
        self.fingerprint
            .as_ref()
            .is_some_and(|(when, duration, scope)| {
                when == &expr.to_string() && *duration == hold && scope == run_dir
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionEvidence {
    #[serde(default)]
    pub since: Option<Timestamp>,
    pub when: String,
    pub hold: Option<String>,
    pub held_ms: u64,
    pub readings: BTreeMap<String, Option<String>>,
}

fn read_key(
    raw_key: &str,
    scope: &Path,
    ci_source: Option<&CiSource>,
    provider: Option<&AgentKind>,
    account: Option<&LoginName>,
    windows: &WindowReadings<'_>,
    allow_git: bool,
) -> Option<String> {
    if let Some(key) = TeamStageKey::parse(raw_key) {
        return if allow_git {
            key.read(scope)
        } else {
            key.read_cached(scope)
        };
    }
    if let Some(key) = ForgeKey::parse(raw_key) {
        let source = ci_source?;
        if !allow_git && matches!(key, ForgeKey::Ci(None)) && source.ci_commits(scope).is_some() {
            return None;
        }
        return source.reading(key, scope).map(str::to_owned);
    }
    // WhenExpr and WhenKey can only be constructed through the key-validating parser.
    let span =
        window_span(raw_key).expect("the parser admits only team.stage, forge, and window keys");
    provider.and_then(|kind| windows.left(kind, account, span))
}

pub fn evaluate(
    expr: &WhenExpr,
    scope: &Path,
    ci_source: Option<&CiSource>,
    provider: Option<&AgentKind>,
    account: Option<&LoginName>,
    windows: &WindowReadings<'_>,
) -> Verdict {
    let mut readings = BTreeMap::new();
    for term in expr.terms() {
        readings.entry(term.key.clone()).or_insert_with(|| {
            read_key(
                &term.key, scope, ci_source, provider, account, windows, true,
            )
        });
    }
    Verdict {
        truth: expr.truth(&readings),
        readings,
        unread: BTreeMap::new(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WhenKey(String);

impl WhenKey {
    pub fn parse(raw: &str) -> Result<Self, WhenError> {
        if raw.trim() != raw {
            return Err(WhenError {
                clause: 1,
                position: 1,
                fix: "reading key must not contain leading or trailing whitespace".to_owned(),
            });
        }
        let mut parser = Parser {
            input: raw,
            pos: 0,
            clause: 1,
            depth: 0,
            nodes: 0,
            stages: None,
        };
        let key = parser.key()?;
        if parser.pos != raw.len() {
            return Err(parser.error("unexpected trailing text after reading key"));
        }
        Ok(Self(key))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn reads_forge(&self) -> bool {
        ForgeKey::parse(&self.0).is_some()
    }
}

pub fn read_key_cached(
    key: &WhenKey,
    scope: &Path,
    ci_source: Option<&CiSource>,
    provider: Option<&AgentKind>,
    account: Option<&LoginName>,
    windows: &WindowReadings<'_>,
) -> Option<String> {
    read_key(&key.0, scope, ci_source, provider, account, windows, false)
}

/// Every key a condition term reads, without a `[branch]`.
fn condition_keys() -> Vec<&'static str> {
    [TeamStageKey::NAME]
        .into_iter()
        .chain(ForgeKey::all(None).map(ForgeKey::name))
        .chain(["window.5h.left", "window.7d.left"])
        .collect()
}

/// The span a `window.<span>.left` key reads.
fn window_span(key: &str) -> Option<WindowSpan> {
    key.strip_prefix("window.")?
        .strip_suffix(".left")?
        .parse()
        .ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WhenExpr(Node);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    Term(WhenTerm),
    Not(Box<Self>),
    And(Box<Self>, Box<Self>),
    Or(Box<Self>, Box<Self>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WhenTerm {
    pub key: String,
    op: Op,
    pub values: Vec<String>,
}

/// How a term compares its reading: membership for named states, order for window percents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    In,
    NotIn,
    Ge,
    Le,
    Gt,
    Lt,
}

impl Op {
    /// Comparisons in lexing order: a two-byte token before its one-byte prefix.
    const COMPARISONS: [Self; 4] = [Self::Ge, Self::Le, Self::Gt, Self::Lt];

    fn token(self) -> &'static str {
        match self {
            Self::In => "=",
            Self::NotIn => "!=",
            Self::Ge => ">=",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Lt => "<",
        }
    }
}

impl WhenTerm {
    /// Whether this term reads the room's forge cache.
    pub fn reads_forge(&self) -> bool {
        ForgeKey::parse(&self.key).is_some()
    }

    /// The parsed key of a `team.stage` term, with or without a branch selector.
    pub(in crate::harness) fn team_stage(&self) -> Option<TeamStageKey<'_>> {
        TeamStageKey::parse(&self.key)
    }

    /// Whether the term, `negated` or not, asks a window for at least some room, so that the
    /// window's refill can make it true.
    fn waits_for_room(&self, negated: bool) -> bool {
        window_span(&self.key).is_some()
            && matches!(
                (self.op, negated),
                (Op::Ge | Op::Gt, false) | (Op::Le | Op::Lt, true)
            )
    }

    /// The term's truth over a reading; an unread key (`None`) leaves it unknown.
    pub fn truth(&self, reading: Option<&str>) -> Option<bool> {
        reading.map(|reading| self.matches(reading))
    }

    /// Whether a known reading satisfies the term.
    pub fn matches(&self, reading: &str) -> bool {
        if self.op == Op::In {
            return self.values.iter().any(|value| value == reading);
        }
        if self.op == Op::NotIn {
            return !self.values.iter().any(|value| value == reading);
        }
        let (Ok(reading), Some(Ok(bound))) = (
            reading.parse::<u8>(),
            self.values.first().map(|value| value.parse::<u8>()),
        ) else {
            return false;
        };
        match self.op {
            Op::Ge => reading >= bound,
            Op::Le => reading <= bound,
            Op::Gt => reading > bound,
            Op::Lt => reading < bound,
            Op::In | Op::NotIn => unreachable!("membership returned above"),
        }
    }
}

impl fmt::Display for WhenTerm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}{}{}",
            self.key,
            self.op.token(),
            self.values.join(",")
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("clause {clause}, position {position}: {fix}")]
pub struct WhenError {
    clause: usize,
    position: usize,
    fix: String,
}

impl WhenError {
    pub fn fix(&self) -> &str {
        &self.fix
    }
}

impl WhenExpr {
    /// Three-valued (Kleene) truth: an unread leaf is unknown, `true || unknown` is true and
    /// `false && unknown` is false. Every reader of a condition decides on this one walk.
    pub fn truth(&self, readings: &BTreeMap<String, Option<String>>) -> Option<bool> {
        self.0.truth(readings)
    }

    /// Leaves met, counting repeats; a leaf over an unread key counts as not read. A
    /// `satisfied` expression counts every leaf met.
    pub(super) fn condition_count(
        &self,
        readings: &[(String, Option<String>)],
        satisfied: bool,
    ) -> Option<ConditionCount> {
        if !self.0.is_conjunction() {
            return None;
        }
        let mut count = ConditionCount {
            met: 0,
            total: 0,
            not_read: 0,
        };
        for (term, negated) in self.leaves() {
            count.total += 1;
            let reading = readings
                .iter()
                .find(|(key, _)| key == &term.key)
                .and_then(|(_, value)| value.as_deref());
            match term.truth(reading).map(|truth| truth != negated) {
                _ if satisfied => count.met += 1,
                Some(true) => count.met += 1,
                Some(false) => {}
                None => count.not_read += 1,
            }
        }
        Some(count)
    }

    /// The leaf that keeps the expression from true, and whether it sits under a negation.
    pub fn blocking_term(&self, verdict: &Verdict) -> (&WhenTerm, bool) {
        self.0.blocking_term(&verdict.readings, true)
    }

    /// The first `pr[...]=merged` term outside any negation whose pull request reads
    /// `closed`, when the expression stays false with every other term met.
    pub fn closed_pr_term(&self, readings: &[(String, Option<String>)]) -> Option<&WhenTerm> {
        let reading = |key: &str| {
            readings
                .iter()
                .find(|(read, _)| read == key)
                .and_then(|(_, value)| value.as_deref())
        };
        self.leaves()
            .filter(|(term, negated)| {
                !negated
                    && matches!(ForgeKey::parse(&term.key), Some(ForgeKey::Pr(_)))
                    && term.op == Op::In
                    && term.values.iter().any(|value| value == "merged")
                    && reading(&term.key) == Some("closed")
                    && !term.matches("closed")
            })
            .map(|(term, _)| term)
            .find(|closed| !self.0.holds_with_others_met(&closed.key, false))
    }

    pub fn parse(clauses: &[String]) -> Result<Self, WhenError> {
        Self::parse_with_stages(clauses, None)
    }

    /// Validate stage names against the effective configuration at admission.
    pub fn parse_with_stages(
        clauses: &[String],
        stages: Option<&std::collections::BTreeSet<String>>,
    ) -> Result<Self, WhenError> {
        let mut joined = None;
        let mut nodes = 0;
        for (index, clause) in clauses.iter().enumerate() {
            let mut parser = Parser {
                input: clause,
                pos: 0,
                clause: index + 1,
                depth: 0,
                nodes,
                stages,
            };
            if joined.is_some() {
                parser.node()?;
            }
            let node = parser.or()?;
            parser.space();
            if parser.pos != clause.len() {
                return Err(parser.error(if parser.rest().starts_with(')') {
                    "unbalanced parentheses; remove the extra ')'"
                } else {
                    "expected && or || between terms"
                }));
            }
            nodes = parser.nodes;
            joined = Some(match joined {
                None => node,
                Some(previous) => Node::And(Box::new(previous), Box::new(node)),
            });
        }
        joined.map(Self).ok_or_else(|| WhenError {
            clause: 1,
            position: 1,
            fix: "empty term; use key=value".to_owned(),
        })
    }

    /// Leaf terms in expression order, including repeated keys.
    pub fn terms(&self) -> impl Iterator<Item = &WhenTerm> {
        self.leaves().map(|(term, _)| term)
    }

    /// Leaf terms in expression order, each with whether an odd number of `!` wraps it:
    /// a leaf's truth is `term.truth(reading)` flipped when `negated`.
    pub fn leaves(&self) -> impl Iterator<Item = (&WhenTerm, bool)> {
        let mut leaves = Vec::new();
        self.0.leaves(false, &mut leaves);
        leaves.into_iter()
    }

    /// Whether any term reads the room's forge cache.
    pub fn reads_forge(&self) -> bool {
        self.terms().any(WhenTerm::reads_forge)
    }

    /// Branch selectors named by forge terms, including repeats.
    pub(crate) fn forge_branches(&self) -> impl Iterator<Item = &str> {
        self.terms()
            .filter_map(|term| ForgeKey::parse(&term.key)?.branch())
    }

    /// The first key that reads the scope checkout rather than a named branch.
    pub fn scope_checkout_key(&self) -> Option<&str> {
        self.terms()
            .find(|term| {
                TeamStageKey::parse(&term.key).is_some_and(|key| key.branch().is_none())
                    || ForgeKey::parse(&term.key).is_some_and(|key| key.branch().is_none())
            })
            .map(|term| term.key.as_str())
    }

    /// The spans the expression's `window.*` terms read, in expression order.
    pub fn window_spans(&self) -> impl Iterator<Item = WindowSpan> {
        self.terms().filter_map(|term| window_span(&term.key))
    }

    /// Unique readings in expression order rather than the map's key order.
    pub fn readings<'a>(
        &'a self,
        verdict: &'a Verdict,
    ) -> impl Iterator<Item = (&'a str, Option<&'a str>)> {
        let mut seen = std::collections::BTreeSet::new();
        self.terms()
            .filter(move |term| seen.insert(term.key.as_str()))
            .map(|term| {
                (
                    term.key.as_str(),
                    verdict
                        .readings
                        .get(&term.key)
                        .and_then(|value| value.as_deref()),
                )
            })
    }
}

impl fmt::Display for WhenExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.display(f, 0)
    }
}

impl Node {
    fn is_conjunction(&self) -> bool {
        match self {
            Self::Term(_) => true,
            Self::And(left, right) => left.is_conjunction() && right.is_conjunction(),
            Self::Not(node) => {
                let mut literal = node.as_ref();
                while let Self::Not(inner) = literal {
                    literal = inner;
                }
                matches!(literal, Self::Term(_))
            }
            Self::Or(..) => false,
        }
    }

    fn blocking_term(
        &self,
        readings: &BTreeMap<String, Option<String>>,
        expected: bool,
    ) -> (&WhenTerm, bool) {
        match self {
            Self::Term(term) => (term, !expected),
            Self::Not(node) => node.blocking_term(readings, !expected),
            // A child sharing the node's own truth decides it, so an unread child that the
            // known one outweighs is never named.
            Self::And(left, right) | Self::Or(left, right) => {
                if left.truth(readings) == self.truth(readings) {
                    left.blocking_term(readings, expected)
                } else {
                    right.blocking_term(readings, expected)
                }
            }
        }
    }

    /// Truth with every term on `closed` reading `closed` and every other term met.
    fn holds_with_others_met(&self, closed: &str, negated: bool) -> bool {
        match self {
            Self::Term(term) if term.key == closed => term.matches("closed"),
            Self::Term(_) => !negated,
            Self::Not(node) => !node.holds_with_others_met(closed, !negated),
            Self::And(left, right) => {
                left.holds_with_others_met(closed, negated)
                    && right.holds_with_others_met(closed, negated)
            }
            Self::Or(left, right) => {
                left.holds_with_others_met(closed, negated)
                    || right.holds_with_others_met(closed, negated)
            }
        }
    }

    fn leaves<'a>(&'a self, negated: bool, leaves: &mut Vec<(&'a WhenTerm, bool)>) {
        match self {
            Self::Term(term) => leaves.push((term, negated)),
            Self::Not(node) => node.leaves(!negated, leaves),
            Self::And(left, right) | Self::Or(left, right) => {
                left.leaves(negated, leaves);
                right.leaves(negated, leaves);
            }
        }
    }

    fn truth(&self, readings: &BTreeMap<String, Option<String>>) -> Option<bool> {
        match self {
            Self::Term(term) => term.truth(readings.get(&term.key).and_then(Option::as_deref)),
            Self::Not(node) => node.truth(readings).map(|value| !value),
            Self::And(left, right) => match (left.truth(readings), right.truth(readings)) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            },
            Self::Or(left, right) => match (left.truth(readings), right.truth(readings)) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            },
        }
    }

    fn display(&self, f: &mut fmt::Formatter<'_>, parent: u8) -> fmt::Result {
        let precedence = match self {
            Self::Or(..) => 1,
            Self::And(..) => 2,
            Self::Not(_) => 3,
            Self::Term(_) => 4,
        };
        if precedence < parent {
            f.write_str("(")?;
        }
        match self {
            Self::Term(term) => write!(f, "{term}")?,
            Self::Not(node) => {
                f.write_str("!")?;
                node.display(f, precedence)?;
            }
            Self::And(left, right) | Self::Or(left, right) => {
                left.display(f, precedence)?;
                f.write_str(if matches!(self, Self::And(..)) {
                    " && "
                } else {
                    " || "
                })?;
                right.display(f, precedence)?;
            }
        }
        if precedence < parent {
            f.write_str(")")?;
        }
        Ok(())
    }
}

struct Parser<'a> {
    input: &'a str,
    pos: usize,
    clause: usize,
    depth: usize,
    nodes: usize,
    stages: Option<&'a std::collections::BTreeSet<String>>,
}

impl Parser<'_> {
    fn node(&mut self) -> Result<(), WhenError> {
        if self.nodes >= 128 {
            return Err(self.error("expression exceeds 128 nodes; simplify the condition"));
        }
        self.nodes += 1;
        Ok(())
    }

    fn rest(&self) -> &str {
        &self.input[self.pos..]
    }
    fn space(&mut self) {
        self.pos += self.rest().len() - self.rest().trim_start().len();
    }
    fn take(&mut self, token: &str) -> bool {
        self.space();
        if self.rest().starts_with(token) {
            self.pos += token.len();
            true
        } else {
            false
        }
    }
    fn error(&self, fix: impl Into<String>) -> WhenError {
        WhenError {
            clause: self.clause,
            position: self.input[..self.pos].chars().count() + 1,
            fix: fix.into(),
        }
    }
    fn word(&mut self) -> Result<String, WhenError> {
        self.space();
        let len = self
            .rest()
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(byte))
            .count();
        if len == 0 {
            return Err(self.error("empty term; use key=value"));
        }
        let word = self.rest()[..len].to_owned();
        self.pos += len;
        Ok(word)
    }

    fn key(&mut self) -> Result<String, WhenError> {
        let mut key = self.word()?;
        let forge_keys = ForgeKey::all(None).map(ForgeKey::name);
        let branch_keys = std::iter::once(TeamStageKey::NAME)
            .chain(forge_keys)
            .collect::<Vec<_>>()
            .join(", ");
        if key != TeamStageKey::NAME
            && window_span(&key).is_none()
            && ForgeKey::parse(&key).is_none()
        {
            let keys = condition_keys();
            let suggestion = crate::utils::suggest::nearest_name(&key, keys.iter().copied())
                .map(|name| format!("did you mean {name}? "))
                .unwrap_or_default();
            return Err(self.error(format!(
                "{suggestion}unknown key; keys: {}; {branch_keys} also accept [branch]",
                keys.join(", "),
            )));
        }
        if !self.take("[") {
            return Ok(key);
        }
        if window_span(&key).is_some() {
            return Err(self.error(format!(
                "{key} cannot take a branch selector; only {branch_keys} take one; use {key}>=40"
            )));
        }
        let value = ForgeKey::parse(&key).map_or("Done", |forge| forge.values()[0]);
        let fix = format!("{key}[branch]={value}");
        let Some(end) = self.rest().find(']') else {
            return Err(self.error(format!("missing ']' in branch selector; use {fix}")));
        };
        let branch = &self.rest()[..end];
        if branch.is_empty() || branch.chars().any(|ch| ch.is_whitespace() || ch == '[') {
            return Err(self.error(format!(
                "branch selector must be nonempty, without whitespace, '[' or ']'; use {fix}"
            )));
        }
        key.push('[');
        key.push_str(branch);
        key.push(']');
        self.pos += end + 1;
        Ok(key)
    }
    fn or(&mut self) -> Result<Node, WhenError> {
        let mut left = self.and()?;
        while self.take("||") {
            self.node()?;
            self.operand()?;
            left = Node::Or(Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }
    fn and(&mut self) -> Result<Node, WhenError> {
        let mut left = self.not()?;
        while self.take("&&") {
            self.node()?;
            self.operand()?;
            left = Node::And(Box::new(left), Box::new(self.not()?));
        }
        Ok(left)
    }
    fn operand(&mut self) -> Result<(), WhenError> {
        self.space();
        if self.rest().is_empty() || self.rest().starts_with(')') {
            return Err(self.error("dangling operator; add a term"));
        }
        Ok(())
    }
    fn not(&mut self) -> Result<Node, WhenError> {
        if self.depth >= 128 {
            return Err(self.error("expression nesting is too deep; simplify the condition"));
        }
        self.depth += 1;
        let node = if self.take("!") {
            self.node()?;
            self.operand()?;
            Node::Not(Box::new(self.not()?))
        } else if self.take("(") {
            let node = self.or()?;
            if !self.take(")") {
                return Err(self.error("unbalanced parentheses; add ')'"));
            }
            node
        } else {
            self.node()?;
            let key = self.key()?;
            if window_span(&key).is_some() {
                return self.window_term(key);
            }
            let forge_key = ForgeKey::parse(&key);
            if Op::COMPARISONS.iter().any(|op| self.take(op.token())) {
                let value = self.word()?;
                return Err(self.error(format!(
                    "comparisons apply only to window keys; use {key}={value}"
                )));
            }
            let op = if self.take("!=") {
                Op::NotIn
            } else if self.take("=") {
                Op::In
            } else {
                return Err(self.error("expected '=' or '!='; use key=value"));
            };
            let mut values = vec![self.word()?];
            while self.take(",") {
                values.push(self.word()?);
            }
            if values.iter().any(|value| value == "unknown") {
                return Err(self.error(
                    "unknown is not a value: a term over an unread key is unknown by itself; \
                     match a value the key reads",
                ));
            }
            if TeamStageKey::parse(&key).is_some()
                && let Some(stages) = self.stages
            {
                for value in &values {
                    if !stages.contains(value) {
                        let suggestion = crate::utils::suggest::nearest_name(
                            value,
                            stages.iter().map(String::as_str),
                        )
                        .map(|name| format!("did you mean {name}? "))
                        .unwrap_or_default();
                        return Err(self.error(format!(
                            "{suggestion}no team defines stage {value}; stages: {}",
                            stages.iter().cloned().collect::<Vec<_>>().join(", ")
                        )));
                    }
                }
            }
            if let Some(allowed) = forge_key.map(ForgeKey::values)
                && let Some(value) = values
                    .iter()
                    .find(|value| !allowed.contains(&value.as_str()))
            {
                let suggestion =
                    crate::utils::suggest::nearest_name(value, allowed.iter().copied())
                        .map(|name| format!("did you mean {name}? "))
                        .unwrap_or_default();
                return Err(self.error(format!(
                    "{suggestion}unknown {key} value; values: {}",
                    allowed.join(", ")
                )));
            }
            Node::Term(WhenTerm { key, op, values })
        };
        self.depth -= 1;
        Ok(node)
    }

    /// A `window.<span>.left` comparison against a whole percent.
    fn window_term(&mut self, key: String) -> Result<Node, WhenError> {
        if self.take("!=") {
            let bound = self.percent(&key, Op::Lt)?;
            return Err(self.error(format!(
                "!= is not supported; use {key}<{bound} || {key}>{bound}"
            )));
        }
        if let Some(op) = Op::COMPARISONS.into_iter().find(|op| self.take(op.token())) {
            let bound = self.percent(&key, op)?;
            return Ok(Node::Term(WhenTerm {
                key,
                op,
                values: vec![bound.to_string()],
            }));
        }
        if self.take("=") {
            let bound = self.percent(&key, Op::Ge)?;
            return Err(self.error(format!(
                "= is not supported on window keys; use {key}>={bound} && {key}<={bound}"
            )));
        }
        Err(self.error(format!(
            "expected a comparison (>=, <=, >, <); use {key}>=40"
        )))
    }

    fn percent(&mut self, key: &str, op: Op) -> Result<u8, WhenError> {
        let op = op.token();
        let Ok(word) = self.word() else {
            return Err(self.error(format!(
                "expected a whole percent from 0 to 100; use {key}{op}40"
            )));
        };
        match word.parse::<i64>() {
            Ok(value) => u8::try_from(value)
                .ok()
                .filter(|percent| *percent <= 100)
                .ok_or_else(|| {
                    self.error(format!(
                        "percent left runs from 0 to 100; use {key}{op}{}",
                        value.clamp(0, 100)
                    ))
                }),
            Err(_) => Err(self.error(format!(
                "expected a whole percent from 0 to 100; use {key}{op}40"
            ))),
        }
    }
}

#[cfg(test)]
#[path = "when_tests.rs"]
mod tests;
