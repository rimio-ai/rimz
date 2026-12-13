//! Per-worktree git facts: activity-tiered, single-flighted refreshes and parsers.
//! Local facts combine status and numstat against the trunk merge-base; matching
//! HEAD, merge-base and dirty-record metadata reuse tracked `+/-` without numstat.
//! Checkout ancestry resolves HEAD/trunk in-process when possible; one folded
//! `rev-parse` supplies HEAD/branch/merge state when that read fails. Commit facts
//! (ahead/behind, landed, did_work) can carry forward while HEAD, trunk and the
//! clean verdict stay unchanged. An unborn HEAD makes the fallback `rev-parse`
//! fail, leaving HEAD/branch/merge facts absent until the first commit.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{RefreshPass, git_line, git_output};
use crate::PaneId;
use crate::agents::AgentStatus;
use crate::disk::atomic;
use crate::disk::single_flight::{self, Coalesced};
use crate::sidebar::timing::{
    DIFF_STATS_FOCUSED_COMMIT_TTL, DIFF_STATS_FOCUSED_LOCAL_TTL, DIFF_STATS_HIBERNATED_TTL,
    DIFF_STATS_IDLE_TTL, DIFF_STATS_QUIET_TTL, DIFF_STATS_RETIRED_TTL, DIFF_STATS_STAMP_FLUSH_TTL,
    DIFF_STATS_TTL, WORKTREE_ROOTS_TTL,
};
use crate::store::snapshot::{SidebarSnapshot, SidebarWorktreeGroup};
use crate::utils::time::unix_now_ms;
use crate::worktree::{self, LandedVerdict};

/// How a non-producing sidebar waits for the elected producer's diff-stats
/// write before refreshing locally. ~1.5s total (75 × 20ms) — wide enough for
/// coverage-instrumented git chains, yet still under the ~2s backstop tick.
const DIFF_STATS_WAIT_STEP: Duration = Duration::from_millis(20);
const DIFF_STATS_WAIT_STEPS: u32 = 75;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::sidebar) struct DiffStats {
    pub added: u32,
    pub removed: u32,
}

pub(in crate::sidebar) fn read_diff_stats_cache(path: &Path) -> Arc<DiffStatsCache> {
    crate::disk::parse_cache::read_json_cache_matching(path, |_| true)
}

pub(in crate::sidebar) fn read_group_roots_cache(path: &Path) -> Arc<Option<WorktreeRootsCache>> {
    crate::disk::parse_cache::read_json_cache_matching(path, Option::is_some)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DiffStatsCache {
    /// Bounded by retirement: the elected writer of a refreshing pass drops an
    /// entry its pass does not need once both stamps are older than
    /// `DIFF_STATS_RETIRED_TTL`; other passes leave the map as published.
    pub entries: BTreeMap<String, DiffStatsCacheEntry>,
}

type FirstParentSet = Arc<HashSet<String>>;
type FirstParentSlot = Arc<OnceLock<Option<FirstParentSet>>>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RefreshStamps {
    local: u64,
    commit: Option<u64>,
}

impl RefreshStamps {
    fn from_entry(entry: &DiffStatsCacheEntry) -> Self {
        Self {
            local: entry.refreshed_at_ms,
            commit: entry.commit_refreshed_at_ms,
        }
    }

    fn merge(self, other: Self) -> Self {
        Self {
            local: self.local.max(other.local),
            commit: match (self.commit, other.commit) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            },
        }
    }

    fn newest(self) -> u64 {
        self.local.max(self.commit.unwrap_or(0))
    }

    fn oldest(self) -> u64 {
        self.local.min(self.commit.unwrap_or(0))
    }

    fn local_fresh_for(self, now_ms: u64, ttl: Duration) -> bool {
        now_ms.saturating_sub(self.local) <= ttl.as_millis() as u64
    }

    fn commit_fresh_for(self, now_ms: u64, ttl: Duration) -> bool {
        self.commit
            .is_some_and(|stamp| now_ms.saturating_sub(stamp) <= ttl.as_millis() as u64)
    }

    fn leads_by_more_than(self, disk: Self, bound_ms: u64) -> bool {
        self.local.saturating_sub(disk.local) > bound_ms
            || self
                .commit
                .is_some_and(|commit| commit.saturating_sub(disk.commit.unwrap_or(0)) > bound_ms)
    }
}

fn effective_stamps(
    entry: &DiffStatsCacheEntry,
    stamps: &HashMap<String, RefreshStamps>,
    path: &str,
) -> RefreshStamps {
    let disk = RefreshStamps::from_entry(entry);
    stamps
        .get(path)
        .copied()
        .map_or(disk, |mem| disk.merge(mem))
}

/// Long-lived producer state for content-derived Git facts and unpublished
/// freshness stamps. Unneeded roots retain only unexpired lock windows and
/// unretired stamps.
#[derive(Debug, Default)]
pub(super) struct GitRefreshState {
    untracked: HashMap<String, UntrackedLineMemo>,
    hibernated: BTreeSet<String>,
    index_refresh: HashMap<String, IndexRefreshState>,
    first_parents: HashMap<PathBuf, (String, FirstParentSet)>,
    path_repos: HashMap<String, PathBuf>,
    stamps: HashMap<String, RefreshStamps>,
}

#[derive(Clone, Copy, Debug, Default)]
struct IndexRefreshState {
    stale_entries: u64,
    last_locked_at: Option<Instant>,
}

const INDEX_REFRESH_STALE_THRESHOLD: u64 = 128;
const INDEX_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

impl IndexRefreshState {
    fn may_lock(&self, now: Instant) -> bool {
        self.stale_entries >= INDEX_REFRESH_STALE_THRESHOLD
            && self.last_locked_at.is_none_or(|started| {
                now.saturating_duration_since(started) >= INDEX_REFRESH_INTERVAL
            })
    }
}

impl GitRefreshState {
    fn retain_needed(&mut self, needed: &[String], now_ms: u64) {
        self.untracked
            .retain(|path, _| needed.iter().any(|needed| needed == path));
        let now = Instant::now();
        self.index_refresh.retain(|path, state| {
            needed.iter().any(|needed| needed == path)
                || state.last_locked_at.is_some_and(|started| {
                    now.saturating_duration_since(started) < INDEX_REFRESH_INTERVAL
                })
        });
        self.path_repos
            .retain(|path, _| needed.iter().any(|needed| needed == path));
        let active_repos: HashSet<&PathBuf> = self.path_repos.values().collect();
        self.first_parents
            .retain(|repo, _| active_repos.contains(repo));
        self.stamps.retain(|path, stamp| {
            needed.iter().any(|needed| needed == path)
                || now_ms.saturating_sub(stamp.newest())
                    <= DIFF_STATS_RETIRED_TTL.as_millis() as u64
        });
    }

    fn record_stamps(&mut self, path: &str, stamps: RefreshStamps) {
        if let Some(existing) = self.stamps.get_mut(path) {
            *existing = existing.merge(stamps);
        } else {
            self.stamps.insert(path.to_owned(), stamps);
        }
    }

    fn replace_if_successful(&mut self, path: String, memo: Option<UntrackedLineMemo>) {
        if let Some(memo) = memo {
            self.untracked.insert(path, memo);
        }
    }

    fn record_repo(&mut self, path: String, common_dir: Option<PathBuf>) {
        match common_dir {
            Some(common_dir) => {
                self.path_repos.insert(path, common_dir);
            }
            None => {
                self.path_repos.remove(&path);
            }
        }
    }

    fn record_first_parents(&mut self, scanned: Vec<(PathBuf, String, FirstParentSet)>) {
        for (repo, trunk_sha, commits) in scanned {
            self.first_parents.insert(repo, (trunk_sha, commits));
        }
    }
}

#[derive(Default)]
struct PassLandedMemos {
    by_repo: Mutex<HashMap<PathBuf, Arc<OnceLock<worktree::LandedMemo>>>>,
}

impl PassLandedMemos {
    fn proof_oids(
        &self,
        repo_common_dir: &Path,
        worktree: &Path,
        comparison_oid: &str,
        head_oid: &str,
        ahead: u32,
    ) -> LandedVerdict {
        let slot = {
            let mut guard = self
                .by_repo
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(
                guard
                    .entry(repo_common_dir.to_path_buf())
                    .or_insert_with(|| Arc::new(OnceLock::new())),
            )
        };
        let memo = slot.get_or_init(|| {
            worktree::LandedMemo::load_bounded(worktree, super::GIT_COMMAND_TIMEOUT)
        });
        memo.proof_oids(
            worktree,
            comparison_oid,
            head_oid,
            ahead,
            Some(super::GIT_COMMAND_TIMEOUT),
        )
    }

