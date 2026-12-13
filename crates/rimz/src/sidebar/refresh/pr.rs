//! Producer-only pull-request and branch-CI enrichment.
//!
//! The probe shells out to the repo's forge CLI on a long TTL, publishes `pr-state.json`, and lets
//! consumers project the cached map without forking. GitHub resolves each due repository in bounded
//! GraphQL batches; `gt` follows terminal candidates with a Gitea detail read for canonical merge
//! state and commit metadata. GitHub projects aggregate check rollups; `gt` reads combined commit
//! status where HTTP 404 means no CI and any other failure fails checkout targets.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::RuntimePaths;
use crate::disk::single_flight::{Coalesced, Coordination, ProducerGuard};
use crate::forge::pr_state::{
    BranchRow, OpenPrFacts, PrLink, PrQueueFact, PrStateCache, PrStateSnapshot, ProbeFailureReason,
    RepoProbe, TargetStamp, UNSUPPORTED_REPO_KEY, read_pr_state_cache,
};
use crate::forge::{self, ForgeCli};
use crate::sidebar::refresh::git_stats::{
    DiffStatsCache, focused_worktree_paths, hot_worktree_paths, is_trunk_branch,
    needed_worktree_paths, read_diff_stats_cache,
};
use crate::sidebar::timing::{PR_STATE_HOT_TTL, PR_STATE_RETRY_TTL, PR_STATE_TTL};
use crate::store::snapshot::{SidebarSnapshot, WorktreeCi, WorktreePrState};
use crate::utils::time::unix_now_ms;

mod transitions;

const PR_STATE_WAIT_STEP: Duration = Duration::from_millis(20);
const PR_STATE_WAIT_STEPS: u32 = 15;
const FORCED_PR_STATE_WAIT: Duration = Duration::from_secs(10);
const PR_STATE_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PARALLEL_PR_PROBES: usize = 8;
const GH_BULK_MAX_ALIASES: usize = 100;
const PR_STACK_DEPTH: usize = 8;
// Local worktree creation and forge PR creation use different clocks.
const TERMINAL_PR_CLOCK_SKEW: jiff::SignedDuration = jiff::SignedDuration::from_mins(5);

pub(in crate::sidebar) fn cached_pr_state_cache(path: &Path) -> Arc<PrStateCache> {
    crate::disk::parse_cache::read_json_cache_matching(path, |_| true)
}

fn pr_state_failure_ttl(consecutive_failures: u32, cap: Duration) -> Duration {
    let retry_ms = PR_STATE_RETRY_TTL.as_millis() as u64;
    let cap_ms = cap.as_millis() as u64;
    let shift = consecutive_failures.saturating_sub(1).min(63);
    let factor = 1_u64.checked_shl(shift).unwrap_or(u64::MAX);
    Duration::from_millis(retry_ms.saturating_mul(factor).min(cap_ms))
}

/// Failure running a forced PR-state refresh for one checkout.
#[derive(Debug, thiserror::Error)]
pub enum PrRefreshErr {
    #[error("reading room snapshot for PR refresh: {0}")]
    Snapshot(#[source] crate::store::snapshot::SnapshotErr),
    #[error("could not read git state for {path}; retry `rimz worktree status --fresh`")]
    Discovery { path: PathBuf },
    #[error("could not open PR-state lock {path}; retry `rimz worktree status --fresh`")]
    LockUnavailable { path: PathBuf },
    #[error(
        "timed out after {waited:?} waiting for PR-state lock {path}; another refresh is running, retry `rimz worktree status --fresh`"
    )]
    LockTimeout { path: PathBuf, waited: Duration },
    #[error("writing PR-state cache {path}: {source}")]
    CacheWrite {
        path: PathBuf,
        #[source]
        source: crate::disk::atomic::AtomicErr,
    },
}

/// Run the whole-repo PR producer pass for `checkout`'s repository in `store`'s room,
/// forcing that repository due and preserving every cached sibling path.
pub fn refresh_pr_state(
    store: &crate::Store,
    session: &str,
    checkout: &Path,
    branch: Option<&str>,
) -> std::result::Result<PrStateSnapshot, PrRefreshErr> {
    let started_ms = unix_now_ms();
    let config = crate::config::MachineConfig::load_lenient();
    let runtime = store.runtime_paths();
    let snapshot =
        crate::sidebar::consumer::PublishedSnapshotReader::new(runtime.clone(), session, None)
            .read_with_config(store.paths(), config.clone())
            .map_err(PrRefreshErr::Snapshot)?;
    refresh_pr_state_for_snapshot(
        &snapshot,
        runtime,
        checkout,
        branch,
        started_ms,
        FORCED_PR_STATE_WAIT,
        PR_STATE_WAIT_STEP,
        probe_repo_group,
    )
    .map(PrStateSnapshot)
}

enum ForcedLock {
    ReusedPeer(Box<PrStateCache>),
    Produce(ProducerGuard),
}

fn peer_pass_reusable(
    cache: &PrStateCache,
    target: &Target,
    branch: Option<&str>,
    started_ms: u64,
) -> bool {
    let checkout_key = target.path.as_str();
    let expected_head = target.head_sha.as_deref().unwrap_or_default();
    let branch_covered = branch.is_none_or(|branch| {
        cache
            .branches
            .get(&target.repo_key)
            .and_then(|rows| rows.get(branch))
            .is_some_and(|row| !row.unread)
    });
    cache.path_repos.get(checkout_key).map(String::as_str) == Some(target.repo_key.as_str())
        && !cache.discovery_failures.contains_key(checkout_key)
        && cache.target_seen.get(checkout_key) == Some(&target.stamp())
        && cache.head_seen.get(checkout_key).map(String::as_str) == Some(expected_head)
        && cache
            .repos
            .get(&target.repo_key)
            .is_some_and(|probe| probe.refreshed_at_ms >= started_ms)
        && branch_covered
}