    fn save_dirty(&self) {
        let slots: Vec<Arc<OnceLock<worktree::LandedMemo>>> = self
            .by_repo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        for slot in slots {
            if let Some(memo) = slot.get() {
                memo.save_if_dirty();
            }
        }
    }
}

struct PassFirstParents<'a> {
    prior: &'a HashMap<PathBuf, (String, FirstParentSet)>,
    scanned: Mutex<HashMap<(PathBuf, String), FirstParentSlot>>,
}

impl<'a> PassFirstParents<'a> {
    fn new(prior: &'a HashMap<PathBuf, (String, FirstParentSet)>) -> Self {
        Self {
            prior,
            scanned: Mutex::new(HashMap::new()),
        }
    }

    fn contains(
        &self,
        repo_common_dir: &Path,
        trunk_sha: &str,
        worktree: &Path,
        head_sha: &str,
    ) -> Option<bool> {
        if let Some((cached_trunk, commits)) = self.prior.get(repo_common_dir)
            && cached_trunk == trunk_sha
        {
            return Some(commits.contains(head_sha));
        }
        let slot = {
            let mut guard = self
                .scanned
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(
                guard
                    .entry((repo_common_dir.to_path_buf(), trunk_sha.to_owned()))
                    .or_insert_with(|| Arc::new(OnceLock::new())),
            )
        };
        let commits = slot.get_or_init(|| {
            worktree::trunk_first_parent_commits(
                worktree,
                trunk_sha,
                Some(super::GIT_COMMAND_TIMEOUT),
            )
            .map(Arc::new)
        });
        commits.as_ref().map(|commits| commits.contains(head_sha))
    }

    fn into_succeeded(self) -> Vec<(PathBuf, String, FirstParentSet)> {
        self.scanned
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .into_iter()
            .filter_map(|((repo, trunk_sha), slot)| {
                let commits = slot.get()?.as_ref().map(Arc::clone)?;
                Some((repo, trunk_sha, commits))
            })
            .collect()
    }
}

struct CommitRefreshPass<'a> {
    memos: &'a PassLandedMemos,
    first_parents: &'a PassFirstParents<'a>,
}

type UntrackedLineMemo = BTreeMap<String, UntrackedLineMemoEntry>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct UntrackedLineMemoEntry {
    modified: SystemTime,
    len: u64,
    added: u32,
}

/// The `lanes/group-roots.json` record: the repo's worktree checkout roots,
/// published whole by the producer's root enumeration, its one writer, and
/// cached under `WORKTREE_ROOTS_TTL` with a session-boundary refresh floor. The
/// set changes only on `git worktree add/remove`, so grouping reuses it across
/// ticks instead of forking `git worktree list` every snapshot.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::sidebar) struct WorktreeRootsCache {
    pub refreshed_at_ms: u64,
    pub roots: Vec<PathBuf>,
    /// Exact checkout-root to RimZ marker-name classifications.
    pub marker_names: BTreeMap<PathBuf, String>,
}

impl WorktreeRootsCache {
    /// Saturating, so a clock that ran backwards reads fresh rather than
    /// re-enumerating every tick.
    pub(in crate::sidebar) fn is_fresh(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.refreshed_at_ms) <= WORKTREE_ROOTS_TTL.as_millis() as u64
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::sidebar) struct CommitFactsKey {
    pub head_sha: String,
    pub trunk_sha: String,
    pub trunk: String,
    pub clean: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker_base_ref: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DiffStatsCacheEntry {
    /// Pass-start stamp for local/edit-sensitive facts: churn, dirty/untracked
    /// state, and live branch label.
    pub refreshed_at_ms: u64,
    /// Pass-start stamp for commit/PR facts: ahead/behind and landed markers.
    /// `None` means stale for entries written before the split.
    #[serde(default)]
    pub commit_refreshed_at_ms: Option<u64>,
    pub added: Option<u32>,
    pub removed: Option<u32>,
    /// Commits the worktree carries ahead of the trunk (`rev-list --count
    /// <merge-base>..HEAD`), refreshed on the same git tick as the diff.
    #[serde(default)]
    pub commits: Option<u32>,
    /// Commits the trunk has advanced past the fork point (`rev-list --count
    /// <merge-base>..<trunk>`), refreshed on the same git tick.
    #[serde(default)]
    pub behind: Option<u32>,
    /// The trunk ref the stats compared against, as the shared trunk rule
    /// resolved it (`origin/HEAD`, then `main`, then `master`). Names the
    /// header's `≡` equal and `✓` clear markers.
    #[serde(default)]
    pub trunk: Option<String>,
    /// Live branch resolved from the worktree path, cached under the same TTL
    /// as the diff stats so the group header tracks `git checkout` without a
    /// git call every tick.
    #[serde(default)]
    pub branch: Option<String>,
    /// Whether the working tree is clean — `git status --porcelain` emptiness,
    /// untracked files included — the safe-to-remove verdict both content-landed
    /// markers (`≡` at the trunk tip, `✓` behind it) require. `None` on an old
    /// cache entry or a failed status read, which the renderer treats as not
    /// proven clean.
    #[serde(default)]
    pub clean: Option<bool>,
    /// Whether committed content is proven landed on the resolved trunk.
    /// `None` means unknown or an old cache entry.
    #[serde(default)]
    pub landed: Option<bool>,
    /// Whether the worktree carries work of its own: HEAD moved past the RimZ
    /// worktree marker's `base_ref` on a lineage outside the trunk's
    /// first-parent chain. `None` means the checkout is unmarked or unreadable.
    #[serde(default)]
    pub did_work: Option<bool>,
    /// Pull-request provenance stamped by `worktree create --from-pr`.
    #[serde(default)]
    pub from_pr: Option<u64>,
    /// Whether git reports an in-progress rebase, merge, or cherry-pick in the
    /// worktree. `None` means the probe could not inspect git paths.
    #[serde(default)]
    pub merge_in_progress: Option<bool>,
    /// HEAD sha observed while resolving ancestry facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    /// Trunk sha observed while resolving ancestry facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trunk_sha: Option<String>,
    /// Merge-base between HEAD and the resolved trunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_base: Option<String>,
    /// HEAD sha the stored `added`/`removed` were measured at, or reused for.
    /// Unlike `head_sha`, a commit-only refresh leaves it alone, so it names
    /// the commits behind the numbers. `None` when no diff ran or was reused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats_head_sha: Option<String>,
    /// Merge-base the stored `added`/`removed` were measured against; pairs
    /// with `stats_head_sha`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats_merge_base: Option<String>,
    /// SHA-256 of the measured tracked status records, path metadata and
    /// submodule HEADs. `None` without stats or complete status provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats_dirty_key: Option<String>,
    /// The untracked share of `added`, recomputed after each successful status.
    /// `None` without stats or a successful status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untracked_added: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::sidebar) commit_key: Option<CommitFactsKey>,
}

impl DiffStatsCacheEntry {
    /// Local-fact freshness under the caller's tier. Saturating, so a clock
    /// that ran backwards reads fresh rather than re-forking every tick.
    #[cfg(test)]
    fn local_fresh_for(&self, now_ms: u64, ttl: Duration) -> bool {
        RefreshStamps::from_entry(self).local_fresh_for(now_ms, ttl)
    }

    /// Commit-fact freshness under the caller's tier. Old entries with no
    /// split stamp are commit-stale and get re-probed once.
    #[cfg(test)]
    fn commit_fresh_for(&self, now_ms: u64, ttl: Duration) -> bool {
        RefreshStamps::from_entry(self).commit_fresh_for(now_ms, ttl)
    }

    fn same_facts(&self, other: &Self) -> bool {
        let Self {
            refreshed_at_ms: _,
            commit_refreshed_at_ms: _,
            added,
            removed,
            commits,
            behind,
            trunk,
            branch,
            clean,
            landed,
            did_work,
            from_pr,
            merge_in_progress,
            head_sha,
            trunk_sha,
            merge_base,
            stats_head_sha,
            stats_merge_base,
            stats_dirty_key,
            untracked_added,
            commit_key,
        } = self;
        *added == other.added
            && *removed == other.removed
            && *commits == other.commits
            && *behind == other.behind
            && *trunk == other.trunk
            && *branch == other.branch
            && *clean == other.clean
            && *landed == other.landed
            && *did_work == other.did_work
            && *from_pr == other.from_pr
            && *merge_in_progress == other.merge_in_progress
            && *head_sha == other.head_sha
            && *trunk_sha == other.trunk_sha
            && *merge_base == other.merge_base
            && *stats_head_sha == other.stats_head_sha
            && *stats_merge_base == other.stats_merge_base
            && *stats_dirty_key == other.stats_dirty_key
            && *untracked_added == other.untracked_added
            && *commit_key == other.commit_key
    }

    pub(in crate::sidebar) fn stats(&self) -> Option<DiffStats> {
        self.added
            .zip(self.removed)
            .map(|(added, removed)| DiffStats { added, removed })
    }
}

pub(in crate::sidebar) fn is_trunk_branch(branch: &str, trunk: Option<&str>) -> bool {
    trunk.map(|trunk| trunk.strip_prefix("origin/").unwrap_or(trunk)) == Some(branch)
}

fn entry_limit(pass: RefreshPass) -> Option<usize> {
    match pass {
        RefreshPass::Host => Some(MAX_HOST_PASS_ENTRIES),
        RefreshPass::OneShot => None,
    }
}

fn spawn_budget_for_pass(pass: RefreshPass, prior_spawns: u64) -> Option<u64> {
    match pass {
        RefreshPass::Host => {
            Some(crate::sidebar::meter::TICK_SPAWN_BUDGET.saturating_sub(prior_spawns))
        }
        RefreshPass::OneShot => None,
    }
}

/// Refresh the producer's per-worktree git facts. The git forks are the
/// producer's job — consumers and the fetch worker project the published cache
/// without reaching here.
pub(super) fn refresh_diff_stats_for(
    snapshot: &SidebarSnapshot,
    runtime: &crate::RuntimePaths,
    pass: RefreshPass,
    state: &mut GitRefreshState,
    probe_demand: &BTreeMap<String, BTreeSet<String>>,
    prior_spawns: u64,
) {
    let cache_path = runtime.diff_stats_path();
    let now_ms = unix_now_ms();
    // Focus tiers edit-sensitive facts first; activity gates recently worked
    // background worktrees. Hibernated roots take the slowest tier unless a
    // live condition demands their facts.
    let condition_scopes = probe_demand.keys().cloned().collect();
    let hibernated = hibernated_worktree_paths(snapshot, &condition_scopes);
    let needed = needed_worktree_paths(snapshot, condition_scopes);
    let focused = focused_worktree_paths(snapshot);
    let hot = hot_worktree_paths(snapshot);
    let _ = refresh_diff_stats(
        &cache_path,
        runtime,
        &needed,
        &focused,
        &hot,
        &hibernated,
        now_ms,
        pass,
        prior_spawns,
        state,
    );
}

/// The live worktree paths this snapshot needs git facts for: a git-backed
/// group whose place is a live directory, de-duplicated so groups sharing a
/// place (a named lane at trunk and trunk's own lane) and live CI conditions
/// for one dir share a single git read.
pub(super) fn needed_worktree_paths(
    snapshot: &SidebarSnapshot,
    condition_scopes: BTreeSet<String>,
) -> Vec<String> {
    let mut needed: Vec<String> = condition_scopes.into_iter().collect();
    for group in snapshot.worktree_groups.iter() {
        let Some(path) = git_backed_worktree_path(group) else {
            continue;
        };
        if !needed.iter().any(|known| known == &path) {
            needed.push(path);
        }
    }
    needed
}

/// Producer demand adds directory liveness to the model's shared git admission.
fn git_backed_worktree_path(group: &SidebarWorktreeGroup) -> Option<String> {
    group
        .git_checkout()
        .filter(|path| path.is_dir())
        .map(|path| path.to_string_lossy().into_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HotWorktree {
    latest_activity_ms: u64,
    tool_hooked: bool,
}

/// Hot paths, each with the latest agent activity of its hot groups and
/// whether every agent kind in those groups supplies native tool hooks.
pub(super) fn hot_worktree_paths(snapshot: &SidebarSnapshot) -> BTreeMap<String, HotWorktree> {
    let window = SignedDuration::try_from(crate::sidebar::timing::GIT_ACTIVITY_WINDOW)
        .unwrap_or(SignedDuration::MAX);
    let mut paths: BTreeMap<String, HotWorktree> = BTreeMap::new();
    for group in snapshot.worktree_groups.iter() {
        let mut agents = group.rows.iter().filter(|row| row.is_agent());
        let Some(latest) = agents.clone().map(|row| row.last_activity).max() else {
            continue;
        };
        let any_hot = agents.clone().any(|row| {
            row.status() == Some(AgentStatus::Running)
                || snapshot.now.duration_since(row.last_activity) <= window
        });
        if !any_hot {
            continue;
        }
        let Some(path) = git_backed_worktree_path(group) else {
            continue;
        };
        let tool_hooked = agents.all(|row| {
            crate::agents::spec_by_kind(&row.name)
                .is_some_and(|spec| spec.capabilities.native_signals.tool_used)
        });
        let activity = paths.entry(path).or_insert(HotWorktree {
            latest_activity_ms: 0,
            tool_hooked: true,
        });
        activity.latest_activity_ms = activity
            .latest_activity_ms
            .max(u64::try_from(latest.as_millisecond()).unwrap_or(0));
        activity.tool_hooked &= tool_hooked;
    }
    paths
}

/// The worktree paths whose edit-sensitive git facts refresh on the focused
/// tier.
pub(super) fn focused_worktree_paths(snapshot: &SidebarSnapshot) -> BTreeSet<String> {
    let viewed: HashSet<&PaneId> = snapshot.viewed_panes.iter().collect();
    let mut focused = BTreeSet::new();
    for group in snapshot.worktree_groups.iter() {
        if group.rows.iter().any(|row| {
            row.pane
                .as_ref()
                .is_some_and(|pane| viewed.contains(&pane.pane_id))
        }) && let Some(path) = git_backed_worktree_path(group)
        {
            focused.insert(path);
        }
    }
    focused
}

/// Refresh the diff stats for `needed` worktree paths and return the cache map
/// to project. Single-flighted across the fleet, mirroring the snapshot cache:
/// the common case — every needed entry already fresh — touches no lock and
/// forks no git. Otherwise one elected producer forks git for the stale entries
/// ([`select_for_pass`]: on a [`RefreshPass::Host`] pass only a capped share) and
/// writes the shared cache on change or bounded stamp flush; the rest read its
/// write back once their own selection is fresh, or refresh that selection
/// locally after a bounded wait without writing — never overwriting the elected
/// producer's map.
#[allow(
    clippy::too_many_arguments,
    reason = "the refresh boundary carries its selected roots, cadence tiers, and process-local memo"
)]
fn refresh_diff_stats(
    cache_path: &Path,
    runtime: &crate::RuntimePaths,
    needed: &[String],
    focused: &BTreeSet<String>,
    hot: &BTreeMap<String, HotWorktree>,
    hibernated: &BTreeSet<String>,
    now_ms: u64,
    pass: RefreshPass,
    prior_spawns: u64,
    state: &mut GitRefreshState,
) -> Arc<DiffStatsCache> {
    state.retain_needed(needed, now_ms);
    let cache = read_diff_stats_cache(cache_path);
    let thawed: BTreeMap<_, _> = state
        .hibernated
        .difference(hibernated)
        .filter(|path| needed.contains(path))
        .map(|path| {
            let baseline = cache.entries.get(path).map_or((0, 0), |entry| {
                let stamps = effective_stamps(entry, &state.stamps, path);
                (stamps.local, stamps.commit.unwrap_or(0))
            });
            (path.clone(), baseline)
        })
        .collect();
    state.hibernated = hibernated.clone();
    // One function carries the focus/activity/hold tiering, and every freshness
    // verdict — the no-lock fast path, the single-flight loser's probe, and both
    // produce arms — goes through it, so the tiers cannot disagree and a loser
    // never spin-produces what the winner correctly skipped.
    let stale = |cache: &DiffStatsCache, stamps: &HashMap<String, RefreshStamps>| {
        stale_paths(
            cache, stamps, needed, focused, hot, hibernated, &thawed, now_ms,
        )
    };

    // Fast path: nothing stale — no lock, no git, as the all-fresh tick already
    // behaved before the single-flight.
    if stale(&cache, &state.stamps).is_empty() {
        return cache;
    }

    // The capped winner leaves some entries due on purpose, so the loser waits
    // for, and falls back to, only the selection it fixed from its first read.
    let spawn_budget = spawn_budget_for_pass(pass, prior_spawns);
    let select = |cache: &DiffStatsCache, stamps: &HashMap<String, RefreshStamps>| {
        select_for_pass(
            stale(cache, stamps),
            cache,
            stamps,
            focused,
            &thawed,
            entry_limit(pass),
            spawn_budget,
        )
    };
    let selection = select(&cache, &state.stamps);
    if selection.is_empty() {
        return cache;
    }
    let selected: HashSet<&str> = selection.iter().map(|(path, _)| path.as_str()).collect();
    let lock_path = runtime.lock_path("diff-stats.lock");
    let fresh = || {
        let cache = read_diff_stats_cache(cache_path);
        let selection_stale = stale(&cache, &state.stamps)
            .iter()
            .any(|(path, _)| selected.contains(path.as_str()));
        (!selection_stale).then_some(cache)
    };
    match single_flight::coalesce(
        &lock_path,
        DIFF_STATS_WAIT_STEP,
        DIFF_STATS_WAIT_STEPS,
        fresh,
    ) {
        // A peer already refreshed every entry we selected.
        Coalesced::Shared(cache) => cache,
        // We won: re-read (a peer may have written between our miss and the
        // lock), refresh this pass's selection of what is still stale — git forks
        // run in parallel across worktrees — and write on fact change, pruning, or
        // bounded stamp flush.
        Coalesced::Produce(_guard) => {
            let mut cache: DiffStatsCache = atomic::read_json_cache(cache_path);
            let produce_selection = select(&cache, &state.stamps);
            let refreshed = refresh_entries(&produce_selection, &cache, now_ms, pass, state);
            let pruned = prune_retired(&mut cache, needed, &state.stamps, now_ms);
            refreshed.memos.save_dirty();
            state.record_first_parents(refreshed.first_parents);
            let mut facts_changed = false;
            let mut candidate_stamps = HashMap::with_capacity(refreshed.entries.len());
            for item in &refreshed.entries {
                candidate_stamps.insert(item.path.clone(), RefreshStamps::from_entry(&item.entry));
                if cache
                    .entries
                    .get(&item.path)
                    .is_none_or(|prior| !prior.same_facts(&item.entry))
                {
                    facts_changed = true;
                }
            }
            let write_disk = facts_changed
                || pruned
                || stamp_flush_due(&cache, &state.stamps, &candidate_stamps);
            for item in refreshed.entries {
                cache.entries.insert(item.path.clone(), item.entry);
                if pass == RefreshPass::Host {
                    state
                        .index_refresh
                        .insert(item.path.clone(), item.index_refresh);
                }
                state.record_repo(item.path.clone(), item.common_dir);
                state.replace_if_successful(item.path, item.untracked_memo);
            }
            apply_memory_stamps(&mut cache, &state.stamps);
            let committed = if write_disk {
                match atomic::write_temp_then_rename_cache(cache_path, &cache) {
                    Ok(()) => true,
                    Err(err) => {
                        tracing::warn!(path = %cache_path.display(), error = %err, "sidebar diff-stats cache write failed");
                        false
                    }
                }
            } else {
                true
            };
            if committed {
                for (path, stamps) in candidate_stamps {
                    state.record_stamps(&path, stamps);
                }
                state
                    .stamps
                    .retain(|path, _| needed.contains(path) || cache.entries.contains_key(path));
            }
            Arc::new(cache)
        }
        // No peer publication read fresh in time: refresh locally for our own
        // frame, without overwriting the elected producer's map.
        Coalesced::ProduceLocal => {
            let mut cache = (*cache).clone();
            let refreshed = refresh_entries(&selection, &cache, now_ms, pass, state);
            state.record_first_parents(refreshed.first_parents);
            for item in refreshed.entries {
                cache.entries.insert(item.path.clone(), item.entry);
                if pass == RefreshPass::Host {
                    state
                        .index_refresh
                        .insert(item.path.clone(), item.index_refresh);
                }
                state.record_repo(item.path.clone(), item.common_dir);
                state.replace_if_successful(item.path, item.untracked_memo);
            }
            Arc::new(cache)
        }
    }
}

fn stamp_flush_due(
    disk_cache: &DiffStatsCache,
    stamps: &HashMap<String, RefreshStamps>,
    candidate: &HashMap<String, RefreshStamps>,
) -> bool {
    let bound_ms = DIFF_STATS_STAMP_FLUSH_TTL.as_millis() as u64;
    disk_cache.entries.iter().any(|(path, entry)| {
        let disk = RefreshStamps::from_entry(entry);
        let effective = effective_stamps(entry, stamps, path);
        let effective = candidate
            .get(path)
            .copied()
            .map_or(effective, |next| effective.merge(next));
        effective.leads_by_more_than(disk, bound_ms)
    })
}

fn apply_memory_stamps(cache: &mut DiffStatsCache, stamps: &HashMap<String, RefreshStamps>) {
    for (path, entry) in cache.entries.iter_mut() {
        let merged = effective_stamps(entry, stamps, path);
        entry.refreshed_at_ms = merged.local;
        entry.commit_refreshed_at_ms = merged.commit;
    }
}

/// Drop the entries no path in `needed` keeps whose newer stamp is older than
/// [`DIFF_STATS_RETIRED_TTL`], and report whether any went. Saturating, so a
/// clock that ran backwards keeps the entry.
fn prune_retired(
    cache: &mut DiffStatsCache,
    needed: &[String],
    stamps: &HashMap<String, RefreshStamps>,
    now_ms: u64,
) -> bool {
    let before = cache.entries.len();
    cache.entries.retain(|path, entry| {
        let stamp = effective_stamps(entry, stamps, path).newest();
        needed.contains(path)
            || now_ms.saturating_sub(stamp) <= DIFF_STATS_RETIRED_TTL.as_millis() as u64
    });
    cache.entries.len() != before
}

/// The `needed` paths whose cached entry is due under their tier, with which
/// fact groups are due, in `needed` order.
#[allow(
    clippy::too_many_arguments,
    reason = "freshness verdicts combine disk entries, memory stamps, tiers, and thaw baselines"
)]
fn stale_paths(
    cache: &DiffStatsCache,
    stamps: &HashMap<String, RefreshStamps>,
    needed: &[String],
    focused: &BTreeSet<String>,
    hot: &BTreeMap<String, HotWorktree>,
    hibernated: &BTreeSet<String>,
    thawed: &BTreeMap<String, (u64, u64)>,
    now_ms: u64,
) -> Vec<(String, DueFacts)> {
    needed
        .iter()
        .filter_map(|path| {
            let entry = cache.entries.get(path.as_str());
            let Some(entry) = entry else {
                return Some((path.clone(), DueFacts::all()));
            };
            let effective = effective_stamps(entry, stamps, path);
            // A peer must advance both stamps beyond our first read. Equal
            // millisecond stamps do not prove that it observed the thaw.
            if thawed.get(path).is_some_and(|(local, commit)| {
                effective.local <= *local || effective.commit.unwrap_or(0) <= *commit
            }) {
                return Some((path.clone(), DueFacts::all()));
            }
            let (local_ttl, commit_ttl) = diff_stats_tier(path, focused, hot, hibernated);
            let mut due = DueFacts {
                local: !effective.local_fresh_for(now_ms, local_ttl),
                commit: !effective.commit_fresh_for(now_ms, commit_ttl),
            };
            if !focused.contains(path)
                && let Some(activity) = hot.get(path).filter(|activity| activity.tool_hooked)
            {
                due.local &= activity.latest_activity_ms >= effective.local
                    || !effective.local_fresh_for(now_ms, DIFF_STATS_QUIET_TTL);
                due.commit &= effective
                    .commit
                    .is_none_or(|stamp| activity.latest_activity_ms >= stamp)
                    || !effective.commit_fresh_for(now_ms, DIFF_STATS_QUIET_TTL);
            }
            if local_ttl == commit_ttl {
                due = DueFacts::same(due.local || due.commit);
            }
            due.any().then(|| (path.clone(), due))
        })
        .collect()
}