fn acquire_forced_pr_lock(
    lock_path: &Path,
    cache_path: &Path,
    target: &Target,
    branch: Option<&str>,
    started_ms: u64,
    wait: Duration,
    wait_step: Duration,
) -> std::result::Result<ForcedLock, PrRefreshErr> {
    let started = std::time::Instant::now();
    let deadline = started.checked_add(wait);
    let fresh = || {
        let cache = cached_pr_state_cache(cache_path);
        peer_pass_reusable(&cache, target, branch, started_ms).then(|| (*cache).clone())
    };
    loop {
        let remaining = deadline.map(|d| d.saturating_duration_since(std::time::Instant::now()));
        let (step, poll_steps) = match remaining {
            Some(rem) if rem.is_zero() => (Duration::ZERO, 0),
            Some(rem) => (wait_step.min(rem).max(Duration::from_millis(1)), 1),
            None => (wait_step.max(Duration::from_millis(1)), 1),
        };
        // `coordinate` already runs `fresh` under the lock on win, so `Produce` holds only
        // when no reusable peer pass is cached.
        match crate::disk::single_flight::coordinate(lock_path, step, poll_steps, fresh) {
            Coordination::Shared(cache) => return Ok(ForcedLock::ReusedPeer(Box::new(cache))),
            Coordination::Produce(guard) => return Ok(ForcedLock::Produce(guard)),
            Coordination::Unavailable => {
                return Err(PrRefreshErr::LockUnavailable {
                    path: lock_path.to_path_buf(),
                });
            }
            Coordination::ContentionTimeout => {
                if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                    return Err(PrRefreshErr::LockTimeout {
                        path: lock_path.to_path_buf(),
                        waited: started.elapsed(),
                    });
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn refresh_pr_state_for_snapshot(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    checkout: &Path,
    branch: Option<&str>,
    started_ms: u64,
    wait: Duration,
    wait_step: Duration,
    probe_group: impl Fn(&str, &RepoGroup, &BTreeMap<String, PrLink>) -> RepoGroupProbe + Sync,
) -> std::result::Result<PrStateCache, PrRefreshErr> {
    let checkout_canon = checkout
        .canonicalize()
        .unwrap_or_else(|_| checkout.to_path_buf());
    let checkout_key = checkout_canon.to_string_lossy().into_owned();
    let path = runtime.pr_state_path();
    let diff_cache = read_diff_stats_cache(&runtime.diff_stats_path());
    let mut state = super::ProducerRefreshState::default();
    let mut reached = BTreeSet::new();
    let forced_target = match discover_target(&checkout_key, &diff_cache, &mut state, &mut reached)
    {
        Ok(Discovery::Target(target)) => target,
        Ok(Discovery::NoForge | Discovery::Detached) => return Ok(read_pr_state_cache(&path)),
        Err(RetryableDiscovery) => {
            return Err(PrRefreshErr::Discovery {
                path: checkout_canon,
            });
        }
    };

    let lock_path = runtime.lock_path("pr-state.lock");
    let _guard = match acquire_forced_pr_lock(
        &lock_path,
        &path,
        &forced_target,
        branch,
        started_ms,
        wait,
        wait_step,
    )? {
        ForcedLock::ReusedPeer(cache) => return Ok(*cache),
        ForcedLock::Produce(guard) => guard,
    };
    let forced_repo_key = forced_target.repo_key;

    let prior: PrStateCache = crate::disk::atomic::read_json_cache(&path);
    let diff_cache = read_diff_stats_cache(&runtime.diff_stats_path());
    let now_ms = unix_now_ms();
    let probe_demand =
        crate::harness::schedule::probe::probe_demand(runtime, snapshot.project_root.as_deref());
    let (condition_scopes, needed) = collect_pr_demand(
        snapshot,
        runtime,
        probe_demand,
        Some(&checkout_key),
        branch,
        Some(&prior),
    );
    let hot = hot_worktree_paths(snapshot).into_keys().collect();
    let focused = focused_worktree_paths(snapshot);
    let discovered = build_targets(&condition_scopes, &needed, &diff_cache, &mut state);
    let groups = group_targets(discovered.targets);
    let due = due_repo_keys(
        &groups,
        &prior,
        &hot,
        &focused,
        Some(&forced_repo_key),
        now_ms,
    );
    let retry = DiscoveryRetry::new(
        &prior,
        &discovered.retryable,
        &condition_scopes,
        &hot,
        &focused,
        now_ms,
    );
    let (cache, write_err) = execute_pr_pass(
        snapshot.project_root.as_deref(),
        runtime,
        &groups,
        &due,
        &retry,
        &prior,
        &needed,
        &diff_cache,
        &discovered.detached,
        now_ms,
        true,
        &probe_group,
    );
    if let Some(source) = write_err {
        return Err(PrRefreshErr::CacheWrite { path, source });
    }
    Ok(cache)
}

fn collect_pr_demand(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    mut condition_scopes: BTreeMap<String, BTreeSet<String>>,
    extra_path: Option<&str>,
    extra_branch: Option<&str>,
    preserve_from: Option<&PrStateCache>,
) -> (BTreeMap<String, BTreeSet<String>>, Vec<String>) {
    add_booking_demand(
        &mut condition_scopes,
        &super::bookings::read_bookings_cache(&runtime.bookings_path()),
        snapshot.project_root.as_deref(),
    );
    add_root_demand(
        &mut condition_scopes,
        super::launched::branch_demand(&super::launched::read_launched_cache(
            &runtime.launched_path(),
        )),
        snapshot.project_root.as_deref(),
    );
    if let (Some(extra), Some(branch)) = (extra_path, extra_branch)
        && Path::new(extra).is_dir()
    {
        condition_scopes
            .entry(extra.to_owned())
            .or_default()
            .insert(branch.to_owned());
    }
    let mut needed = pr_demand_paths(snapshot, condition_scopes.keys().cloned().collect());
    if let Some(extra) = extra_path
        && Path::new(extra).is_dir()
        && !needed.iter().any(|known| known == extra)
    {
        needed.push(extra.to_owned());
    }
    if let Some(prior) = preserve_from {
        for cached in prior.path_repos.keys() {
            if Path::new(cached).is_dir() && !needed.iter().any(|known| known == cached) {
                needed.push(cached.clone());
            }
        }
    }
    (condition_scopes, needed)
}

#[allow(clippy::too_many_arguments)]
fn execute_pr_pass(
    project_root: Option<&Path>,
    runtime: &RuntimePaths,
    groups: &BTreeMap<String, RepoGroup>,
    due: &BTreeSet<String>,
    retry: &DiscoveryRetry,
    prior: &PrStateCache,
    needed: &[String],
    diff_cache: &DiffStatsCache,
    detached: &BTreeSet<String>,
    now_ms: u64,
    write_cache: bool,
    probe_group: &(impl Fn(&str, &RepoGroup, &BTreeMap<String, PrLink>) -> RepoGroupProbe + Sync),
) -> (PrStateCache, Option<crate::disk::atomic::AtomicErr>) {
    let (mut cache, failed) = probe_due_repos_with(
        groups,
        due,
        retry,
        prior,
        needed,
        diff_cache,
        now_ms,
        probe_group,
    );
    mark_detached(&mut cache, detached);
    if !write_cache {
        return (cache, None);
    }
    let path = runtime.pr_state_path();
    match write_pr_state_cache(&path, &cache) {
        Ok(()) => {
            if let Some(project_root) = project_root {
                emit_transitions(
                    runtime,
                    project_root,
                    transitions::transitions(prior, &cache, groups, &failed),
                );
            }
            (cache, None)
        }
        Err(err) => (cache, Some(err)),
    }
}

struct PrPassWork {
    runtime: RuntimePaths,
    project_root: Option<PathBuf>,
    groups: BTreeMap<String, RepoGroup>,
    target_paths: BTreeSet<String>,
    retryable: BTreeSet<String>,
    detached: BTreeSet<String>,
    condition_scopes: BTreeMap<String, BTreeSet<String>>,
    needed: Vec<String>,
    diff_cache: Arc<DiffStatsCache>,
    hot: BTreeSet<String>,
    focused: BTreeSet<String>,
}

impl PrPassWork {
    fn due_and_reconcile(
        &self,
        cache: &PrStateCache,
        now_ms: u64,
    ) -> (BTreeSet<String>, DiscoveryRetry, bool) {
        let due = due_repo_keys(&self.groups, cache, &self.hot, &self.focused, None, now_ms);
        let retry = DiscoveryRetry::new(
            cache,
            &self.retryable,
            &self.condition_scopes,
            &self.hot,
            &self.focused,
            now_ms,
        );
        let needs_reconcile =
            needs_target_reconcile(
                cache,
                &self.needed,
                &self.diff_cache,
                &self.target_paths,
                &retry,
            ) || unsupported_probe_due(cache, &self.needed, &self.hot, &self.focused, now_ms)
                || cache.detached != self.detached
                || cache.branches.iter().any(|(repo, rows)| {
                    rows.keys()
                        .any(|branch| !branch_is_demanded(&self.groups, &retry, repo, branch))
                });
        (due, retry, needs_reconcile)
    }

    fn run_locked(
        self,
        allow_local: bool,
        probe_group: &(impl Fn(&str, &RepoGroup, &BTreeMap<String, PrLink>) -> RepoGroupProbe + Sync),
    ) -> Option<PrStateCache> {
        let path = self.runtime.pr_state_path();
        let lock_path = self.runtime.lock_path("pr-state.lock");
        let fresh = || {
            let cache = cached_pr_state_cache(&path);
            let now_ms = unix_now_ms();
            let (due, _, needs_reconcile) = self.due_and_reconcile(&cache, now_ms);
            (due.is_empty() && !needs_reconcile).then(|| (*cache).clone())
        };
        let guard: Option<ProducerGuard> = match crate::disk::single_flight::coalesce(
            &lock_path,
            PR_STATE_WAIT_STEP,
            PR_STATE_WAIT_STEPS,
            fresh,
        ) {
            Coalesced::Shared(cache) => return Some(cache),
            Coalesced::Produce(guard) => Some(guard),
            Coalesced::ProduceLocal if allow_local => None,
            Coalesced::ProduceLocal => return None,
        };
        let prior: PrStateCache = crate::disk::atomic::read_json_cache(&path);
        let now_ms = unix_now_ms();
        let (due, retry, needs_reconcile) = self.due_and_reconcile(&prior, now_ms);
        if due.is_empty() && !needs_reconcile {
            return Some(prior);
        }
        let (cache, _) = execute_pr_pass(
            self.project_root.as_deref(),
            &self.runtime,
            &self.groups,
            &due,
            &retry,
            &prior,
            &self.needed,
            &self.diff_cache,
            &self.detached,
            now_ms,
            guard.is_some(),
            probe_group,
        );
        Some(cache)
    }
}

struct PrWorkerJob {
    workspace: crate::WorkspaceId,
    run: Box<dyn FnOnce() + Send + 'static>,
}

#[derive(Default)]
struct PrWorkerShared {
    busy: bool,
    pending: Option<PrWorkerJob>,
    closed: bool,
}

#[derive(Default)]
pub(super) struct PrWorker {
    shared: Option<Arc<(Mutex<PrWorkerShared>, Condvar)>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for PrWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrWorker")
            .field("started", &self.thread.is_some())
            .finish()
    }
}

impl Drop for PrWorker {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.take() {
            let (lock, cv) = &*shared;
            let mut guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.closed = true;
            cv.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl PrWorker {
    fn is_busy(&self) -> bool {
        let Some(shared) = self.shared.as_ref() else {
            return false;
        };
        let (lock, _) = &**shared;
        let guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.busy || guard.pending.is_some()
    }

    fn ensure_started(
        &mut self,
        workspace: &crate::WorkspaceId,
    ) -> Option<&Arc<(Mutex<PrWorkerShared>, Condvar)>> {
        if self
            .thread
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
        {
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            self.shared = None;
        }
        if self.thread.is_none() {
            let shared = Arc::new((Mutex::new(PrWorkerShared::default()), Condvar::new()));
            let worker_shared = Arc::clone(&shared);
            match std::thread::Builder::new()
                .name("rimz-pr-state".to_owned())
                .spawn(move || run_pr_worker_loop(worker_shared))
            {
                Ok(handle) => {
                    self.shared = Some(shared);
                    self.thread = Some(handle);
                }
                Err(err) => {
                    tracing::warn!(
                        workspace = %workspace,
                        tags.operation = "pr_state.worker_spawn",
                        error = &err as &dyn std::error::Error,
                        "sidebar: failed to spawn PR-state worker",
                    );
                    return None;
                }
            }
        }
        self.shared.as_ref()
    }

    fn try_submit(&mut self, job: PrWorkerJob) -> bool {
        let workspace = job.workspace.clone();
        let Some(shared) = self.ensure_started(&workspace) else {
            return false;
        };
        let (lock, cv) = &**shared;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.busy || guard.pending.is_some() || guard.closed {
            return false;
        }
        guard.pending = Some(job);
        guard.busy = true;
        cv.notify_one();
        true
    }

    #[cfg(any(test, feature = "testkit"))]
    pub(super) fn wait_until_idle(&self) {
        let Some(shared) = self.shared.as_ref() else {
            return;
        };
        let (lock, cv) = &**shared;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while (guard.busy || guard.pending.is_some()) && !guard.closed {
            guard = cv
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    #[cfg(test)]
    fn is_idle(&self) -> bool {
        !self.is_busy()
    }

    #[cfg(test)]
    fn is_started(&self) -> bool {
        self.thread.is_some()
    }

    #[cfg(test)]
    fn wait_until_idle_timeout(&self, timeout: Duration) -> bool {
        let Some(shared) = self.shared.as_ref() else {
            return true;
        };
        let (lock, cv) = &**shared;
        let deadline = std::time::Instant::now() + timeout;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while (guard.busy || guard.pending.is_some()) && !guard.closed {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return false;
            };
            let (next, result) = cv
                .wait_timeout(guard, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = next;
            if result.timed_out() && (guard.busy || guard.pending.is_some()) && !guard.closed {
                return false;
            }
        }
        true
    }
}

fn run_pr_worker_loop(shared: Arc<(Mutex<PrWorkerShared>, Condvar)>) {
    let (lock, cv) = &*shared;
    loop {
        let job = {
            let mut guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while guard.pending.is_none() && !guard.closed {
                guard = cv
                    .wait(guard)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if guard.closed {
                guard.pending = None;
                guard.busy = false;
                cv.notify_all();
                return;
            }
            guard.pending.take()
        };
        let Some(job) = job else {
            continue;
        };
        let workspace = job.workspace;
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job.run)) {
            let reason = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown panic payload");
            tracing::warn!(
                workspace = %workspace,
                tags.operation = "pr_state.worker_panic",
                reason,
                "sidebar: PR-state worker panicked",
            );
        }
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.busy = false;
        cv.notify_all();
    }
}

fn submit_pr_worker(
    worker: &mut PrWorker,
    work: PrPassWork,
    probe_group: impl Fn(&str, &RepoGroup, &BTreeMap<String, PrLink>) -> RepoGroupProbe
    + Send
    + Sync
    + 'static,
) {
    let workspace = work.runtime.workspace_id.clone();
    let frame = crate::utils::env::current_frame();
    #[cfg(test)]
    let pinned_clock = crate::utils::time::pinned_clock();
    let job = PrWorkerJob {
        workspace,
        run: Box::new(move || {
            #[cfg(test)]
            let _clock = pinned_clock.map(crate::utils::time::pin_clock);
            crate::utils::env::with_scope(frame, || {
                let _ = work.run_locked(false, &probe_group);
            });
        }),
    };
    let _ = worker.try_submit(job);
}

struct LaneGuard(crate::lane::WorkLane);

impl Drop for LaneGuard {
    fn drop(&mut self) {
        crate::lane::set(self.0);
    }
}

pub(super) fn produce_pr_states(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    pass: super::RefreshPass,
    state: &mut super::ProducerRefreshState,
    probe_demand: BTreeMap<String, BTreeSet<String>>,
) -> PrStateCache {
    produce_pr_states_with(
        snapshot,
        runtime,
        pass,
        state,
        probe_demand,
        probe_repo_group,
    )
}

fn produce_pr_states_with(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    pass: super::RefreshPass,
    state: &mut super::ProducerRefreshState,
    probe_demand: BTreeMap<String, BTreeSet<String>>,
    probe_group: impl Fn(&str, &RepoGroup, &BTreeMap<String, PrLink>) -> RepoGroupProbe
    + Send
    + Sync
    + 'static,
) -> PrStateCache {
    let path = runtime.pr_state_path();
    if pass == super::RefreshPass::Host && state.pr_worker.is_busy() {
        return read_pr_state_cache(&path);
    }
    let cache = cached_pr_state_cache(&path);
    let now_ms = unix_now_ms();
    let (condition_scopes, needed) =
        collect_pr_demand(snapshot, runtime, probe_demand, None, None, None);
    let diff_cache = read_diff_stats_cache(&runtime.diff_stats_path());
    let hot = hot_worktree_paths(snapshot).into_keys().collect();
    let focused = focused_worktree_paths(snapshot);
    if let Some(due) = cached_due_repo_keys(
        &condition_scopes,
        &cache,
        &needed,
        &diff_cache,
        &hot,
        &focused,
        now_ms,
    ) && due.is_empty()
    {
        return (*cache).clone();
    }

    let discovered = build_targets(&condition_scopes, &needed, &diff_cache, state);
    let groups = group_targets(discovered.targets);
    let target_paths = current_target_paths(&groups);
    let work = PrPassWork {
        runtime: runtime.clone(),
        project_root: snapshot.project_root.clone(),
        groups,
        target_paths,
        retryable: discovered.retryable,
        detached: discovered.detached,
        condition_scopes,
        needed,
        diff_cache,
        hot,
        focused,
    };
    let (due, _, needs_reconcile) = work.due_and_reconcile(&cache, now_ms);
    if due.is_empty() && !needs_reconcile {
        return (*cache).clone();
    }

    match pass {
        super::RefreshPass::OneShot => work
            .run_locked(true, &probe_group)
            .unwrap_or_else(|| (*cache).clone()),
        super::RefreshPass::Host => {
            submit_pr_worker(&mut state.pr_worker, work, probe_group);
            (*cache).clone()
        }
    }
}

/// Joins each fired, unfinished booking's own branch to the branch demand at the room's
/// project root, so the bookings lane reads that branch's pull request from these rows.
fn add_booking_demand(
    demand: &mut BTreeMap<String, BTreeSet<String>>,
    bookings: &super::bookings::BookingsCache,
    project_root: Option<&Path>,
) {
    add_root_demand(
        demand,
        super::bookings::branch_demand(bookings),
        project_root,
    );
}

/// Joins `branches` to the branch demand at the room's project root: a booking's or a
/// launched entry's own branch, whose pull request its lane reads from these rows.
fn add_root_demand(
    demand: &mut BTreeMap<String, BTreeSet<String>>,
    branches: BTreeSet<String>,
    project_root: Option<&Path>,
) {
    let Some(root) = project_root.filter(|root| root.is_dir()) else {
        return;
    };
    if branches.is_empty() {
        return;
    }
    demand
        .entry(root.to_string_lossy().into_owned())
        .or_default()
        .extend(branches);
}

/// The git demand plus every listed worktree root but the project root's own
/// checkout, so a worktree that nothing but its open pull request holds keeps
/// its reading.
fn pr_demand_paths(snapshot: &SidebarSnapshot, condition_scopes: BTreeSet<String>) -> Vec<String> {
    let mut needed = needed_worktree_paths(snapshot, condition_scopes);
    for root in &snapshot.worktree_roots {
        if snapshot.project_root.as_deref() == Some(root.as_path()) || !root.is_dir() {
            continue;
        }
        let path = root.to_string_lossy().into_owned();
        if !needed.contains(&path) {
            needed.push(path);
        }
    }
    needed
}

fn next_consecutive_failures(prior: Option<&RepoProbe>, ok: bool) -> u32 {
    if ok {
        0
    } else {
        prior
            .map(|probe| probe.consecutive_failures)
            .unwrap_or_default()
            .saturating_add(1)
    }
}

#[derive(Default)]
struct RepoDueInputs {
    hot: bool,
    nudged: bool,
    has_uncached: bool,
}

fn cached_due_repo_keys(
    branch_demand: &BTreeMap<String, BTreeSet<String>>,
    cache: &PrStateCache,
    needed: &[String],
    diff_cache: &DiffStatsCache,
    hot: &BTreeSet<String>,
    focused: &BTreeSet<String>,
    now_ms: u64,
) -> Option<BTreeSet<String>> {
    let mut inputs = BTreeMap::<String, RepoDueInputs>::new();
    let mut demanded = BTreeMap::<&str, BTreeSet<&str>>::new();
    let mut retrying = BTreeSet::<(&str, &str)>::new();
    for (scope, branches) in branch_demand {
        if let Some(repo) = cache
            .path_repos
            .get(scope)
            .filter(|repo| repo.as_str() != UNSUPPORTED_REPO_KEY)
        {
            let branches = branches.iter().map(String::as_str);
            if cache.discovery_failures.contains_key(scope) {
                retrying.extend(branches.map(|branch| (repo.as_str(), branch)));
            } else {
                demanded.entry(repo).or_default().extend(branches);
            }
        }
    }
    if cache.branches.iter().any(|(repo, rows)| {
        rows.keys().any(|branch| {
            !retrying.contains(&(repo.as_str(), branch.as_str()))
                && !demanded
                    .get(repo.as_str())
                    .is_some_and(|branches| branches.contains(branch.as_str()))
        })
    }) {
        return None;
    }
    for (repo, branches) in demanded {
        let input = inputs.entry(repo.to_owned()).or_default();
        for branch in branches {
            let row = cache.branches.get(repo).and_then(|rows| rows.get(branch));
            input.has_uncached |= row.is_none();
            input.hot |= row.is_some_and(|row| has_pending_ci(row.pr.as_ref(), row.ci));
        }
    }
    for path in needed {
        if cache.discovery_failures.contains_key(path) {
            if discovery_retry_due(cache, path, hot, focused, now_ms) {
                return None;
            }
            continue;
        }
        let head_sha = target_head_sha(diff_cache, path);
        let has_uncached = !cache.head_seen.contains_key(path);
        let pending_ci = path_has_pending_ci(cache, path);
        let Some(repo_key) = cache.path_repos.get(path) else {
            if has_uncached || cached_head_nudged(&cache.head_seen, path, head_sha) {
                return None;
            }
            continue;
        };
        let input = inputs.entry(repo_key.clone()).or_default();
        input.hot |= hot.contains(path) || focused.contains(path) || pending_ci;
        input.nudged |= repo_key != UNSUPPORTED_REPO_KEY
            && cached_head_nudged(&cache.head_seen, path, head_sha);
        input.has_uncached |= has_uncached;
    }
    Some(
        inputs
            .into_iter()
            .filter_map(|(repo_key, input)| {
                let ttl = repo_tier_ttl(input.hot);
                repo_due(
                    cache.repos.get(&repo_key),
                    ttl,
                    now_ms,
                    input.nudged,
                    input.has_uncached,
                )
                .then_some(repo_key)
            })
            .collect(),
    )
}

fn target_head_sha<'a>(diff_cache: &'a DiffStatsCache, path: &str) -> Option<&'a str> {
    diff_cache
        .entries
        .get(path)
        .and_then(|entry| entry.head_sha.as_deref())
}

fn head_nudged(head_seen: &BTreeMap<String, String>, path: &str, head_sha: Option<&str>) -> bool {
    head_sha.is_some_and(|head_sha| head_seen.get(path).is_none_or(|seen| seen != head_sha))
}

/// Treat `diff-stats.json`'s head as a no-I/O hint: read the live HEAD in-process only when the
/// hint disagrees with `head_seen`, so a stale diff-stats entry never nudges a path whose live
/// HEAD already matches `head_seen`.
fn cached_head_nudged(
    head_seen: &BTreeMap<String, String>,
    path: &str,
    diff_head: Option<&str>,
) -> bool {
    if !head_nudged(head_seen, path, diff_head) {
        return false;
    }
    match live_head_sha(path) {
        Some(live_head) => head_nudged(head_seen, path, Some(&live_head)),
        None => true,
    }
}

fn live_head_sha(path: &str) -> Option<String> {
    let checkout = Path::new(path)
        .ancestors()
        .find(|candidate| candidate.join(".git").exists())?;
    let git_dir = crate::worktree::git_admin_dir_from_checkout_metadata(checkout).ok()??;
    let common_dir = super::git_refs::common_dir(&git_dir)?;
    super::git_refs::head_sha(&git_dir, &common_dir)
}

fn due_repo_keys(
    groups: &BTreeMap<String, RepoGroup>,
    cache: &PrStateCache,
    hot: &BTreeSet<String>,
    focused: &BTreeSet<String>,
    forced_repo: Option<&str>,
    now_ms: u64,
) -> BTreeSet<String> {
    groups
        .iter()
        .filter_map(|(repo_key, group)| {
            if forced_repo == Some(repo_key.as_str()) {
                return Some(repo_key.clone());
            }
            let repo_hot = group.targets.iter().any(|target| {
                if target.branch_only {
                    return cache
                        .branches
                        .get(repo_key)
                        .and_then(|rows| rows.get(&target.branch))
                        .is_some_and(|row| has_pending_ci(row.pr.as_ref(), row.ci));
                }
                hot.contains(&target.path)
                    || focused.contains(&target.path)
                    || path_has_pending_ci(cache, &target.path)
            });
            let nudged = group
                .targets
                .iter()
                .filter(|target| !target.branch_only)
                .any(|target| {
                    head_nudged(&cache.head_seen, &target.path, target.head_sha.as_deref())
                });
            let has_uncached = group.targets.iter().any(|target| {
                if target.branch_only {
                    !cache
                        .branches
                        .get(repo_key)
                        .is_some_and(|rows| rows.contains_key(&target.branch))
                } else {
                    !cache.head_seen.contains_key(&target.path)
                }
            });
            repo_due(
                cache.repos.get(repo_key),
                repo_tier_ttl(repo_hot),
                now_ms,
                nudged,
                has_uncached,
            )
            .then(|| repo_key.clone())
        })
        .collect()
}

fn repo_tier_ttl(repo_hot: bool) -> Duration {
    if repo_hot {
        PR_STATE_HOT_TTL
    } else {
        PR_STATE_TTL
    }
}

/// A verdict is on its way for `path`: its CI is pending, or the merge queue
/// is running CI on its PR.
fn path_has_pending_ci(cache: &PrStateCache, path: &str) -> bool {
    has_pending_ci(cache.states.get(path), cache.branch_ci.get(path).copied())
}

fn has_pending_ci(link: Option<&PrLink>, head_ci: Option<WorktreeCi>) -> bool {
    link.is_some_and(|link| {
        matches!(link.state, WorktreePrState::Open | WorktreePrState::Merged)
            && link.ci == Some(WorktreeCi::Pending)
            || matches!(link.queue(), Some(PrQueueFact::Queued { .. }))
    }) || head_ci == Some(WorktreeCi::Pending)
}

fn repo_due(
    probe: Option<&RepoProbe>,
    ttl: Duration,
    now_ms: u64,
    nudged: bool,
    has_uncached: bool,
) -> bool {
    if nudged || has_uncached {
        return true;
    }
    let Some(probe) = probe else {
        return true;
    };
    let ttl = if probe.ok {
        ttl
    } else {
        pr_state_failure_ttl(probe.consecutive_failures, ttl)
    };
    now_ms.saturating_sub(probe.refreshed_at_ms) > ttl.as_millis() as u64
}

#[derive(Clone, Debug)]
struct Target {
    branch_only: bool,
    path: String,
    branch: String,
    trunk: bool,
    trunk_ref: Option<String>,
    forge_cli: ForgeCli,
    repo_key: String,
    repo_slug: Option<String>,
    remote: forge::RemoteRepo,
    worktree: PathBuf,
    head_sha: Option<String>,
    inherited_head: bool,
    /// A branch-only row for the scope checkout's trunk branch, which emits CI signals only.
    trunk_row: bool,
    marker_created_at: Option<jiff::Timestamp>,
    from_pr: Option<u64>,
}

#[derive(Clone, Debug)]
struct RepoGroup {
    forge_cli: ForgeCli,
    repo_slug: Option<String>,
    origin_url: String,
    worktree: PathBuf,
    targets: Vec<Target>,
}

#[derive(Default)]
struct PrIdentity {
    head_branch: Option<String>,
    cross_repo: Option<bool>,
}

impl Target {
    fn stamp(&self) -> TargetStamp {
        TargetStamp {
            branch: self.branch.clone(),
            incarnation: self.marker_created_at,
        }
    }

    fn pr_link(
        &self,
        state: WorktreePrState,
        number: u64,
        identity: PrIdentity,
        ci: Option<WorktreeCi>,
        ci_sha: Option<String>,
        merge_sha: Option<String>,
    ) -> PrLink {
        PrLink {
            open: None,
            stack: Default::default(),
            branch: Some(self.branch.clone()),
            head_branch: identity.head_branch,
            cross_repo: identity.cross_repo,
            incarnation: self.marker_created_at,
            state,
            number: Some(number),
            url: self.remote.pr_web_url(number),
            ci,
            ci_sha,
            merge_sha,
        }
    }

    fn stamp_pr_url(&self, mut link: PrLink) -> PrLink {
        link.branch = Some(self.branch.clone());
        link.incarnation = self.marker_created_at;
        link.url = link
            .number
            .and_then(|number| self.remote.pr_web_url(number));
        link
    }

    fn owns_link(&self, link: &PrLink) -> bool {
        TargetStamp::owns(&self.branch, self.marker_created_at, link)
    }

    fn accepts_terminal_pr(&self, number: u64, created_at: Option<jiff::Timestamp>) -> bool {
        if self.from_pr == Some(number) {
            return true;
        }
        let (Some(marker_created_at), Some(created_at)) = (self.marker_created_at, created_at)
        else {
            return true;
        };
        created_at
            .checked_add(TERMINAL_PR_CLOCK_SKEW)
            .map_or(true, |created_at| created_at >= marker_created_at)
    }
}

/// Every needed path's discovery outcome: a target, a retryable failure, or,
/// absent from both, definitively unsupported; `detached` names the unsupported
/// paths whose HEAD is detached outside a branch rebase.
#[derive(Default)]
struct Discovered {
    targets: Vec<Target>,
    retryable: BTreeSet<String>,
    detached: BTreeSet<String>,
}

/// One needed path's definitive discovery: a forge target, or none because its HEAD
/// is detached outside a branch rebase or because nothing names a supported forge.
enum Discovery {
    Target(Box<Target>),
    Detached,
    NoForge,
}

/// Mark the cache's unsupported paths that this pass's discovery found detached.
fn mark_detached(cache: &mut PrStateCache, detached: &BTreeSet<String>) {
    cache.detached = detached
        .iter()
        .filter(|path| {
            cache.path_repos.get(*path).map(String::as_str) == Some(UNSUPPORTED_REPO_KEY)
        })
        .cloned()
        .collect();
}

/// This pass's retryable discovery failures: the paths, those whose backoff
/// entry is absent or due, and the branch rows their prior bindings demand.
#[derive(Default)]
struct DiscoveryRetry {
    paths: BTreeSet<String>,
    due: BTreeSet<String>,
    rows: BTreeSet<(String, String)>,
}

impl DiscoveryRetry {
    fn new(
        cache: &PrStateCache,
        paths: &BTreeSet<String>,
        branch_demand: &BTreeMap<String, BTreeSet<String>>,
        hot: &BTreeSet<String>,
        focused: &BTreeSet<String>,
        now_ms: u64,
    ) -> Self {
        let due = paths
            .iter()
            .filter(|path| discovery_retry_due(cache, path, hot, focused, now_ms))
            .cloned()
            .collect();
        let rows = paths
            .iter()
            .filter_map(|path| {
                let repo = cache
                    .path_repos
                    .get(path)
                    .filter(|repo| repo.as_str() != UNSUPPORTED_REPO_KEY)?;
                let branches = branch_demand.get(path)?;
                Some(branches.iter().map(|branch| (repo.clone(), branch.clone())))
            })
            .flatten()
            .collect();
        Self {
            paths: paths.clone(),
            due,
            rows,
        }
    }
}

/// A retryable path is timed by its `discovery_failures` entry alone; a path
/// without one has never been stamped and is due now.
fn discovery_retry_due(
    cache: &PrStateCache,
    path: &str,
    hot: &BTreeSet<String>,
    focused: &BTreeSet<String>,
    now_ms: u64,
) -> bool {
    cache.discovery_failures.get(path).is_none_or(|entry| {
        let path_hot = hot.contains(path) || focused.contains(path);
        repo_due(Some(entry), repo_tier_ttl(path_hot), now_ms, false, false)
    })
}

/// A discovery read failed (a git file, a canonical path, or a git command),
/// so the path's absence says nothing about its forge.
struct RetryableDiscovery;

fn build_targets(
    branch_demand: &BTreeMap<String, BTreeSet<String>>,
    needed: &[String],
    diff_cache: &DiffStatsCache,
    state: &mut super::ProducerRefreshState,
) -> Discovered {
    let mut discovered = Discovered::default();
    let mut seen_branches = BTreeSet::new();
    let mut reached = BTreeSet::new();
    for path in needed {
        let target = match discover_target(path, diff_cache, state, &mut reached) {
            Ok(Discovery::Target(target)) => *target,
            Ok(Discovery::Detached) => {
                discovered.detached.insert(path.clone());
                continue;
            }
            Ok(Discovery::NoForge) => continue,
            Err(RetryableDiscovery) => {
                discovered.retryable.insert(path.clone());
                continue;
            }
        };
        let trunk_ref = target.trunk_ref.as_deref();
        for branch in branch_demand.get(path).into_iter().flatten() {
            if !seen_branches.insert((target.repo_key.clone(), branch.clone())) {
                continue;
            }
            discovered.targets.push(Target {
                branch_only: true,
                // NUL cannot occur in a checkout path; this key is never published.
                path: format!("\0{branch}"),
                branch: branch.clone(),
                trunk: false,
                head_sha: None,
                inherited_head: false,
                trunk_row: is_trunk_branch(branch, trunk_ref),
                marker_created_at: None,
                from_pr: None,
                ..target.clone()
            });
        }
        discovered.targets.push(target);
    }
    state
        .pr_origins
        .retain(|common_dir, _| reached.contains(common_dir));
    discovered
}

/// One needed path's discovery when its inputs settle it, or `RetryableDiscovery`
/// when a read failed.
fn discover_target(
    path: &str,
    diff_cache: &DiffStatsCache,
    state: &mut super::ProducerRefreshState,
    reached: &mut BTreeSet<PathBuf>,
) -> Result<Discovery, RetryableDiscovery> {
    let worktree = Path::new(path);
    let Some(checkout) = worktree.ancestors().find(|path| path.join(".git").exists()) else {
        return Ok(Discovery::NoForge);
    };
    let Some(git_dir) = crate::worktree::git_admin_dir_from_checkout_metadata(checkout)
        .map_err(|_| RetryableDiscovery)?
    else {
        return Ok(Discovery::NoForge);
    };
    let Some(common_dir) = super::git_refs::common_dir(&git_dir) else {
        return Ok(Discovery::NoForge);
    };
    let common_dir = match common_dir.canonicalize() {
        Ok(common_dir) => common_dir,
        // The repository the checkout names is gone, not unreadable.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Discovery::NoForge);
        }
        Err(_) => return Err(RetryableDiscovery),
    };
    reached.insert(common_dir.clone());
    let branch = match super::git_refs::head_branch(&git_dir, &common_dir) {
        Some(branch) => branch,
        // Git symbolic-ref names a born or unborn branch with exit 0 and exits 1
        // on a detached HEAD.
        None => match super::git_output(worktree, &["symbolic-ref", "-q", "HEAD"]) {
            Some(output) if output.status.success() => first_line(&output.stdout)
                .and_then(|reference| reference.strip_prefix("refs/heads/").map(str::to_owned)),
            Some(output) if output.status.code() == Some(1) => None,
            _ => return Err(RetryableDiscovery),
        },
    };
    let branch = match branch {
        Some(branch) => branch,
        None => {
            let Some(branch) =
                crate::worktree::rebase_branch(&git_dir).map_err(|_| RetryableDiscovery)?
            else {
                return Ok(Discovery::Detached);
            };
            branch
        }
    };
    let stamp = std::fs::metadata(common_dir.join("config"))
        .ok()
        .map(|meta| crate::disk::parse_cache::FileStamp::from_metadata(&meta));
    if !state
        .pr_origins
        .get(&common_dir)
        .is_some_and(|origin| origin.0 == stamp)
    {
        let output = super::git_output(worktree, &["remote", "get-url", "origin"])
            .ok_or(RetryableDiscovery)?;
        let remote = if output.status.success() {
            first_line(&output.stdout)
        } else if output.status.code() == Some(2) {
            // Git remote get-url exits 2 when the remote has no URL.
            None
        } else {
            return Err(RetryableDiscovery);
        };
        state.pr_origins.insert(common_dir.clone(), (stamp, remote));
    }
    let Some(remote) = state
        .pr_origins
        .get(&common_dir)
        .and_then(|origin| origin.1.as_deref())
        .and_then(forge::RemoteRepo::parse)
    else {
        return Ok(Discovery::NoForge);
    };
    let Some(forge_cli) = remote.forge_cli() else {
        return Ok(Discovery::NoForge);
    };
    let diff_entry = diff_cache.entries.get(path);
    let (head_sha, trunk_ref) = match diff_entry {
        Some(entry) => (
            super::git_refs::head_sha(&git_dir, &common_dir).or_else(|| entry.head_sha.clone()),
            entry.trunk.clone(),
        ),
        None => resolve_fallback_refs(checkout, worktree, &git_dir, &common_dir),
    };
    let trunk = is_trunk_branch(&branch, trunk_ref.as_deref());
    let marker = crate::worktree::read_marker_from_checkout_metadata(worktree)
        .ok()
        .flatten();
    let inherited_head = head_sha.as_deref().is_some_and(|head| {
        marker
            .as_ref()
            .is_some_and(|marker| marker.base_ref == head)
            || diff_entry.and_then(|entry| entry.merge_base.as_deref()) == Some(head)
    });
    let repo_slug = remote.repo_slug().map(str::to_owned);
    Ok(Discovery::Target(Box::new(Target {
        branch_only: false,
        path: path.to_owned(),
        branch,
        trunk,
        trunk_ref,
        forge_cli,
        repo_key: remote.repo_key(forge_cli),
        repo_slug,
        remote,
        worktree: worktree.to_path_buf(),
        head_sha,
        inherited_head,
        trunk_row: false,
        marker_created_at: marker.as_ref().map(|marker| marker.created_at),
        from_pr: marker.and_then(|marker| marker.from_pr),
    })))
}

fn resolve_fallback_refs(
    checkout: &Path,
    worktree: &Path,
    git_dir: &Path,
    common_dir: &Path,
) -> (Option<String>, Option<String>) {
    if let Some(refs) = super::git_refs::resolve(checkout) {
        return (Some(refs.head_sha), Some(refs.trunk_name));
    }
    let head_sha = super::git_refs::head_sha(git_dir, common_dir)
        .or_else(|| super::git_line(worktree, &["rev-parse", "--verify", "--quiet", "HEAD"]));
    let trunk_ref = match super::git_refs::trunk(checkout) {
        Some(super::git_refs::TrunkRefs::Files(trunk)) => trunk.map(|(name, _)| name),
        Some(super::git_refs::TrunkRefs::Reftable { .. }) => {
            super::git_refs::resolve_reftable_trunk(worktree)
                .flatten()
                .map(|(name, _)| name)
        }
        None => None,
    };
    (head_sha, trunk_ref)
}

fn first_line(stdout: &[u8]) -> Option<String> {
    String::from_utf8_lossy(stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

fn group_targets(targets: Vec<Target>) -> BTreeMap<String, RepoGroup> {
    let mut groups = BTreeMap::<String, RepoGroup>::new();
    for target in targets {
        let entry = groups
            .entry(target.repo_key.clone())
            .or_insert_with(|| RepoGroup {
                forge_cli: target.forge_cli,
                repo_slug: target.repo_slug.clone(),
                origin_url: target.remote.origin_url(),
                worktree: target.worktree.clone(),
                targets: Vec::new(),
            });
        entry.targets.push(target);
    }
    groups
}

fn current_target_paths(groups: &BTreeMap<String, RepoGroup>) -> BTreeSet<String> {
    groups
        .values()
        .flat_map(|group| {
            group
                .targets
                .iter()
                .filter(|target| !target.branch_only)
                .map(|target| target.path.clone())
        })
        .collect()
}

fn needs_target_reconcile(
    cache: &PrStateCache,
    needed: &[String],
    diff_cache: &DiffStatsCache,
    target_paths: &BTreeSet<String>,
    retry: &DiscoveryRetry,
) -> bool {
    if !retry.due.is_empty()
        || cache
            .discovery_failures
            .keys()
            .any(|path| !retry.paths.contains(path))
    {
        return true;
    }
    needed
        .iter()
        .filter(|path| !target_paths.contains(*path) && !retry.paths.contains(*path))
        .any(|path| {
            cache.states.contains_key(path)
                || cache.branch_ci.contains_key(path)
                || cache.branch_ci_sha.contains_key(path)
                || cache.path_repos.get(path).map(String::as_str) != Some(UNSUPPORTED_REPO_KEY)
                || cache
                    .head_seen
                    .get(path)
                    .map(String::as_str)
                    .unwrap_or_default()
                    != target_head_sha(diff_cache, path).unwrap_or_default()
        })
}

fn unsupported_probe_due(
    cache: &PrStateCache,
    needed: &[String],
    hot: &BTreeSet<String>,
    focused: &BTreeSet<String>,
    now_ms: u64,
) -> bool {
    let mut has_unsupported = false;
    let mut unsupported_hot = false;
    for path in needed {
        if cache.path_repos.get(path).map(String::as_str) != Some(UNSUPPORTED_REPO_KEY) {
            continue;
        }
        has_unsupported = true;
        unsupported_hot |= hot.contains(path) || focused.contains(path);
    }
    has_unsupported
        && repo_due(
            cache.repos.get(UNSUPPORTED_REPO_KEY),
            repo_tier_ttl(unsupported_hot),
            now_ms,
            false,
            false,
        )
}

fn reconcile_target_bookkeeping(
    mut cache: PrStateCache,
    needed: &[String],
    diff_cache: &DiffStatsCache,
    target_paths: &BTreeSet<String>,
    retry: &DiscoveryRetry,
    now_ms: u64,
) -> PrStateCache {
    let current_needed_paths = needed.iter().cloned().collect::<BTreeSet<_>>();
    let kept = |path: &String| {
        current_needed_paths.contains(path)
            && (target_paths.contains(path) || retry.paths.contains(path))
    };
    cache.states.retain(|path, _| kept(path));
    cache.branch_ci.retain(|path, _| kept(path));
    cache
        .branch_ci_sha
        .retain(|path, _| kept(path) && cache.branch_ci.contains_key(path));
    cache.head_seen.retain(|path, _| kept(path));
    cache.path_repos.retain(|path, _| kept(path));
    cache.target_seen.retain(|path, _| kept(path));
    cache
        .discovery_failures
        .retain(|path, _| retry.paths.contains(path));
    for path in &retry.due {
        // The marker means definitively unsupported; this attempt was not.
        if cache.path_repos.get(path).map(String::as_str) == Some(UNSUPPORTED_REPO_KEY) {
            cache.path_repos.remove(path);
        }
        let failures = next_consecutive_failures(cache.discovery_failures.get(path), false);
        cache.discovery_failures.insert(
            path.clone(),
            RepoProbe {
                refreshed_at_ms: now_ms,
                ok: false,
                consecutive_failures: failures,
                last_ok_at_ms: None,
                failure_reason: None,
            },
        );
    }
    let mut saw_unsupported = false;
    for path in needed
        .iter()
        .filter(|path| !target_paths.contains(*path) && !retry.paths.contains(*path))
    {
        saw_unsupported = true;
        cache.states.remove(path);
        cache.branch_ci.remove(path);
        cache.branch_ci_sha.remove(path);
        cache
            .path_repos
            .insert(path.clone(), UNSUPPORTED_REPO_KEY.to_owned());
        cache.head_seen.insert(
            path.clone(),
            target_head_sha(diff_cache, path)
                .unwrap_or_default()
                .to_owned(),
        );
    }
    if saw_unsupported {
        cache.repos.insert(
            UNSUPPORTED_REPO_KEY.to_owned(),
            RepoProbe {
                refreshed_at_ms: now_ms,
                ok: true,
                consecutive_failures: 0,
                last_ok_at_ms: Some(now_ms),
                failure_reason: None,
            },
        );
    }
    cache
}

struct AssignedStates {
    states: BTreeMap<String, PrLink>,
    transitions: Vec<(Target, Option<u64>)>,
}

fn assign_states(
    targets: &[Target],
    open_map: &BTreeMap<String, forge::PrCandidate>,
    open_prs: &[forge::OpenPr],
    prior: &BTreeMap<String, PrLink>,
) -> AssignedStates {
    let mut states = BTreeMap::new();
    let mut transitions = Vec::new();
    for target in targets {
        if target.trunk {
            continue;
        }
        if let Some(candidate) = open_map.get(&target.branch) {
            let mut link = target.pr_link(
                WorktreePrState::Open,
                candidate.number,
                PrIdentity {
                    head_branch: candidate.head_branch.clone(),
                    cross_repo: candidate.cross_repo,
                },
                None,
                None,
                None,
            );
            if let Some(base) = open_prs
                .iter()
                .find(|pr| pr.number == candidate.number)
                .map(|pr| pr.base.clone())
            {
                link.open = Some(OpenPrFacts {
                    head: String::new(),
                    base: Some(base),
                    behind_by: None,
                    mergeability: None,
                    auto_merge: false,
                    review: None,
                    queue: None,
                });
            }
            states.insert(target.path.clone(), link);
            continue;
        }
        if target.branch_only {
            transitions.push((target.clone(), None));
            continue;
        }
        if let Some(link) = prior
            .get(&target.path)
            .filter(|link| target.owns_link(link))
            .cloned()
            .map(|link| target.stamp_pr_url(link))
        {
            match link.state {
                WorktreePrState::Merged
                    if matches!(link.ci, Some(WorktreeCi::Passing | WorktreeCi::Failing))
                        || (link.ci.is_none() && link.merge_sha.is_some()) =>
                {
                    states.insert(target.path.clone(), link);
                }
                WorktreePrState::Merged | WorktreePrState::Open => {
                    transitions.push((target.clone(), link.number));
                }
                WorktreePrState::Closed => {
                    states.insert(target.path.clone(), link);
                }
            }
        } else if prior.contains_key(&target.path) {
            transitions.push((target.clone(), None));
        }
    }
    AssignedStates {
        states,
        transitions,
    }
}

#[cfg(test)]
fn probe_due_repos(
    groups: &BTreeMap<String, RepoGroup>,
    due: &BTreeSet<String>,
    retry: &DiscoveryRetry,
    prior: &PrStateCache,
    needed: &[String],
    diff_cache: &DiffStatsCache,
    now_ms: u64,
) -> (PrStateCache, BTreeSet<String>) {
    probe_due_repos_with(
        groups,
        due,
        retry,
        prior,
        needed,
        diff_cache,
        now_ms,
        &probe_repo_group,
    )
}

#[allow(clippy::too_many_arguments)]
fn probe_due_repos_with(
    groups: &BTreeMap<String, RepoGroup>,
    due: &BTreeSet<String>,
    retry: &DiscoveryRetry,
    prior: &PrStateCache,
    needed: &[String],
    diff_cache: &DiffStatsCache,
    now_ms: u64,
    probe_group: &(impl Fn(&str, &RepoGroup, &BTreeMap<String, PrLink>) -> RepoGroupProbe + Sync),
) -> (PrStateCache, BTreeSet<String>) {
    let target_paths = current_target_paths(groups);
    let mut cache = reconcile_target_bookkeeping(
        prior.clone(),
        needed,
        diff_cache,
        &target_paths,
        retry,
        now_ms,
    );
    reconcile_branch_rows(&mut cache, groups, retry);

    let due_groups = groups
        .iter()
        .filter(|(repo_key, _)| due.contains(*repo_key))
        .collect::<Vec<_>>();
    let probe_one = |repo_key: &str, group: &RepoGroup| {
        let mut states = BTreeMap::new();
        for target in &group.targets {
            let link = if target.branch_only {
                prior
                    .branches
                    .get(repo_key)
                    .and_then(|rows| rows.get(&target.branch))
                    .and_then(|row| row.pr.as_ref())
            } else {
                prior.states.get(&target.path)
            };
            if let Some(link) = link {
                states.insert(target.path.clone(), link.clone());
            }
        }
        probe_group(repo_key, group, &states)
    };
    let results = match due_groups.as_slice() {
        [] => Vec::new(),
        [(repo_key, group)] => {
            let _lane = LaneGuard(crate::lane::current());
            crate::lane::set(crate::lane::WorkLane::Other);
            vec![probe_one(repo_key, group)]
        }
        _ => crate::utils::parallel::bounded_map(
            crate::lane::WorkLane::Other,
            MAX_PARALLEL_PR_PROBES,
            &due_groups,
            |(repo_key, group)| probe_one(repo_key, group),
        ),
    };
    let mut failed = BTreeSet::new();
    for mut result in results {
        attach_stacks(&mut result);
        failed.extend(
            result
                .targets
                .iter()
                .filter(|target| !target.branch_only && result.failed.contains(&target.path))
                .map(|target| target.path.clone()),
        );
        apply_repo_probe(&mut cache, prior, result, now_ms);
    }
    let active_repo_keys = cache.path_repos.values().cloned().collect::<BTreeSet<_>>();
    cache
        .repos
        .retain(|repo_key, _| active_repo_keys.contains(repo_key));
    (cache, failed)
}

struct RepoGroupProbe {
    open: Option<Vec<forge::OpenPr>>,
    repo_key: String,
    targets: Vec<Target>,
    states: BTreeMap<String, PrLink>,
    branch_ci: BTreeMap<String, WorktreeCi>,
    /// Commit SHA each checkout `branch_ci` verdict was read at.
    branch_ci_sha: BTreeMap<String, String>,
    /// The commit each branch-only target's `branch_ci` was read at, where the forge said.
    branch_heads: BTreeMap<String, String>,
    /// Branch-only targets whose CI read failed this pass while the rest of their reading
    /// succeeded: their rows keep the last successful reading, as a failed target's do.
    unread_ci: BTreeSet<String>,
    /// Targets whose reading failed this pass. They republish their prior
    /// entries, and the repository probe succeeded only when this is empty.
    failed: BTreeSet<String>,
    /// Coarse cause of failure when `failed` is non-empty.
    failure_reason: Option<ProbeFailureReason>,
}

impl RepoGroupProbe {
    fn ok(&self) -> bool {
        self.failed.is_empty()
    }
}

fn apply_repo_probe(
    cache: &mut PrStateCache,
    prior: &PrStateCache,
    mut result: RepoGroupProbe,
    now_ms: u64,
) {
    let failed_targets = result
        .targets
        .iter()
        .filter(|target| result.failed.contains(&target.path))
        .cloned()
        .collect::<Vec<_>>();
    result
        .states
        .extend(carry_prior_states(&failed_targets, &prior.states));
    result.branch_ci.extend(carry_prior_branch_ci(
        &failed_targets,
        &prior.branch_ci,
        &prior.branch_ci_sha,
    ));
    result.branch_ci_sha.extend(carry_prior_branch_ci_sha(
        &failed_targets,
        &prior.branch_ci,
        &prior.branch_ci_sha,
    ));
    let ok = result.ok();
    for target in &result.targets {
        let failed = result.failed.contains(&target.path);
        if target.branch_only {
            let row = if !failed && !result.unread_ci.contains(&target.path) {
                BranchRow {
                    pr: result.states.remove(&target.path),
                    ci: result.branch_ci.remove(&target.path),
                    ci_sha: result.branch_heads.remove(&target.path),
                    unread: false,
                }
            } else {
                prior
                    .branches
                    .get(&target.repo_key)
                    .and_then(|rows| rows.get(&target.branch))
                    .cloned()
                    .unwrap_or(BranchRow {
                        unread: true,
                        ..BranchRow::default()
                    })
            };
            cache
                .branches
                .entry(target.repo_key.clone())
                .or_default()
                .insert(target.branch.clone(), row);
            continue;
        }
        cache.states.remove(&target.path);
        cache.branch_ci.remove(&target.path);
        cache.branch_ci_sha.remove(&target.path);
        if let Some(link) = result.states.remove(&target.path) {
            cache.states.insert(target.path.clone(), link);
        }
        if let Some(ci) = result.branch_ci.remove(&target.path) {
            cache.branch_ci.insert(target.path.clone(), ci);
            if let Some(sha) = result.branch_ci_sha.remove(&target.path) {
                cache.branch_ci_sha.insert(target.path.clone(), sha);
            }
        }
        cache.head_seen.insert(
            target.path.clone(),
            target.head_sha.clone().unwrap_or_default(),
        );
        cache
            .path_repos
            .insert(target.path.clone(), target.repo_key.clone());
        // A failed reading keeps the last successful one's stamp only while
        // it still names this target, so continuity spans two real readings.
        if !failed {
            cache
                .target_seen
                .insert(target.path.clone(), target.stamp());
        } else if cache.target_seen.get(&target.path) != Some(&target.stamp()) {
            cache.target_seen.remove(&target.path);
        }
    }
    let repo_key = result.repo_key;
    let prior_probe = prior.repos.get(&repo_key);
    let last_ok_at_ms = if ok {
        Some(now_ms)
    } else {
        prior_probe.and_then(RepoProbe::last_ok_at_ms)
    };
    let failure_reason = (!ok).then(|| result.failure_reason.unwrap_or(ProbeFailureReason::Error));
    cache.repos.insert(
        repo_key.clone(),
        RepoProbe {
            refreshed_at_ms: now_ms,
            ok,
            consecutive_failures: next_consecutive_failures(prior_probe, ok),
            last_ok_at_ms,
            failure_reason,
        },
    );
}

fn branch_is_demanded(
    groups: &BTreeMap<String, RepoGroup>,
    retry: &DiscoveryRetry,
    repo: &str,
    branch: &str,
) -> bool {
    groups.get(repo).is_some_and(|group| {
        group
            .targets
            .iter()
            .any(|target| target.branch_only && target.branch == branch)
    }) || retry
        .rows
        .iter()
        .any(|(row_repo, row_branch)| row_repo == repo && row_branch == branch)
}

fn reconcile_branch_rows(
    cache: &mut PrStateCache,
    groups: &BTreeMap<String, RepoGroup>,
    retry: &DiscoveryRetry,
) {
    cache.branches.retain(|repo, rows| {
        rows.retain(|branch, _| branch_is_demanded(groups, retry, repo, branch));
        !rows.is_empty()
    });
}

fn probe_repo_group(
    repo_key: &str,
    group: &RepoGroup,
    prior: &BTreeMap<String, PrLink>,
) -> RepoGroupProbe {
    match group.forge_cli {
        ForgeCli::Gh => probe_github_repo_group(repo_key, group, prior),
        ForgeCli::Gt => probe_gt_repo_group(repo_key, group, prior),
    }
}

#[derive(Debug)]
struct GhQueryPlan {
    include_open: bool,
    query: String,
    pr_targets: Vec<usize>,
    oids: Vec<String>,
}

fn plan_github_queries(group: &RepoGroup) -> Vec<GhQueryPlan> {
    let pr_targets = group
        .targets
        .iter()
        .enumerate()
        .filter_map(|(index, target)| (!target.trunk).then_some(index))
        .collect::<Vec<_>>();
    let mut seen_oids = BTreeSet::new();
    let oids = group
        .targets
        .iter()
        .filter_map(|target| target.head_sha.as_ref())
        .filter(|oid| seen_oids.insert((*oid).clone()))
        .cloned()
        .collect::<Vec<_>>();
    let repo_slug = group.repo_slug.as_deref().unwrap_or_default();
    let mut plans = Vec::new();
    let mut pr_offset = 0;
    let mut oid_offset = 0;
    while pr_offset < pr_targets.len() || oid_offset < oids.len() {
        let include_open = plans.is_empty() && !pr_targets.is_empty();
        let alias_capacity = GH_BULK_MAX_ALIASES - usize::from(include_open);
        let mut pr_end = pr_offset;
        let mut oid_capacity = alias_capacity;
        while let Some(index) = pr_targets.get(pr_end) {
            let cost = 2 + usize::from(group.targets[*index].branch_only);
            if cost > oid_capacity {
                break;
            }
            oid_capacity -= cost;
            pr_end += 1;
        }
        let plan_pr_targets = pr_targets[pr_offset..pr_end].to_vec();
        let oid_end = (oid_offset + oid_capacity).min(oids.len());
        let plan_oids = oids[oid_offset..oid_end].to_vec();
        let branches = plan_pr_targets
            .iter()
            .map(|index| group.targets[*index].branch.as_str())
            .collect::<Vec<_>>();
        let oid_refs = plan_oids.iter().map(String::as_str).collect::<Vec<_>>();
        let refs = plan_pr_targets
            .iter()
            .enumerate()
            .filter_map(|(alias, index)| group.targets[*index].branch_only.then_some(alias))
            .collect::<Vec<_>>();
        plans.push(GhQueryPlan {
            include_open,
            query: forge::github_bulk_query(include_open, repo_slug, &branches, &oid_refs, &refs),
            pr_targets: plan_pr_targets,
            oids: plan_oids,
        });
        pr_offset = pr_end;
        oid_offset = oid_end;
    }
    if plans.is_empty() {
        plans.push(GhQueryPlan {
            include_open: false,
            query: forge::github_bulk_query(false, repo_slug, &[], &[], &[]),
            pr_targets: Vec::new(),
            oids: Vec::new(),
        });
    }
    plans
}

fn probe_github_repo_group(
    repo_key: &str,
    group: &RepoGroup,
    prior: &BTreeMap<String, PrLink>,
) -> RepoGroupProbe {
    probe_github_repo_group_with(repo_key, group, prior, |worktree, args| {
        let mut command = crate::child_process::command("gh");
        command.current_dir(worktree).args(args);
        crate::proc::run_bounded_output(&mut command, PR_STATE_COMMAND_TIMEOUT)
    })
}

fn probe_github_repo_group_with(
    repo_key: &str,
    group: &RepoGroup,
    prior: &BTreeMap<String, PrLink>,
    mut command: impl FnMut(&Path, &[&str]) -> std::io::Result<crate::proc::BoundedOutput>,
) -> RepoGroupProbe {
    if group.repo_slug.is_none() {
        return failed_repo_group_probe(repo_key, group, ProbeFailureReason::Error);
    }
    let plans = plan_github_queries(group);
    let mut batches = Vec::with_capacity(plans.len());
    for plan in plans {
        let query_arg = format!("query={}", plan.query);
        // gh exits nonzero for partial GraphQL errors; the parser decides their scope.
        let output = match command(&group.worktree, &["api", "graphql", "-f", &query_arg]) {
            Ok(output) if !output.timed_out => output,
            Ok(_) => return failed_repo_group_probe(repo_key, group, ProbeFailureReason::Error),
            Err(err) => {
                let reason = if err.kind() == std::io::ErrorKind::NotFound {
                    ProbeFailureReason::CliMissing
                } else {
                    ProbeFailureReason::Error
                };
                return failed_repo_group_probe(repo_key, group, reason);
            }
        };
        let response = match forge::parse_github_bulk_response(
            plan.include_open,
            &String::from_utf8_lossy(&output.stdout),
            plan.pr_targets.len(),
            plan.oids.len(),
        ) {
            Ok(response) => response,
            Err(err) => {
                tracing::debug!(error = %err, "github bulk PR/CI parse failed");
                return failed_repo_group_probe(repo_key, group, classify_gh_failure(&output));
            }
        };
        if plan.pr_targets.iter().enumerate().any(|(alias, index)| {
            group.targets[*index].branch_only && !response.refs.contains_key(&alias)
        }) {
            return failed_repo_group_probe(repo_key, group, ProbeFailureReason::Error);
        }
        batches.push((plan, response));
    }
    let (states, branch_ci, branch_ci_sha) = project_github_group(group, &batches, prior);
    let branch_heads = github_branch_heads(group, &batches);
    RepoGroupProbe {
        open: batches.into_iter().find_map(|(_, response)| response.open),
        repo_key: repo_key.to_owned(),
        targets: group.targets.clone(),
        states,
        branch_ci,
        branch_ci_sha,
        branch_heads,
        unread_ci: BTreeSet::new(),
        failed: BTreeSet::new(),
        failure_reason: None,
    }
}

/// The commit each branch-only target's ref CI was read at.
fn github_branch_heads(
    group: &RepoGroup,
    batches: &[(GhQueryPlan, forge::GhBulkResponse)],
) -> BTreeMap<String, String> {
    let mut heads = BTreeMap::new();
    for (plan, response) in batches {
        for (alias_index, target_index) in plan.pr_targets.iter().enumerate() {
            let target = &group.targets[*target_index];
            if let Some(head) = response.ref_heads.get(&alias_index)
                && target.branch_only
            {
                heads.insert(target.path.clone(), head.clone());
            }
        }
    }
    heads
}

fn project_github_group(
    group: &RepoGroup,
    batches: &[(GhQueryPlan, forge::GhBulkResponse)],
    prior: &BTreeMap<String, PrLink>,
) -> (
    BTreeMap<String, PrLink>,
    BTreeMap<String, WorktreeCi>,
    BTreeMap<String, String>,
) {
    let mut prs = BTreeMap::new();
    let mut commits = BTreeMap::new();
    let mut refs = BTreeMap::new();
    for (plan, response) in batches {
        for (alias_index, target_index) in plan.pr_targets.iter().enumerate() {
            if let Some(ci) = response.refs.get(&alias_index).copied().flatten() {
                refs.insert(*target_index, ci);
            }
            if let Some(pr) = response.prs.get(alias_index).and_then(Option::as_ref) {
                prs.insert(*target_index, pr.clone());
            }
        }
        for (alias_index, oid) in plan.oids.iter().enumerate() {
            if let Some(ci) = response.commits.get(alias_index).copied().flatten() {
                commits.insert(oid.clone(), ci);
            }
        }
    }

    let mut states = BTreeMap::new();
    let mut branch_ci = BTreeMap::new();
    let mut branch_ci_sha = BTreeMap::new();
    for (target_index, target) in group.targets.iter().enumerate() {
        if target.branch_only
            && let Some(ci) = refs.get(&target_index)
        {
            branch_ci.insert(target.path.clone(), *ci);
        }
        if !target.trunk
            && let Some(pr) = prs.get(&target_index)
            && (pr.state == WorktreePrState::Open
                || target.accepts_terminal_pr(pr.number, pr.created_at))
        {
            let identity = PrIdentity {
                head_branch: pr.head_branch.clone(),
                cross_repo: pr.cross_repo,
            };
            let link = match pr.state {
                WorktreePrState::Open => {
                    let mut link = target.pr_link(
                        pr.state,
                        pr.number,
                        identity,
                        pr.head_ci,
                        pr.head_ci_sha.clone(),
                        None,
                    );
                    link.open = pr.open.clone();
                    if let Some(facts) = &mut link.open
                        && facts.mergeability.is_none()
                    {
                        facts.mergeability = prior
                            .get(&target.path)
                            .filter(|prior| {
                                target.owns_link(prior) && prior.number == Some(pr.number)
                            })
                            .and_then(|prior| prior.open.as_ref())
                            .and_then(|facts| facts.mergeability.clone());
                    }
                    link
                }
                WorktreePrState::Merged => target.pr_link(
                    pr.state,
                    pr.number,
                    identity,
                    pr.merge_ci.or(pr.head_ci),
                    if pr.merge_ci.is_some() {
                        pr.merge_sha.clone()
                    } else {
                        pr.head_ci_sha.clone()
                    },
                    pr.merge_sha.clone(),
                ),
                WorktreePrState::Closed => {
                    target.pr_link(pr.state, pr.number, identity, None, None, None)
                }
            };
            states.insert(target.path.clone(), link);
            continue;
        }
        if let Some(oid) = target.head_sha.as_deref()
            && let Some(&ci) = commits.get(oid)
        {
            branch_ci.insert(target.path.clone(), ci);
            if !target.branch_only {
                branch_ci_sha.insert(target.path.clone(), oid.to_owned());
            }
        }
    }
    (states, branch_ci, branch_ci_sha)
}

fn classify_gh_failure(output: &crate::proc::BoundedOutput) -> ProbeFailureReason {
    if output.status.code() == Some(4)
        || String::from_utf8_lossy(&output.stderr).contains("(HTTP 401)")
    {
        ProbeFailureReason::Auth
    } else {
        ProbeFailureReason::Error
    }
}

fn failed_repo_group_probe(
    repo_key: &str,
    group: &RepoGroup,
    reason: ProbeFailureReason,
) -> RepoGroupProbe {
    RepoGroupProbe {
        open: None,
        repo_key: repo_key.to_owned(),
        targets: group.targets.clone(),
        states: BTreeMap::new(),
        branch_ci: BTreeMap::new(),
        branch_ci_sha: BTreeMap::new(),
        branch_heads: BTreeMap::new(),
        unread_ci: BTreeSet::new(),
        failed: group
            .targets
            .iter()
            .map(|target| target.path.clone())
            .collect(),
        failure_reason: Some(reason),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GtCommandErr {
    NotFound,
    Failed(ProbeFailureReason),
}

impl GtCommandErr {
    fn reason(self) -> ProbeFailureReason {
        match self {
            Self::NotFound => ProbeFailureReason::Error,
            Self::Failed(reason) => reason,
        }
    }
}

fn merge_failure_reason(
    current: Option<ProbeFailureReason>,
    next: ProbeFailureReason,
) -> Option<ProbeFailureReason> {
    let rank = |reason| match reason {
        ProbeFailureReason::Error => 0,
        ProbeFailureReason::Auth => 1,
        ProbeFailureReason::CliMissing => 2,
    };
    Some(match current {
        Some(current) if rank(current) >= rank(next) => current,
        _ => next,
    })
}

fn probe_gt_repo_group(
    repo_key: &str,
    group: &RepoGroup,
    prior: &BTreeMap<String, PrLink>,
) -> RepoGroupProbe {
    probe_gt_repo_group_with(repo_key, group, prior, run_gt_command)
}

fn probe_gt_repo_group_with(
    repo_key: &str,
    group: &RepoGroup,
    prior: &BTreeMap<String, PrLink>,
    mut command: impl FnMut(&Path, &str, &[&str]) -> Result<String, GtCommandErr>,
) -> RepoGroupProbe {
    let (open_map, open) = match query_open_gt_prs(group, &mut command) {
        Ok(result) => result,
        Err(reason) => return failed_repo_group_probe(repo_key, group, reason),
    };
    let assigned = assign_states(&group.targets, &open_map, &open, prior);
    let all_states = if assigned
        .transitions
        .iter()
        .any(|(target, _)| target.branch_only)
    {
        let args = forge::gt_pr_list_args("all", &group.origin_url);
        let output = match command(&group.worktree, "gt", &args) {
            Ok(output) => output,
            Err(err) => return failed_repo_group_probe(repo_key, group, err.reason()),
        };
        Some(output)
    } else {
        None
    };
    let mut states = assigned.states;
    let mut failed = BTreeSet::new();
    let mut unread_ci = BTreeSet::new();
    let mut failure_reason = None;
    for (target, number) in assigned.transitions {
        let result = probe_gt(
            &target,
            number,
            all_states.as_deref().filter(|_| target.branch_only),
            &mut command,
        );
        if !result.ok {
            failed.insert(target.path.clone());
            failure_reason = merge_failure_reason(
                failure_reason,
                result.failure_reason.unwrap_or(ProbeFailureReason::Error),
            );
            continue;
        }
        if result.unread_ci {
            unread_ci.insert(target.path.clone());
            continue;
        }
        if let Some(state) = result.state {
            states.insert(target.path.clone(), state);
        }
    }
    let mut branch_ci = BTreeMap::new();
    let mut branch_ci_sha = BTreeMap::new();
    let mut branch_heads = BTreeMap::new();
    if let Some(repo_slug) = group.repo_slug.as_deref() {
        for target in &group.targets {
            if failed.contains(&target.path) || unread_ci.contains(&target.path) {
                continue;
            }
            if let Some(state) = states.get(&target.path).map(|link| link.state) {
                if state == WorktreePrState::Open {
                    match probe_gt_ci_with(
                        &group.worktree,
                        repo_slug,
                        &group.origin_url,
                        &target.branch,
                        &mut command,
                    ) {
                        Ok((ci, ci_sha)) => {
                            if let Some(link) = states.get_mut(&target.path) {
                                link.ci = ci;
                                link.ci_sha = ci_sha;
                            }
                        }
                        Err(_) if target.branch_only => {
                            unread_ci.insert(target.path.clone());
                        }
                        Err(reason) => {
                            states.remove(&target.path);
                            failed.insert(target.path.clone());
                            failure_reason = merge_failure_reason(failure_reason, reason);
                            continue;
                        }
                    }
                }
                if !target.branch_only || state == WorktreePrState::Open {
                    continue;
                }
            }
            let head = if target.branch_only {
                Some(target.branch.as_str())
            } else {
                target.head_sha.as_deref()
            };
            let Some(head) = head else { continue };
            match probe_gt_ci_with(
                &group.worktree,
                repo_slug,
                &group.origin_url,
                head,
                &mut command,
            ) {
                Ok((ci, sha)) => {
                    if let Some(ci) = ci {
                        branch_ci.insert(target.path.clone(), ci);
                        if !target.branch_only
                            && let Some(sha) = sha.as_ref()
                        {
                            branch_ci_sha.insert(target.path.clone(), sha.clone());
                        }
                    }
                    if let Some(sha) = sha.filter(|_| target.branch_only) {
                        branch_heads.insert(target.path.clone(), sha);
                    }
                }
                Err(_) if target.branch_only => {
                    unread_ci.insert(target.path.clone());
                }
                Err(reason) => {
                    failed.insert(target.path.clone());
                    failure_reason = merge_failure_reason(failure_reason, reason);
                }
            }
        }
    }
    let failure_reason =
        failure_reason.or_else(|| (!failed.is_empty()).then_some(ProbeFailureReason::Error));
    RepoGroupProbe {
        repo_key: repo_key.to_owned(),
        targets: group.targets.clone(),
        states,
        branch_ci,
        branch_ci_sha,
        branch_heads,
        unread_ci,
        failed,
        failure_reason,
        open: Some(open),
    }
}

fn attach_stacks(result: &mut RepoGroupProbe) {
    let Some(open) = result.open.as_deref() else {
        return;
    };
    for target in &result.targets {
        let Some(link) = result.states.get_mut(&target.path) else {
            continue;
        };
        let trunk = target.trunk_ref.as_deref();
        link.stack = match (link.state, link.number) {
            (WorktreePrState::Open, Some(number)) => forge::pr_stack(
                number,
                open,
                |branch| is_trunk_branch(branch, trunk),
                PR_STACK_DEPTH,
            ),
            _ => Default::default(),
        };
        for pr in link
            .stack
            .below
            .iter_mut()
            .chain(link.stack.above.iter_mut().flatten())
        {
            pr.url = target.remote.pr_web_url(pr.number);
        }
    }
}

fn carry_prior_states(
    targets: &[Target],
    prior: &BTreeMap<String, PrLink>,
) -> BTreeMap<String, PrLink> {
    targets
        .iter()
        .filter(|target| !target.trunk)
        .filter_map(|target| {
            prior
                .get(&target.path)
                .filter(|link| target.owns_link(link))
                .cloned()
                .map(|link| (target.path.clone(), link))
        })
        .collect()
}

fn carried_branch_ci_matches_head(target: &Target, prior_sha: &BTreeMap<String, String>) -> bool {
    prior_sha
        .get(&target.path)
        .is_none_or(|carried| target.head_sha.as_deref() == Some(carried.as_str()))
}

fn carry_prior_branch_ci(
    targets: &[Target],
    prior: &BTreeMap<String, WorktreeCi>,
    prior_sha: &BTreeMap<String, String>,
) -> BTreeMap<String, WorktreeCi> {
    targets
        .iter()
        .filter(|target| !target.branch_only && carried_branch_ci_matches_head(target, prior_sha))
        .filter_map(|target| {
            prior
                .get(&target.path)
                .copied()
                .map(|ci| (target.path.clone(), ci))
        })
        .collect()
}

fn carry_prior_branch_ci_sha(
    targets: &[Target],
    prior_ci: &BTreeMap<String, WorktreeCi>,
    prior_sha: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    targets
        .iter()
        .filter(|target| {
            !target.branch_only
                && prior_ci.contains_key(&target.path)
                && carried_branch_ci_matches_head(target, prior_sha)
        })
        .filter_map(|target| {
            prior_sha
                .get(&target.path)
                .cloned()
                .map(|sha| (target.path.clone(), sha))
        })
        .collect()
}

fn query_open_gt_prs(
    group: &RepoGroup,
    command: &mut impl FnMut(&Path, &str, &[&str]) -> Result<String, GtCommandErr>,
) -> Result<(BTreeMap<String, forge::PrCandidate>, Vec<forge::OpenPr>), ProbeFailureReason> {
    let args = forge::gt_pr_list_args("open", &group.origin_url);
    let output = command(&group.worktree, "gt", &args).map_err(GtCommandErr::reason)?;
    let links = forge::parse_gt_pr_list_links(&output, group.repo_slug.as_deref())
        .inspect_err(|err| tracing::debug!(error = %err, "forge PR open-set parse failed"))
        .map_err(|_| ProbeFailureReason::Error)?;
    let open = match group.repo_slug.as_deref() {
        Some(slug) => {
            forge::parse_gt_open_prs(&output, slug).map_err(|_| ProbeFailureReason::Error)?
        }
        None => Vec::new(),
    };
    Ok((links, open))
}

struct ProbeState {
    state: Option<PrLink>,
    ok: bool,
    unread_ci: bool,
    failure_reason: Option<ProbeFailureReason>,
}

impl ProbeState {
    fn ok(state: Option<PrLink>) -> Self {
        Self {
            state,
            ok: true,
            unread_ci: false,
            failure_reason: None,
        }
    }

    fn unread_ci() -> Self {
        Self {
            state: None,
            ok: true,
            unread_ci: true,
            failure_reason: None,
        }
    }

    fn failed(reason: ProbeFailureReason) -> Self {
        Self {
            state: None,
            ok: false,
            unread_ci: false,
            failure_reason: Some(reason),
        }
    }
}

enum GtDetail {
    Resolved(Box<ProbeState>),
    NotFound,
}

impl GtDetail {
    fn resolved(state: ProbeState) -> Self {
        Self::Resolved(Box::new(state))
    }
}

fn probe_gt(
    target: &Target,
    prior_number: Option<u64>,
    shared_list: Option<&str>,
    command: &mut impl FnMut(&Path, &str, &[&str]) -> Result<String, GtCommandErr>,
) -> ProbeState {
    let repo = target.repo_slug.as_deref();
    if let Some(number) = prior_number
        && let Some(repo) = repo
    {
        match probe_gt_detail_with(target, repo, number, &mut *command) {
            GtDetail::Resolved(state) => return *state,
            GtDetail::NotFound => {}
        }
    }
    let origin_url = target.remote.origin_url();
    let list_args = forge::gt_pr_list_args("all", &origin_url);
    let output = match shared_list {
        Some(output) => Ok(output.to_owned()),
        None => command(&target.worktree, "gt", &list_args),
    };
    let output = match output {
        Ok(output) => output,
        Err(err) => return ProbeState::failed(err.reason()),
    };
    probe_gt_list_with(target, &output, |target, repo, number| {
        probe_gt_detail_with(target, repo, number, &mut *command)
    })
}

fn probe_gt_list_with(
    target: &Target,
    output: &str,
    detail: impl FnOnce(&Target, &str, u64) -> GtDetail,
) -> ProbeState {
    let candidate =
        match forge::parse_gt_pr_list_json(output, &target.branch, target.repo_slug.as_deref()) {
            Ok(candidate) => candidate,
            Err(err) => {
                tracing::debug!(error = %err, "gitea PR state parse failed");
                return ProbeState::failed(ProbeFailureReason::Error);
            }
        };
    let Some(candidate) = candidate else {
        return ProbeState::ok(None);
    };
    // The API detail object is canonical for merge state, merge SHA, and CI.
    if matches!(
        candidate.state,
        WorktreePrState::Closed | WorktreePrState::Merged
    ) && let Some(repo) = target.repo_slug.as_deref()
    {
        return match detail(target, repo, candidate.number) {
            GtDetail::Resolved(state) => *state,
            GtDetail::NotFound => ProbeState::failed(ProbeFailureReason::Error),
        };
    }
    if candidate.state != WorktreePrState::Open
        && !target.accepts_terminal_pr(candidate.number, candidate.created_at)
    {
        return ProbeState::ok(None);
    }
    ProbeState::ok(Some(target.pr_link(
        candidate.state,
        candidate.number,
        PrIdentity {
            head_branch: candidate.head_branch,
            cross_repo: candidate.cross_repo,
        },
        None,
        None,
        None,
    )))
}

fn probe_gt_detail_with(
    target: &Target,
    repo: &str,
    number: u64,
    mut command: impl FnMut(&Path, &str, &[&str]) -> Result<String, GtCommandErr>,
) -> GtDetail {
    let worktree = &target.worktree;
    let origin_url = target.remote.origin_url();
    let endpoint = format!("repos/{repo}/pulls/{number}");
    let args = forge::gt_api_args(&endpoint, &origin_url);
    let output = match command(worktree, "gt", &args) {
        Ok(output) => output,
        Err(GtCommandErr::NotFound) => return GtDetail::NotFound,
        Err(GtCommandErr::Failed(reason)) => return GtDetail::resolved(ProbeState::failed(reason)),
    };
    let Ok(detail) = forge::parse_gt_pr_detail_json(&output, Some(repo)) else {
        return GtDetail::resolved(ProbeState::failed(ProbeFailureReason::Error));
    };
    let Some(state) = detail.state else {
        return GtDetail::resolved(ProbeState::failed(ProbeFailureReason::Error));
    };
    if state != WorktreePrState::Open && !target.accepts_terminal_pr(number, detail.created_at) {
        return GtDetail::resolved(ProbeState::ok(None));
    }
    let merge_sha = (state == WorktreePrState::Merged)
        .then(|| {
            detail
                .merged_sha
                .clone()
                .or_else(|| detail.head_sha.clone())
        })
        .flatten();
    let (ci, ci_sha) = if state == WorktreePrState::Merged {
        match probe_gt_merged_ci(
            worktree,
            repo,
            &origin_url,
            detail.merged_sha.as_deref(),
            detail.head_sha.as_deref(),
            &mut command,
        ) {
            Ok(result) => result,
            Err(_) if target.branch_only => return GtDetail::resolved(ProbeState::unread_ci()),
            Err(reason) => return GtDetail::resolved(ProbeState::failed(reason)),
        }
    } else {
        (None, None)
    };
    GtDetail::resolved(ProbeState::ok(Some(target.pr_link(
        state,
        number,
        PrIdentity {
            head_branch: detail.head_branch,
            cross_repo: detail.cross_repo,
        },
        ci,
        ci_sha,
        merge_sha,
    ))))
}

fn probe_gt_merged_ci(
    worktree: &Path,
    repo: &str,
    origin_url: &str,
    merged_sha: Option<&str>,
    head_sha: Option<&str>,
    command: &mut impl FnMut(&Path, &str, &[&str]) -> Result<String, GtCommandErr>,
) -> Result<(Option<WorktreeCi>, Option<String>), ProbeFailureReason> {
    for sha in [
        merged_sha,
        head_sha.filter(|head| merged_sha != Some(*head)),
    ]
    .into_iter()
    .flatten()
    {
        match probe_gt_ci_with(worktree, repo, origin_url, sha, command) {
            Ok((Some(ci), ci_sha)) => return Ok((Some(ci), ci_sha)),
            Ok((None, _)) => {}
            Err(reason) => return Err(reason),
        }
    }
    Ok((None, None))
}

fn probe_gt_ci_with(
    worktree: &Path,
    repo_slug: &str,
    repo_url: &str,
    branch: &str,
    command: &mut impl FnMut(&Path, &str, &[&str]) -> Result<String, GtCommandErr>,
) -> Result<(Option<WorktreeCi>, Option<String>), ProbeFailureReason> {
    let endpoint = forge::gt_commit_status_endpoint(repo_slug, branch);
    let args = forge::gt_api_args(&endpoint, repo_url);
    let output = match command(worktree, "gt", &args) {
        Ok(output) => output,
        Err(GtCommandErr::NotFound) => return Ok((None, None)),
        Err(GtCommandErr::Failed(reason)) => return Err(reason),
    };
    forge::parse_gt_combined_status(&output).map_err(|err| {
        tracing::debug!(error = %err, "gitea combined commit-status parse failed");
        ProbeFailureReason::Error
    })
}

fn run_gt_command(worktree: &Path, program: &str, args: &[&str]) -> Result<String, GtCommandErr> {
    let mut command = crate::child_process::command(program);
    command
        .current_dir(worktree)
        .env("GITEA_CLI_ERROR_FORMAT", "json")
        .args(args);
    classify_gt_output(crate::proc::run_bounded_output(
        &mut command,
        PR_STATE_COMMAND_TIMEOUT,
    ))
}

fn classify_gt_output(
    result: std::io::Result<crate::proc::BoundedOutput>,
) -> Result<String, GtCommandErr> {
    let output = match result {
        Ok(output) => output,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(GtCommandErr::Failed(ProbeFailureReason::CliMissing));
        }
        Err(_) => return Err(GtCommandErr::Failed(ProbeFailureReason::Error)),
    };
    if output.timed_out {
        return Err(GtCommandErr::Failed(ProbeFailureReason::Error));
    }
    if !output.status.success() {
        if matches!(output.status.code(), Some(2 | 4)) {
            return Err(GtCommandErr::Failed(ProbeFailureReason::Auth));
        }
        if forge::parse_gt_error_status(&String::from_utf8_lossy(&output.stderr)) == Some(404) {
            return Err(GtCommandErr::NotFound);
        }
        return Err(GtCommandErr::Failed(ProbeFailureReason::Error));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn write_pr_state_cache(
    path: &Path,
    cache: &PrStateCache,
) -> std::result::Result<(), crate::disk::atomic::AtomicErr> {
    crate::disk::atomic::write_temp_then_rename_cache(path, cache).inspect_err(|err| {
        tracing::warn!(
            path = %path.display(),
            tags.operation = "cache.pr_state_write",
            error = err as &dyn std::error::Error,
            "sidebar PR-state cache write failed",
        );
    })
}

fn emit_transitions(
    runtime: &RuntimePaths,
    project_root: &Path,
    signals: Vec<(&'static str, serde_json::Map<String, serde_json::Value>)>,
) {
    for (name, payload) in signals {
        let args = transition_argv(project_root, name, &payload);
        if let Err(err) =
            crate::child_process::spawn_detached_rimz(runtime, args, "forge-signal-emit")
        {
            tracing::debug!(
                signal = %name,
                workspace = %runtime.workspace_id,
                tags.operation = "forge_signal.spawn",
                error = &err as &dyn std::error::Error,
                "sidebar: failed to spawn forge signal emitter",
            );
        }
    }
}

fn transition_argv(
    project_root: &Path,
    name: &str,
    payload: &serde_json::Map<String, serde_json::Value>,
) -> Vec<OsString> {
    let payload = serde_json::to_string(payload)
        .expect("forge signal payload contains only serializable JSON values");
    vec![
        "--root".into(),
        project_root.as_os_str().to_owned(),
        "events".into(),
        "emit".into(),
        name.into(),
        "--source".into(),
        "forge".into(),
        "--json".into(),
        payload.into(),
    ]
}

#[cfg(test)]
mod tests;