/// The due entries this pass refreshes, in refresh order: focused paths, then
/// thawed ones (each in `needed` order), then oldest due first (a missing entry
/// or stamp reads 0), ties in `needed` order. Entry and spawn-estimate limits
/// keep every priority entry and fill from the rest while both fit.
fn select_for_pass(
    due: Vec<(String, DueFacts)>,
    cache: &DiffStatsCache,
    stamps: &HashMap<String, RefreshStamps>,
    focused: &BTreeSet<String>,
    thawed: &BTreeMap<String, (u64, u64)>,
    limit: Option<usize>,
    spawn_budget: Option<u64>,
) -> Vec<(String, DueFacts)> {
    let (mut priority, mut rest): (Vec<_>, Vec<_>) = due
        .into_iter()
        .partition(|(path, _)| focused.contains(path) || thawed.contains_key(path));
    // Stable sorting keeps `needed` order within focused and thawed tiers.
    priority.sort_by_key(|(path, _)| !focused.contains(path));
    rest.sort_by_key(|(path, _)| oldest_due_stamp(cache.entries.get(path.as_str()), stamps, path));
    let mut spent: u64 = priority
        .iter()
        .map(|(_, due)| due_spawn_estimate(*due))
        .sum();
    for (path, due) in rest {
        if limit.is_some_and(|limit| priority.len() >= limit) {
            break;
        }
        let cost = due_spawn_estimate(due);
        if spawn_budget.is_some_and(|budget| spent.saturating_add(cost) > budget) {
            break;
        }
        spent = spent.saturating_add(cost);
        priority.push((path, due));
    }
    priority
}

fn oldest_due_stamp(
    entry: Option<&DiffStatsCacheEntry>,
    stamps: &HashMap<String, RefreshStamps>,
    path: &str,
) -> u64 {
    entry.map_or(0, |entry| effective_stamps(entry, stamps, path).oldest())
}

/// `(local, commit)` TTLs: focused, hot, hibernated, else idle.
fn diff_stats_tier(
    path: &str,
    focused: &BTreeSet<String>,
    hot: &BTreeMap<String, HotWorktree>,
    hibernated: &BTreeSet<String>,
) -> (Duration, Duration) {
    if focused.contains(path) {
        (DIFF_STATS_FOCUSED_LOCAL_TTL, DIFF_STATS_FOCUSED_COMMIT_TTL)
    } else if hot.contains_key(path) {
        (DIFF_STATS_TTL, DIFF_STATS_TTL)
    } else if hibernated.contains(path) {
        (DIFF_STATS_HIBERNATED_TTL, DIFF_STATS_HIBERNATED_TTL)
    } else {
        (DIFF_STATS_IDLE_TTL, DIFF_STATS_IDLE_TTL)
    }
}

fn hibernated_worktree_paths(
    snapshot: &SidebarSnapshot,
    condition_scopes: &BTreeSet<String>,
) -> BTreeSet<String> {
    let agents: HashMap<_, _> = snapshot
        .agents
        .iter()
        .map(|agent| ((agent.kind.as_str(), agent.agent_id.as_str()), agent))
        .collect();
    let mut hibernated = BTreeSet::new();
    let mut disqualified = BTreeSet::new();
    for group in snapshot.worktree_groups.iter() {
        let Some(path) = git_backed_worktree_path(group) else {
            continue;
        };
        for row in group.rows.iter() {
            if !row.is_agent() {
                disqualified.insert(path.clone());
                continue;
            }
            match agents.get(&(row.name.as_str(), row.id.as_str())) {
                Some(agent) if agent.ended_at.is_some() => {}
                Some(agent) if agent.hibernation.is_some() => {
                    hibernated.insert(path.clone());
                }
                _ => {
                    disqualified.insert(path.clone());
                }
            }
        }
    }
    hibernated.retain(|path| !disqualified.contains(path) && !condition_scopes.contains(path));
    hibernated
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DueFacts {
    local: bool,
    commit: bool,
}

impl DueFacts {
    fn all() -> Self {
        Self::same(true)
    }

    fn same(due: bool) -> Self {
        Self {
            local: due,
            commit: due,
        }
    }

    fn any(self) -> bool {
        self.local || self.commit
    }
}

struct LocalFacts {
    stats: Option<DiffStats>,
    /// The `(head, merge-base)` pair `stats` was measured or reused at.
    stats_at: Option<(String, String)>,
    branch: Option<String>,
    status: Option<WorktreeStatus>,
    merge_in_progress: Option<bool>,
    untracked_memo: Option<UntrackedLineMemo>,
}

struct CommitFacts {
    commits: Option<u32>,
    behind: Option<u32>,
    trunk: Option<String>,
    landed: Option<bool>,
    did_work: Option<bool>,
    from_pr: Option<u64>,
    complete: bool,
}

struct CommitInputs<'a> {
    worktree: &'a Path,
    base: Option<&'a str>,
    refs: Option<&'a super::git_refs::GitRefs>,
    trunk_name: Option<&'a str>,
    trunk_rev: Option<&'a str>,
    clean: Option<bool>,
    head_sha: Option<&'a str>,
    marker: Option<&'a worktree::WorktreeMarker>,
    marker_ok: bool,
}

#[derive(Default)]
struct HeadFacts {
    head_sha: Option<String>,
    branch: Option<String>,
    merge_in_progress: Option<bool>,
}

/// Most worktrees probed concurrently. A bounded worker pool keeps independent
/// worktrees saturated while each worktree's own chain stays sequential; the cap
/// keeps a many-worktree fleet from bursting a fork storm.
const MAX_PARALLEL_GIT: usize = 8;

/// Most due worktrees one host pass refreshes, one wave of the worker pool;
/// `select_for_pass` also caps non-priority picks by estimated spawns against
/// `TICK_SPAWN_BUDGET`. Viewed and just-thawed worktrees count against both
/// limits but are always selected, first.
const MAX_HOST_PASS_ENTRIES: usize = 8;

const HOST_COMMIT_DUE_SPAWN_ESTIMATE: u64 = 10;
const HOST_LOCAL_ONLY_SPAWN_ESTIMATE: u64 = 3;

fn due_spawn_estimate(due: DueFacts) -> u64 {
    if due.commit {
        HOST_COMMIT_DUE_SPAWN_ESTIMATE
    } else {
        HOST_LOCAL_ONLY_SPAWN_ESTIMATE
    }
}

struct RefreshedEntry {
    path: String,
    entry: DiffStatsCacheEntry,
    untracked_memo: Option<UntrackedLineMemo>,
    index_refresh: IndexRefreshState,
    common_dir: Option<PathBuf>,
}

struct RefreshedEntries {
    entries: Vec<RefreshedEntry>,
    memos: PassLandedMemos,
    first_parents: Vec<(PathBuf, String, FirstParentSet)>,
}

/// Refresh several worktrees' due diff-stats facts concurrently, returning each
/// path's merged entry. Independent worktrees run in parallel — bounded to
/// [`MAX_PARALLEL_GIT`] live `git` chains at a time — while each path's own
/// `trunk ref → merge-base → selected facts` chain stays sequential. Runs on
/// the diff-stats producer (the fetch worker), never the render thread.
fn refresh_entries(
    paths: &[(String, DueFacts)],
    cache: &DiffStatsCache,
    now_ms: u64,
    pass: RefreshPass,
    state: &GitRefreshState,
) -> RefreshedEntries {
    let memos = PassLandedMemos::default();
    let first_parents = PassFirstParents::new(&state.first_parents);
    let commit_pass = CommitRefreshPass {
        memos: &memos,
        first_parents: &first_parents,
    };
    let entries = crate::utils::parallel::bounded_map(
        crate::lane::current(),
        MAX_PARALLEL_GIT,
        paths,
        |(path, due)| {
            let prior = cache.entries.get(path.as_str()).cloned();
            let prior_memo = state
                .untracked
                .get(path.as_str())
                .cloned()
                .unwrap_or_default();
            let mut index_refresh = state
                .index_refresh
                .get(path.as_str())
                .copied()
                .unwrap_or_default();
            let (entry, untracked_memo, common_dir) = refresh_entry_with_memo(
                path,
                prior.as_ref(),
                *due,
                now_ms,
                &prior_memo,
                (pass == RefreshPass::Host).then_some(&mut index_refresh),
                &commit_pass,
            );
            RefreshedEntry {
                path: path.clone(),
                entry,
                untracked_memo,
                index_refresh,
                common_dir,
            }
        },
    );
    RefreshedEntries {
        entries,
        memos,
        first_parents: first_parents.into_succeeded(),
    }
}

/// Produce a merged diff-stats entry for one worktree path. The trunk and
/// merge-base are resolved once when either half is due; local and commit facts
/// update only their own fields and pass-start stamps, so a focused worktree's
/// edit tick does not pay for commit/landed facts.
#[cfg(test)]
fn refresh_entry(
    path: &str,
    prior: Option<&DiffStatsCacheEntry>,
    due: DueFacts,
) -> DiffStatsCacheEntry {
    let memos = PassLandedMemos::default();
    let empty_first_parents = HashMap::new();
    let first_parents = PassFirstParents::new(&empty_first_parents);
    let commit_pass = CommitRefreshPass {
        memos: &memos,
        first_parents: &first_parents,
    };
    refresh_entry_with_memo(
        path,
        prior,
        due,
        unix_now_ms(),
        &Default::default(),
        None,
        &commit_pass,
    )
    .0
}

fn refresh_entry_with_memo(
    path: &str,
    prior: Option<&DiffStatsCacheEntry>,
    due: DueFacts,
    now_ms: u64,
    prior_memo: &UntrackedLineMemo,
    index_refresh: Option<&mut IndexRefreshState>,
    commit_pass: &CommitRefreshPass<'_>,
) -> (
    DiffStatsCacheEntry,
    Option<UntrackedLineMemo>,
    Option<PathBuf>,
) {
    let mut entry = prior.cloned().unwrap_or_default();
    let worktree = Path::new(path);
    let refs = super::git_refs::resolve(worktree);
    let common_dir = refs.as_ref().map(|refs| refs.common_dir.clone());
    let (trunk_name, trunk_rev) = match refs.as_ref() {
        Some(refs) => (Some(refs.trunk_name.clone()), Some(refs.trunk_sha.clone())),
        None => {
            let Ok(trunk) = worktree::resolve_trunk_bounded(worktree, super::GIT_COMMAND_TIMEOUT)
            else {
                if due.local {
                    entry.refreshed_at_ms = now_ms;
                }
                if due.commit {
                    entry.commit_refreshed_at_ms = Some(now_ms);
                }
                return (entry, None, None);
            };
            trunk
                .map(|trunk| (trunk.short_ref().to_owned(), trunk.full_ref))
                .unzip()
        }
    };
    let trunk_changed = prior.is_some_and(|prior| prior.trunk != trunk_name);
    let commit_due = due.commit || trunk_changed;
    let base = match (refs.as_ref(), prior) {
        (Some(refs), Some(prior)) if cached_refs_match(prior, refs) => prior.merge_base.clone(),
        _ => trunk_rev
            .as_deref()
            .and_then(|trunk| diff_base(worktree, trunk)),
    };
    let head = refs
        .as_ref()
        .map(|refs| HeadFacts {
            head_sha: Some(refs.head_sha.clone()),
            branch: refs.head_branch.clone(),
            merge_in_progress: Some(refs.merge_in_progress),
        })
        .unwrap_or_else(|| head_facts(worktree));

    let mut replacement_memo = None;
    if due.local {
        let measured_at = refs
            .as_ref()
            .zip(base.as_deref())
            .map(|(refs, base)| (refs.head_sha.as_str(), base));
        let local = refresh_local_facts(
            worktree,
            base.as_deref(),
            measured_at,
            prior,
            &head,
            prior_memo,
            index_refresh,
        );
        entry.added = local.stats.map(|stats| stats.added);
        entry.removed = local.stats.map(|stats| stats.removed);
        let (stats_head_sha, stats_merge_base) = local.stats_at.unzip();
        entry.stats_head_sha = stats_head_sha;
        entry.stats_merge_base = stats_merge_base;
        entry.branch = local.branch;
        entry.clean = local.status.as_ref().map(|status| status.clean);
        let (stats_dirty_key, untracked_added) = local
            .stats
            .and(local.status)
            .map(|status| (status.dirty_key, status.untracked_added))
            .unzip();
        entry.stats_dirty_key = stats_dirty_key.flatten();
        entry.untracked_added = untracked_added;
        entry.merge_in_progress = local.merge_in_progress;
        replacement_memo = local.untracked_memo;
    }
    if commit_due {
        // Read marker provenance even when git ancestry facts are reusable so
        // entries written before `from_pr` existed upgrade on their next tick.
        let marker_read = worktree::read_marker_from_checkout_metadata(worktree);
        let marker_ok = marker_read.is_ok();
        let marker = marker_read.ok().flatten();
        entry.from_pr = marker.as_ref().and_then(|marker| marker.from_pr);
        let expected_commit_key =
            marker_ok
                .then_some(refs.as_ref())
                .flatten()
                .map(|refs| CommitFactsKey {
                    head_sha: refs.head_sha.clone(),
                    trunk_sha: refs.trunk_sha.clone(),
                    trunk: refs.trunk_name.clone(),
                    clean: entry.clean,
                    marker_base_ref: marker.as_ref().map(|marker| marker.base_ref.clone()),
                });
        let reuse = expected_commit_key
            .as_ref()
            .zip(prior)
            .is_some_and(|(expected, prior)| prior.commit_key.as_ref() == Some(expected));
        if !reuse {
            let commit = refresh_commit_facts(
                &CommitInputs {
                    worktree,
                    base: base.as_deref(),
                    refs: refs.as_ref(),
                    trunk_name: trunk_name.as_deref(),
                    trunk_rev: trunk_rev.as_deref(),
                    clean: entry.clean,
                    head_sha: head.head_sha.as_deref(),
                    marker: marker.as_ref(),
                    marker_ok,
                },
                commit_pass,
            );
            entry.commits = commit.commits;
            entry.behind = commit.behind;
            entry.trunk = commit.trunk;
            entry.landed = commit.landed;
            entry.did_work = commit.did_work;
            entry.from_pr = commit.from_pr;
            entry.commit_key = commit.complete.then_some(expected_commit_key).flatten();
        }
    }
    if let Some(refs) = refs {
        entry.head_sha = Some(refs.head_sha);
        entry.trunk_sha = Some(refs.trunk_sha);
        entry.merge_base = base;
    } else {
        entry.head_sha = head.head_sha.clone();
        entry.trunk_sha = None;
        entry.merge_base = base;
    }

    if due.local {
        entry.refreshed_at_ms = now_ms;
    }
    if commit_due {
        entry.commit_refreshed_at_ms = Some(now_ms);
    }
    (entry, replacement_memo, common_dir)
}

fn cached_refs_match(prior: &DiffStatsCacheEntry, refs: &super::git_refs::GitRefs) -> bool {
    prior.head_sha.as_deref() == Some(refs.head_sha.as_str())
        && prior.trunk_sha.as_deref() == Some(refs.trunk_sha.as_str())
        && prior.trunk.as_deref() == Some(refs.trunk_name.as_str())
        && prior.merge_base.is_some()
}

/// The prior tracked counts, when HEAD, base and the status's dirty-record key
/// match their measurement. Failed status or missing provenance always diffs.
fn reusable_diff_stats(
    prior: Option<&DiffStatsCacheEntry>,
    measured_at: Option<(&str, &str)>,
    status: Option<&WorktreeStatus>,
) -> Option<DiffStats> {
    let status = status?;
    let dirty_key = status.dirty_key.as_deref()?;
    let (head_sha, merge_base) = measured_at?;
    let prior = prior?;
    if prior.stats_head_sha.as_deref() != Some(head_sha)
        || prior.stats_merge_base.as_deref() != Some(merge_base)
        || prior.stats_dirty_key.as_deref() != Some(dirty_key)
    {
        return None;
    }
    let untracked_added = prior.untracked_added?;
    let stats = prior.stats()?;
    Some(DiffStats {
        added: stats.added.saturating_sub(untracked_added),
        removed: stats.removed,
    })
}

/// Status and dirty-path metadata run before numstat. Matching inputs reuse
/// tracked counts; every successful status supplies the current untracked share.
fn refresh_local_facts(
    worktree: &Path,
    base: Option<&str>,
    measured_at: Option<(&str, &str)>,
    prior: Option<&DiffStatsCacheEntry>,
    head: &HeadFacts,
    prior_memo: &UntrackedLineMemo,
    index_refresh: Option<&mut IndexRefreshState>,
) -> LocalFacts {
    let (status, untracked_memo) = worktree_status(worktree, prior_memo, index_refresh);
    let stats = reusable_diff_stats(prior, measured_at, status.as_ref())
        .or_else(|| base.and_then(|base| worktree_diff_stats(worktree, base)));
    let stats_at = stats
        .and(measured_at)
        .map(|(head_sha, merge_base)| (head_sha.to_owned(), merge_base.to_owned()));
    // Untracked content is change the diff is blind to: fold its line count
    // into the `+` churn so an untracked-only worktree reads as carrying work,
    // never as landed.
    let stats = match (stats, &status) {
        (Some(stats), Some(status)) => Some(DiffStats {
            added: stats.added.saturating_add(status.untracked_added),
            removed: stats.removed,
        }),
        (stats, _) => stats,
    };
    LocalFacts {
        stats,
        stats_at,
        branch: head.branch.clone(),
        status,
        merge_in_progress: head.merge_in_progress,
        untracked_memo,
    }
}

fn refresh_commit_facts(inputs: &CommitInputs<'_>, pass: &CommitRefreshPass<'_>) -> CommitFacts {
    let head_rev = inputs.head_sha.unwrap_or("HEAD");
    let (commits, behind) = inputs
        .base
        .zip(inputs.trunk_rev)
        .and_then(|(_, trunk)| commits_ahead_behind(inputs.worktree, head_rev, trunk))
        .map(|(commits, behind)| (Some(commits), Some(behind)))
        .unwrap_or((None, None));
    let (landed, landed_ok) = match (commits, inputs.clean, inputs.trunk_rev) {
        (Some(0), _, _) => (Some(true), true),
        (Some(ahead), Some(true), Some(trunk)) => {
            let verdict = match inputs.refs {
                Some(refs) => pass.memos.proof_oids(
                    &refs.common_dir,
                    inputs.worktree,
                    &refs.trunk_sha,
                    &refs.head_sha,
                    ahead,
                ),
                None => worktree::content_landed(
                    inputs.worktree,
                    trunk,
                    head_rev,
                    Some(ahead),
                    Some(super::GIT_COMMAND_TIMEOUT),
                ),
            };
            match verdict {
                LandedVerdict::Landed => (Some(true), true),
                LandedVerdict::Unlanded => (Some(false), true),
                LandedVerdict::Unknown => (None, false),
            }
        }
        (Some(_), _, _) => (None, true),
        (None, _, _) => (None, false),
    };
    let (did_work, did_work_ok) = match inputs.marker {
        None => (None, inputs.marker_ok),
        Some(marker) => match inputs.head_sha {
            None => (None, false),
            Some(head) if head == marker.base_ref.as_str() => (Some(false), true),
            Some(head) => match (inputs.refs, inputs.trunk_rev) {
                (Some(refs), _) => match pass.first_parents.contains(
                    &refs.common_dir,
                    &refs.trunk_sha,
                    inputs.worktree,
                    head,
                ) {
                    Some(on_first_parent) => (Some(!on_first_parent), true),
                    None => (None, false),
                },
                (None, Some(trunk)) => match worktree::trunk_first_parent_commits(
                    inputs.worktree,
                    trunk,
                    Some(super::GIT_COMMAND_TIMEOUT),
                ) {
                    Some(commits) => (Some(!commits.contains(head)), true),
                    None => (None, false),
                },
                (None, None) => (Some(true), true),
            },
        },
    };
    let complete =
        inputs.marker_ok && commits.is_some() && behind.is_some() && landed_ok && did_work_ok;
    CommitFacts {
        commits,
        behind,
        trunk: inputs.trunk_name.map(ToOwned::to_owned),
        landed,
        did_work,
        from_pr: inputs.marker.and_then(|marker| marker.from_pr),
        complete,
    }
}

fn head_facts(worktree: &Path) -> HeadFacts {
    let output = git_output(
        worktree,
        &[
            "rev-parse",
            "HEAD",
            "--abbrev-ref",
            "HEAD",
            "--git-path",
            "MERGE_HEAD",
            "--git-path",
            "CHERRY_PICK_HEAD",
            "--git-path",
            "rebase-merge",
            "--git-path",
            "rebase-apply",
        ],
    );
    let Some(output) = output else {
        return HeadFacts::default();
    };
    if !output.status.success() {
        return HeadFacts::default();
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines = stdout.lines().map(str::trim);
    let head_sha = lines
        .next()
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned);
    let branch = lines
        .next()
        .filter(|line| !line.is_empty() && *line != "HEAD")
        .map(ToOwned::to_owned);
    let mut next_path = || {
        lines
            .next()
            .filter(|line| !line.is_empty())
            .map(|raw| git_path_from_rev_parse(worktree, raw))
    };
    let merge_head = next_path();
    let cherry_pick_head = next_path();
    let rebase_merge = next_path();
    let rebase_apply = next_path();
    let merge_in_progress = [&merge_head, &cherry_pick_head, &rebase_merge, &rebase_apply]
        .into_iter()
        .flatten()
        .any(|path| path.exists());
    let branch = branch.or_else(|| {
        let dirs: Vec<&Path> = [&rebase_merge, &rebase_apply]
            .into_iter()
            .flatten()
            .map(PathBuf::as_path)
            .collect();
        crate::worktree::rebase_branch_from_dirs(&dirs)
            .ok()
            .flatten()
    });

    HeadFacts {
        head_sha,
        branch,
        merge_in_progress: Some(merge_in_progress),
    }
}

fn git_path_from_rev_parse(worktree: &Path, raw: &str) -> std::path::PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        worktree.join(path)
    }
}

/// The total diff the worktree carries relative to `main`: committed, staged,
/// and unstaged changes folded into one `+/-`. We diff the *working tree*
/// against the `base` merge-base with the trunk, so it counts what this branch
/// added on top of where it forked — never the trunk's own progress since the
/// fork — and `git diff <commit>` reads the tree on disk, so staged and unstaged
/// work land in the same number as committed work. Untracked files are
/// invisible to `git diff`; [`refresh_local_facts`] folds their line count in
/// from the status probe.
fn worktree_diff_stats(worktree: &Path, base: &str) -> Option<DiffStats> {
    let output = git_output(
        worktree,
        &[
            "--no-optional-locks",
            "-c",
            "diff.autoRefreshIndex=false",
            "diff",
            "--no-ext-diff",
            "--numstat",
            base,
            "--",
        ],
    )?;
    if !output.status.success() {
        return None;
    }
    Some(parse_numstat(&String::from_utf8_lossy(&output.stdout)))
}

/// The commits the worktree carries ahead of trunk, and the commits trunk has
/// advanced past the worktree. The symmetric-difference form gives left
/// (HEAD-only) and right (trunk-only) counts in one fork; callers gate it on a
/// resolved merge-base so unrelated histories keep publishing no counts.
fn commits_ahead_behind(worktree: &Path, head: &str, trunk: &str) -> Option<(u32, u32)> {
    let range = format!("{head}...{trunk}");
    let line = git_line(
        worktree,
        &["rev-list", "--count", "--left-right", range.as_str()],
    )?;
    let mut counts = line.split_whitespace();
    let ahead = parse_commit_count(counts.next()?)?;
    let behind = parse_commit_count(counts.next()?)?;
    if counts.next().is_some() {
        return None;
    }
    Some((ahead, behind))
}

/// One worktree's `git status` verdict: whether the working tree is clean — no
/// staged, unstaged, or untracked change, which the header's content-landed
/// `≡`/`✓` markers require — plus the added lines its untracked files carry,
/// folded into the header's `+` churn.
struct WorktreeStatus {
    clean: bool,
    untracked_added: u32,
    dirty_key: Option<String>,
    /// Entries a refresh cannot bring up to date: worktree modifications, type
    /// changes, intent-to-add paths, and worktree renames or copies. Deletions
    /// fail `lstat` first, and refresh skips unmerged entries (an unmerged `AA`
    /// or `UA` still counts, erring toward no lock).
    scanned_changes: u64,
    /// Deletions, including worktree rename sources, reach `sum_lstat` but not
    /// `sum_scan`.
    deleted_paths: u64,
}

/// Preload leaves only racy or stale entries for refresh to stat. Without it,
/// lstat counts the whole index, so only rehashed entries prove staleness.
fn index_stale_count(stderr: &[u8], status: &WorktreeStatus) -> u64 {
    #[derive(Deserialize)]
    struct TraceData<'a> {
        event: &'a str,
        #[serde(default)]
        sid: &'a str,
        #[serde(default)]
        category: &'a str,
        #[serde(default)]
        key: &'a str,
        #[serde(default)]
        value: &'a str,
    }

    let mut preloaded = false;
    let mut lstatted: u64 = 0;
    let mut scanned: u64 = 0;
    let mut session = None;
    for data in stderr
        .split(|&byte| byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<TraceData<'_>>(line).ok())
    {
        if data.sid != *session.get_or_insert(data.sid)
            || data.event != "data"
            || data.category != "index"
        {
            continue;
        }
        match data.key {
            "preload/sum_lstat" => preloaded = true,
            "refresh/sum_lstat" => lstatted = data.value.parse().unwrap_or(0),
            "refresh/sum_scan" => scanned = data.value.parse().unwrap_or(0),
            _ => {}
        }
    }
    if preloaded {
        lstatted
            .saturating_sub(status.scanned_changes)
            .saturating_sub(status.deleted_paths)
    } else {
        scanned.saturating_sub(status.scanned_changes)
    }
}

/// `git status --porcelain=v1 -z --untracked-files=all`: emptiness → clean, and
/// each `??` entry's file line-counts into the untracked churn.
/// `--untracked-files=all` lists files inside untracked directories
/// individually so the count sees them; `-z` keeps newline-bearing filenames
/// parseable. Untracked paths decode lossily, so a non-UTF-8 path still dirties
/// the tree but counts no lines; tracked paths stay byte-exact for the dirty key.
/// Only host status enables trace2. Optional index locks stay disabled unless
/// the prior status found at least 128 stale entries through
/// [`index_stale_count`], and no locked status started within 60 seconds. A
/// contended attempt consumes that window too; one-shot callers never lock.
fn worktree_status(
    worktree: &Path,
    prior: &UntrackedLineMemo,
    mut index_refresh: Option<&mut IndexRefreshState>,
) -> (Option<WorktreeStatus>, Option<UntrackedLineMemo>) {
    let mut command = crate::proc::git_command_uncounted(worktree);
    let locked = if let Some(state) = index_refresh.as_deref_mut() {
        command.env("GIT_TRACE2_EVENT", "1");
        let started = Instant::now();
        let locked = state.may_lock(started);
        state.stale_entries = 0;
        if locked {
            state.last_locked_at = Some(started);
        }
        locked
    } else {
        false
    };
    if !locked {
        command.arg("--no-optional-locks");
    }
    command.args(["status", "--porcelain=v1", "-z", "--untracked-files=all"]);
    let Ok(output) = crate::proc::run_bounded_output(&mut command, super::GIT_COMMAND_TIMEOUT)
    else {
        return (None, None);
    };
    if output.timed_out || !output.status.success() {
        return (None, None);
    }
    let mut budget = UNTRACKED_READ_BUDGET;
    let mut next = UntrackedLineMemo::new();
    let mut metadata_complete = true;
    let mut status = parse_status_entries(
        &output.stdout,
        |path| memoized_untracked_added_lines(worktree, path, prior, &mut next, &mut budget),
        |path, digest| {
            metadata_complete &= hash_dirty_metadata(worktree, path, digest).is_some();
        },
    );
    if !metadata_complete {
        status.dirty_key = None;
    }
    if let Some(state) = index_refresh {
        state.stale_entries = index_stale_count(&output.stderr, &status);
    }
    (Some(status), Some(next))
}

fn memoized_untracked_added_lines(
    worktree: &Path,
    relative: &str,
    prior: &UntrackedLineMemo,
    next: &mut UntrackedLineMemo,
    budget: &mut u64,
) -> u32 {
    memoized_untracked_added_lines_with(worktree, relative, prior, next, budget, &mut |path| {
        std::fs::read(path)
    })
}

fn memoized_untracked_added_lines_with(
    worktree: &Path,
    relative: &str,
    prior: &UntrackedLineMemo,
    next: &mut UntrackedLineMemo,
    budget: &mut u64,
    read: &mut impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
) -> u32 {
    let path = worktree.join(relative);
    let Ok(meta) = std::fs::metadata(&path) else {
        return 0;
    };
    if !meta.is_file() || meta.len() > *budget {
        return 0;
    }
    let Ok(modified) = meta.modified() else {
        return 0;
    };
    if let Some(hit) = prior
        .get(relative)
        .filter(|hit| hit.modified == modified && hit.len == meta.len())
        .copied()
    {
        *budget = budget.saturating_sub(hit.len);
        next.insert(relative.to_owned(), hit);
        return hit.added;
    }
    let Ok(bytes) = read(&path) else {
        return 0;
    };
    *budget = budget.saturating_sub(meta.len());
    let added = count_added_lines(&bytes);
    next.insert(
        relative.to_owned(),
        UntrackedLineMemoEntry {
            modified,
            len: meta.len(),
            added,
        },
    );
    added
}

/// Fold a porcelain v1 `-z` status stream: any entry means a dirty tree, and
/// each untracked (`??`) path feeds the line counter. Other records feed the
/// dirty key in output order: code, raw paths and caller-supplied metadata.
/// A rename/copy in either column carries its source as a second NUL token;
/// hash that path too, without treating it as another status entry.
fn parse_status_entries(
    output: impl AsRef<[u8]>,
    mut untracked_lines: impl FnMut(&str) -> u32,
    mut tracked_metadata: impl FnMut(&[u8], &mut Sha256),
) -> WorktreeStatus {
    let mut clean = true;
    let mut untracked_added: u32 = 0;
    let mut scanned_changes = 0;
    let mut deleted_paths = 0;
    let mut digest = Sha256::new();
    let mut tokens = output
        .as_ref()
        .split(|&byte| byte == 0)
        .filter(|token| !token.is_empty());
    while let Some(entry) = tokens.next() {
        clean = false;
        let Some((code, path)) = entry.split_at_checked(3) else {
            continue;
        };
        let source = if code[..2].contains(&b'R') || code[..2].contains(&b'C') {
            tokens.next()
        } else {
            None
        };
        if matches!(code[1], b'M' | b'T' | b'A' | b'R' | b'C') {
            scanned_changes += 1;
        }
        if matches!(code[1], b'D' | b'R') {
            deleted_paths += 1;
        }
        if code.starts_with(b"??") {
            untracked_added =
                untracked_added.saturating_add(untracked_lines(&String::from_utf8_lossy(path)));
            continue;
        }
        digest.update(&code[..2]);
        for path in std::iter::once(path).chain(source) {
            digest.update((path.len() as u64).to_le_bytes());
            digest.update(path);
            tracked_metadata(path, &mut digest);
        }
    }
    WorktreeStatus {
        clean,
        untracked_added,
        dirty_key: Some(hex::encode(digest.finalize())),
        scanned_changes,
        deleted_paths,
    }
}

/// An initialized submodule needs a resolved HEAD before its counts can be reused.
fn hash_dirty_metadata(worktree: &Path, path: &[u8], digest: &mut Sha256) -> Option<()> {
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        worktree.join(std::ffi::OsStr::from_bytes(path))
    };
    #[cfg(not(unix))]
    let path = worktree.join(String::from_utf8_lossy(path).as_ref());
    let metadata = std::fs::symlink_metadata(&path).ok();
    if let Some((metadata, modified)) = metadata.as_ref().and_then(|metadata| {
        metadata
            .modified()
            .ok()
            .map(|modified| (metadata, modified))
    }) {
        let (sign, nanos) = match modified.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(duration) => (1, duration.as_nanos()),
            Err(before) => (2, before.duration().as_nanos()),
        };
        digest.update([sign]);
        digest.update(metadata.len().to_le_bytes());
        digest.update(nanos.to_le_bytes());
    } else {
        digest.update([0]);
    }
    let git_dir = metadata.filter(|metadata| metadata.is_dir()).and_then(|_| {
        worktree::git_admin_dir_from_checkout_metadata(&path)
            .ok()
            .flatten()
    });
    let head = if let Some(git_dir) = git_dir {
        let common_dir = super::git_refs::common_dir(&git_dir)?;
        super::git_refs::head_sha(&git_dir, &common_dir)?
    } else {
        String::new()
    };
    digest.update((head.len() as u64).to_le_bytes());
    digest.update(head.as_bytes());
    Some(())
}

/// Shared byte budget for one status probe's untracked reads. A file past the
/// remaining budget still marks the tree dirty through its status entry; the
/// budget only bounds the churn line count, so one refresh never reads more
/// than this however many untracked files the tree holds.
const UNTRACKED_READ_BUDGET: u64 = 8 * 1024 * 1024;

/// Line count of a blob the way numstat counts an added file: newlines plus a
/// trailing partial line. A NUL in the first 8000 bytes reads as binary (git's
/// own heuristic) and counts nothing, mirroring numstat's `-` cells.
fn count_added_lines(bytes: &[u8]) -> u32 {
    if bytes[..bytes.len().min(8000)].contains(&0) {
        return 0;
    }
    let newlines = bytes.iter().filter(|byte| **byte == b'\n').count();
    let tail = usize::from(bytes.last().is_some_and(|byte| *byte != b'\n'));
    (newlines + tail).min(u32::MAX as usize) as u32
}

fn parse_commit_count(count: &str) -> Option<u32> {
    count
        .parse::<u64>()
        .ok()
        .map(|count| count.min(u64::from(u32::MAX)) as u32)
}

/// The commit a worktree's diff is measured against: the merge-base between its
/// HEAD and the repo's trunk — the fork point a PR diffs against. Returns
/// `None` (so the header simply omits stats) when there is no shared ancestor,
/// e.g. an orphan branch.
fn diff_base(worktree: &Path, trunk: &str) -> Option<String> {
    git_line(worktree, &["merge-base", "HEAD", trunk])
}

fn parse_numstat(output: &str) -> DiffStats {
    let mut stats = DiffStats::default();
    for line in output.lines() {
        let mut columns = line.split('\t');
        stats.added = stats
            .added
            .saturating_add(parse_numstat_cell(columns.next()));
        stats.removed = stats
            .removed
            .saturating_add(parse_numstat_cell(columns.next()));
    }
    stats
}

fn parse_numstat_cell(cell: Option<&str>) -> u32 {
    cell.and_then(|value| value.parse::<u64>().ok())
        .map(|value| value.min(u64::from(u32::MAX)) as u32)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
