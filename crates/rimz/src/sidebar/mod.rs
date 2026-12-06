//! Sidebar process liveness and presence-ingestion helpers.
//!
//! The sidebar heartbeat remains a latency hint. A stale, unreadable, or
//! protocol-mismatched heartbeat never blocks a fresh launch.
//! One room host owns the data plane and paints every subscribed pane.
//!
pub mod agent_projection;
mod attention;
pub(crate) mod body_filter;
pub mod cache;
pub mod consumer;
pub(crate) mod engine;
pub mod enrich;
pub mod event_store;
pub mod frame;
pub mod fuse;
pub mod marks;
pub mod meter;
pub mod notify;
pub mod observe;
pub mod presence;
pub mod produce;
pub mod read_marks;
pub mod refresh;
#[cfg(feature = "testkit")]
pub mod scenario;
pub mod stall;
#[cfg(test)]
pub(crate) mod test_support;
pub mod timing;
pub mod unread;

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;
use std::time::Duration;

use tracing::debug;

use crate::disk::paths::RuntimePaths;
use crate::disk::single_flight::{self, Coalesced};
use crate::ids::{MuxName, PaneId, SidebarInstanceId};
use crate::mux::{
    DaemonView, MuxBackend, ReconcileScope, SidebarLiveness, SidebarLivenessSource,
    SidebarPaneOptions, SidebarRecovery,
};
use crate::wakeup::heartbeat::{
    SIDEBAR_HEARTBEAT_TTL, SidebarHeartbeat, SidebarSize, fresh_sidebar_heartbeats,
    read_current_heartbeats,
};

/// Launch-lock poll cadence: the producer holds the election lock while the
/// daemon it spawned starts and publishes its first heartbeat, and a peer queued
/// behind it polls this long before giving up to the runtime reconciliation. Longer
/// than the diff-stats window because production here is an async process spawn,
/// not a synchronous git fork. `25ms × 60 ≈ 1.5s`.
const LAUNCH_WAIT_STEP: Duration = Duration::from_millis(25);
const LAUNCH_WAIT_STEPS: u32 = 60;

/// One live renderer of this workspace.
#[cfg(feature = "testkit")]
pub struct LiveSidebar {
    pub heartbeat: SidebarHeartbeat,
}

/// Discover this workspace's live renderers in instance-id order.
#[cfg(feature = "testkit")]
pub fn live_sidebars(runtime: &RuntimePaths) -> Vec<LiveSidebar> {
    let mut heartbeats: Vec<_> = fresh_sidebar_heartbeats(runtime)
        .into_iter()
        .filter(|heartbeat| heartbeat.workspace_id == runtime.workspace_id)
        .collect();
    heartbeats.sort_by(|left, right| left.instance_id.as_str().cmp(right.instance_id.as_str()));
    heartbeats
        .into_iter()
        .map(|heartbeat| LiveSidebar { heartbeat })
        .collect()
}

/// The pane size a live renderer in `session` reports, so a frame drawn outside
/// the room matches the sidebar on screen. Every renderer converges on one
/// room-wide width target, so the most recent beat speaks for the session.
pub fn live_sidebar_size(runtime: &RuntimePaths, session: &str) -> Option<SidebarSize> {
    read_current_heartbeats(&runtime.heartbeat_dir)
        .ok()?
        .into_iter()
        .filter(|(_, heartbeat)| {
            heartbeat.workspace_id == runtime.workspace_id && heartbeat.session_name == session
        })
        .filter_map(|(path, heartbeat)| {
            let size = heartbeat.size?;
            let modified = fs::metadata(path).ok()?.modified().ok()?;
            modified
                .elapsed()
                .map_or(true, |age| age <= SIDEBAR_HEARTBEAT_TTL)
                .then_some((modified, size))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, size)| size)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarLaunchOutcome {
    SkippedFresh,
    /// An existing session's pass added no sidebar: every occupied view already
    /// had one, or another pass held the session's reconcile lock.
    Unchanged,
    Opened,
    Failed,
}

trait SidebarMux {
    fn name(&self) -> MuxName;
    fn open_sidebar(
        &self,
        opts: &SidebarPaneOptions,
        background_views: &[DaemonView],
    ) -> crate::mux::Result<()>;
    fn reconcile_sidebars(
        &self,
        opts: &SidebarPaneOptions,
        live: &dyn SidebarLivenessSource,
        scope: ReconcileScope,
    ) -> crate::mux::Result<SidebarRecovery>;
    fn close_duplicate_sidebars(
        &self,
        session_name: &str,
        workspace_id: &crate::ids::WorkspaceId,
        live: &dyn SidebarLivenessSource,
    ) -> crate::mux::Result<SidebarRecovery>;
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SidebarReconcileErr {
    #[error(transparent)]
    Lock(#[from] crate::disk::lock::LockErr),
    #[error("cannot read sidebar build at {path}: {source}")]
    Build {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Mux(#[from] crate::mux::MuxErr),
}

impl<T: MuxBackend + ?Sized> SidebarMux for T {
    fn name(&self) -> MuxName {
        MuxBackend::name(self)
    }

    fn open_sidebar(
        &self,
        opts: &SidebarPaneOptions,
        background_views: &[DaemonView],
    ) -> crate::mux::Result<()> {
        MuxBackend::open_sidebar(self, opts, background_views)
    }

    fn reconcile_sidebars(
        &self,
        opts: &SidebarPaneOptions,
        live: &dyn SidebarLivenessSource,
        scope: ReconcileScope,
    ) -> crate::mux::Result<SidebarRecovery> {
        MuxBackend::reconcile_sidebars(self, opts, live, scope)
    }

    fn close_duplicate_sidebars(
        &self,
        session_name: &str,
        workspace_id: &crate::ids::WorkspaceId,
        live: &dyn SidebarLivenessSource,
    ) -> crate::mux::Result<SidebarRecovery> {
        MuxBackend::close_duplicate_sidebars(self, session_name, workspace_id, live)
    }
}

/// A live sidebar serving one session from a different RimZ build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionBuildDrift {
    /// Distinct semantic versions reported by foreign-build writers, sorted.
    /// Empty means those renderers predate the heartbeat version field.
    pub versions: Vec<String>,
}

/// Return build drift for the live sidebars serving `(mux, session_name)`.
///
/// A missing build id on either this process or a heartbeat is inconclusive
/// and does not create drift.
pub fn session_build_drift(
    rt: &RuntimePaths,
    mux: MuxName,
    session_name: &str,
) -> Option<SessionBuildDrift> {
    let own_build = crate::build_id::current()?;
    let heartbeats = fresh_sidebar_heartbeats(rt);
    session_build_drift_from(
        heartbeats
            .iter()
            .filter(|heartbeat| heartbeat.mux == mux && heartbeat.session_name == session_name)
            .map(|heartbeat| (heartbeat.build.as_deref(), heartbeat.version.as_deref())),
        own_build,
    )
}

fn session_build_drift_from<'a>(
    writers: impl IntoIterator<Item = (Option<&'a str>, Option<&'a str>)>,
    own_build: &str,
) -> Option<SessionBuildDrift> {
    let mut has_foreign = false;
    let mut versions = BTreeSet::new();
    for (build, version) in writers {
        if build.is_some_and(|build| build != own_build) {
            has_foreign = true;
            versions.extend(version.map(str::to_owned));
        }
    }
    has_foreign.then(|| SessionBuildDrift {
        versions: versions.into_iter().collect(),
    })
}

fn fresh_sidebar_instances(rt: &RuntimePaths) -> Vec<SidebarInstanceId> {
    fresh_sidebar_heartbeats(rt)
        .into_iter()
        .map(|heartbeat| heartbeat.instance_id)
        .collect()
}

/// Two heartbeat windows of grace for a pane-attributed sidebar process before
/// reconcile may read "no heartbeat yet" as "wedged". Liveness is sampled after
/// the native listing so panes born during mux reads can receive this protection.
pub(crate) const FRESH_PANE_GRACE: Duration = SIDEBAR_HEARTBEAT_TTL.saturating_mul(2);

/// The live sidebars for one mux session and executable generation: every pane
/// a fresh, current-protocol heartbeat for `build` claims, plus whether any
/// matching heartbeat is unlocated (no pane id). Attach folds this into the
/// reconcile planner so an older generation is replaced
/// add-before-close instead of protected as healthy.
fn sidebar_liveness(
    rt: &RuntimePaths,
    build: &str,
    mux: MuxName,
    session_name: &str,
) -> SidebarLiveness {
    let mut live = SidebarLiveness::default();
    for heartbeat in fresh_sidebar_heartbeats(rt)
        .into_iter()
        .filter(|heartbeat| {
            heartbeat.build.as_deref() == Some(build)
                && heartbeat.mux == mux
                && heartbeat.session_name == session_name
        })
    {
        match heartbeat.pane_id {
            Some(pane) => {
                live.claimed_panes.insert(pane);
            }
            None => live.has_unlocated = true,
        }
    }
    live
}

/// Pane-attributed sidebar processes still inside the first-heartbeat grace.
/// Repair keeps these panes tentatively so an attach cannot replace a worker
/// that has mounted but not published yet.
pub(crate) fn young_sidebar_panes(
    mux: MuxName,
    workspace_id: &str,
    session_name: &str,
    now: jiff::Timestamp,
) -> HashSet<PaneId> {
    crate::proc::list_processes()
        .iter()
        .filter(|proc| {
            crate::mux::recovery::is_sidebar_serve(&proc.cmdline, workspace_id, session_name)
        })
        .filter(|proc| {
            crate::proc::process_start(proc.pid)
                .is_some_and(|start| born_recently(start, now, FRESH_PANE_GRACE))
        })
        .filter_map(|proc| crate::mux::recovery::attributed_pane(proc.pid, mux))
        .collect()
}

pub(crate) fn born_recently(start: jiff::Timestamp, now: jiff::Timestamp, grace: Duration) -> bool {
    let grace = i64::try_from(grace.as_secs()).unwrap_or(0);
    now.as_second().saturating_sub(start.as_second()) <= grace
}

pub fn fresh_sidebar_present(rt: &RuntimePaths) -> bool {
    !fresh_sidebar_instances(rt).is_empty()
}

/// Purge sidebar heartbeats at a session rebirth boundary. Call only while the
/// workspace's mux session is provably absent: heartbeats are incarnation-scoped
/// liveness claims and must not outlive their session into a rebirth.
pub(crate) fn purge_rebirth_heartbeats(rt: &RuntimePaths) {
    let entries = match fs::read_dir(&rt.heartbeat_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            debug!(
                path = %rt.heartbeat_dir.display(),
                error = %err,
                "sidebar rebirth heartbeat purge skipped; heartbeat dir unreadable"
            );
            return;
        }
    };

    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                debug!(
                    path = %rt.heartbeat_dir.display(),
                    error = %err,
                    "sidebar rebirth heartbeat purge skipped unreadable entry"
                );
                continue;
            }
        };
        let path = entry.path();
        if SidebarHeartbeat::is_heartbeat_file(&path) {
            remove_rebirth_heartbeat(&path);
        }
    }
}

/// Launch the workspace sidebar daemon if no fresh one is present. A session
/// being born coalesces concurrent attaches through the single-flight
/// election; an existing session only adds a sidebar to each occupied view
/// that has none, under its reconcile lock. `background_views` is forwarded
/// to a session (re)birth so `rimz start` can place leading views before the
/// birth tabs and trailing views after them in Zellij's birth layout; every
/// other caller passes `&[]`.
pub fn launch_sidebar_if_needed(
    backend: &dyn MuxBackend,
    runtime: &RuntimePaths,
    opts: &SidebarPaneOptions,
    background_views: &[DaemonView],
) -> SidebarLaunchOutcome {
    launch_sidebar(backend, runtime, opts, background_views)
}

fn launch_sidebar<B: SidebarMux + ?Sized>(
    backend: &B,
    runtime: &RuntimePaths,
    opts: &SidebarPaneOptions,
    background_views: &[DaemonView],
) -> SidebarLaunchOutcome {
    crate::harness::auto_gc::sweep_runtime_claims(runtime);
    // Fast path before contending — `single_flight`'s contract is that the
    // caller has already missed a fresh read by the time it elects.
    if fresh_sidebar_present(runtime) {
        ensure_session_view(backend, opts);
        return SidebarLaunchOutcome::SkippedFresh;
    }
    // A heartbeat read before birth's work can go stale before this point, so
    // an existing session's views are read again under the reconcile lock and
    // only a view with no sidebar gains one. A second pass sees the first's
    // pane in its own listing, so these launches need no election.
    if !opts.pristine_birth {
        return add_missing_sidebars(backend, runtime, opts, background_views);
    }
    // Serialize check-then-launch through the shared single-flight election so
    // two concurrent births of one session can't both spawn a daemon. A peer
    // that finds a fresh heartbeat while polling skips; the winner holds the
    // lock until its daemon publishes one. No lock dir or a wedged producer
    // falls to a local launch.
    let lock_path = runtime.lock_path("sidebar-launch.lock");
    let _guard =
        match single_flight::coalesce(&lock_path, LAUNCH_WAIT_STEP, LAUNCH_WAIT_STEPS, || {
            fresh_sidebar_present(runtime).then_some(())
        }) {
            Coalesced::Shared(()) => {
                ensure_session_view(backend, opts);
                return SidebarLaunchOutcome::SkippedFresh;
            }
            Coalesced::Produce(guard) => Some(guard),
            Coalesced::ProduceLocal => None,
        };
    open_sidebar(backend, runtime, opts, background_views)
}

/// Add a sidebar to each occupied view of an existing session that has none.
/// Only a deferred add (a detached Zellij room) falls back to
/// [`MuxBackend::open_sidebar`]; a failed pass never does, since that would
/// split blindly beside a sidebar the pass could not list.
fn add_missing_sidebars<B: SidebarMux + ?Sized>(
    backend: &B,
    runtime: &RuntimePaths,
    opts: &SidebarPaneOptions,
    background_views: &[DaemonView],
) -> SidebarLaunchOutcome {
    match reconcile_session(
        backend,
        opts,
        ReconcileScope::AddMissing,
        Duration::from_secs(2),
        || {
            crate::diag::DiagSink::for_workspace(
                opts.workspace_id.clone(),
                &opts.session_name,
                None,
            )
        },
    ) {
        Ok(Some(report)) if report.deferred_adds > 0 => {
            open_sidebar(backend, runtime, opts, background_views)
        }
        Ok(Some(report)) if report.recovered > 0 => SidebarLaunchOutcome::Opened,
        Ok(Some(_)) => SidebarLaunchOutcome::Unchanged,
        Ok(None) => {
            log_reconcile_skipped(backend, opts);
            SidebarLaunchOutcome::Unchanged
        }
        Err(err) => {
            log_reconcile_error(backend, opts, err);
            SidebarLaunchOutcome::Failed
        }
    }
}

fn open_sidebar<B: SidebarMux + ?Sized>(
    backend: &B,
    runtime: &RuntimePaths,
    opts: &SidebarPaneOptions,
    background_views: &[DaemonView],
) -> SidebarLaunchOutcome {
    match backend.open_sidebar(opts, background_views) {
        Ok(()) => {
            // A birth's caller holds the election lock until the new daemon
            // publishes its heartbeat, so an attach polling behind it skips.
            // This short election wait only coalesces launches; a slow daemon
            // falls to reconciliation. Room birth separately retains its room
            // claim while waiting for its own session's heartbeat.
            wait_for_fresh_sidebar(runtime);
            SidebarLaunchOutcome::Opened
        }
        Err(
            err @ (crate::mux::MuxErr::SocketPathTooLong { .. }
            | crate::mux::MuxErr::SocketPathReportedTooLong { .. }),
        ) => {
            tracing::debug!(
                session = %opts.session_name,
                mux = %backend.name(),
                error = %err,
                "sidebar pane launch hit zellij socket path limit; attach gate reports the fix",
            );
            SidebarLaunchOutcome::Failed
        }
        Err(err) => {
            tracing::warn!(
                session = %opts.session_name,
                mux = %backend.name(),
                error = %err,
                "sidebar pane launch failed; continuing without sidebar",
            );
            SidebarLaunchOutcome::Failed
        }
    }
}

/// Reconcile one session under exclusion, returning `None` when it stays busy.
pub(crate) fn reconcile_session_sidebars(
    backend: &dyn MuxBackend,
    opts: &SidebarPaneOptions,
    wait: Duration,
) -> Result<Option<crate::mux::SidebarRecovery>, SidebarReconcileErr> {
    reconcile_session(backend, opts, ReconcileScope::Full, wait, || {
        crate::diag::DiagSink::for_workspace(opts.workspace_id.clone(), &opts.session_name, None)
    })
}

/// Bare reload's pass: add a sidebar to each occupied view of one session that
/// has none, converging no sidebar it did not add and touching no other view,
/// under exclusion. `None` means another pass held the session's lock past
/// `wait`. A deferred add (a detached Zellij room) stays deferred: this never
/// opens or rebirths a session.
pub(crate) fn mount_missing_sidebars(
    backend: &dyn MuxBackend,
    opts: &SidebarPaneOptions,
    wait: Duration,
) -> Result<Option<crate::mux::SidebarRecovery>, SidebarReconcileErr> {
    mount_missing(backend, opts, wait)
}

fn mount_missing<B: SidebarMux + ?Sized>(
    backend: &B,
    opts: &SidebarPaneOptions,
    wait: Duration,
) -> Result<Option<crate::mux::SidebarRecovery>, SidebarReconcileErr> {
    reconcile_session(backend, opts, ReconcileScope::MountMissing, wait, || {
        crate::diag::DiagSink::for_workspace(opts.workspace_id.clone(), &opts.session_name, None)
    })
}

struct SessionLiveness<'a> {
    runtime: &'a RuntimePaths,
    build: &'a str,
    mux: MuxName,
    workspace_id: &'a str,
    session_name: &'a str,
}

impl SidebarLivenessSource for SessionLiveness<'_> {
    fn sample(&self) -> SidebarLiveness {
        let mut live = sidebar_liveness(self.runtime, self.build, self.mux, self.session_name);
        live.young_panes = young_sidebar_panes(
            self.mux,
            self.workspace_id,
            self.session_name,
            jiff::Timestamp::now(),
        );
        live
    }
}

fn reconcile_session<B: SidebarMux + ?Sized>(
    backend: &B,
    opts: &SidebarPaneOptions,
    scope: ReconcileScope,
    wait: Duration,
    make_sink: impl FnOnce() -> crate::diag::DiagSink,
) -> Result<Option<crate::mux::SidebarRecovery>, SidebarReconcileErr> {
    let runtime = &opts.runtime;
    let lock_path = runtime.sidebar_reconcile_lock(backend.name(), &opts.session_name);
    let _guard = match crate::disk::lock::WorkspaceLock::acquire_with_timeout(&lock_path, wait) {
        Ok(guard) => guard,
        Err(crate::disk::lock::LockErr::Timeout { .. }) => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let build =
        crate::build_id::of_file(&opts.rimz_bin).map_err(|source| SidebarReconcileErr::Build {
            path: opts.rimz_bin.clone(),
            source,
        })?;
    let live = SessionLiveness {
        runtime,
        build: &build,
        mux: backend.name(),
        workspace_id: opts.workspace_id.as_str(),
        session_name: &opts.session_name,
    };
    let report = backend.reconcile_sidebars(opts, &live, scope)?;
    record_sidebar_repairs(&report, make_sink);
    Ok(Some(report))
}

/// The host's heal: close duplicate sidebars in one session, skipping
/// (`None`) while a launch, repair, or replacement holds the session's
/// reconcile lock, and recording each landed close and failure.
pub(crate) fn close_duplicate_sidebars(
    backend: &dyn MuxBackend,
    runtime: &RuntimePaths,
    session_name: &str,
    workspace_id: &crate::ids::WorkspaceId,
    live: &dyn SidebarLivenessSource,
    make_sink: impl FnOnce() -> crate::diag::DiagSink,
) -> Result<Option<SidebarRecovery>, SidebarReconcileErr> {
    heal_session(
        backend,
        runtime,
        session_name,
        workspace_id,
        live,
        make_sink,
    )
}

fn heal_session<B: SidebarMux + ?Sized>(
    backend: &B,
    runtime: &RuntimePaths,
    session_name: &str,
    workspace_id: &crate::ids::WorkspaceId,
    live: &dyn SidebarLivenessSource,
    make_sink: impl FnOnce() -> crate::diag::DiagSink,
) -> Result<Option<SidebarRecovery>, SidebarReconcileErr> {
    let lock_path = runtime.sidebar_reconcile_lock(backend.name(), session_name);
    let _guard =
        match crate::disk::lock::WorkspaceLock::acquire_with_timeout(&lock_path, Duration::ZERO) {
            Ok(guard) => guard,
            Err(crate::disk::lock::LockErr::Timeout { .. }) => return Ok(None),
            Err(err) => return Err(err.into()),
        };
    let report = backend.close_duplicate_sidebars(session_name, workspace_id, live)?;
    record_sidebar_repairs(&report, make_sink);
    Ok(Some(report))
}

/// Write one `sidebar_view_repaired` record per view with landed effects and
/// one `sidebar_view_repair_failed` record per failed operation. A report with
/// neither requests no sink.
fn record_sidebar_repairs(
    report: &SidebarRecovery,
    make_sink: impl FnOnce() -> crate::diag::DiagSink,
) {
    use crate::diag::record::DiagEvent;
    if report.repairs.is_empty() && report.failures.is_empty() {
        return;
    }
    let sink = make_sink();
    for repair in &report.repairs {
        sink.emit(DiagEvent::SidebarViewRepaired {
            view: repair.view.clone(),
            closed: repair.closed.clone(),
            added: repair.added.clone(),
        });
    }
    for failure in &report.failures {
        sink.emit(DiagEvent::SidebarViewRepairFailed {
            view: failure.view.clone(),
            step: failure.step,
            pane: failure.pane.clone(),
            error: failure.error.clone(),
        });
    }
}

fn ensure_session_view<B: SidebarMux + ?Sized>(backend: &B, opts: &SidebarPaneOptions) {
    match reconcile_session(
        backend,
        opts,
        ReconcileScope::Full,
        Duration::from_secs(2),
        || {
            crate::diag::DiagSink::for_workspace(
                opts.workspace_id.clone(),
                &opts.session_name,
                None,
            )
        },
    ) {
        Ok(Some(_)) => {}
        Ok(None) => log_reconcile_skipped(backend, opts),
        Err(err) => log_reconcile_error(backend, opts, err),
    }
}

fn log_reconcile_skipped<B: SidebarMux + ?Sized>(backend: &B, opts: &SidebarPaneOptions) {
    tracing::debug!(
        session = %opts.session_name,
        mux = %backend.name(),
        "sidebar reconcile skipped; another pass holds the session lock",
    );
}

fn log_reconcile_error<B: SidebarMux + ?Sized>(
    backend: &B,
    opts: &SidebarPaneOptions,
    err: SidebarReconcileErr,
) {
    match err {
        SidebarReconcileErr::Mux(crate::mux::MuxErr::SessionNotFound { session }) => {
            tracing::debug!(
                session = %session,
                mux = %backend.name(),
                "sidebar reconcile skipped; session not addressable yet (pre-attach gate will rebirth it)",
            )
        }
        err => tracing::warn!(
            session = %opts.session_name,
            mux = %backend.name(),
            error = %err,
            "ensuring the session sidebar view failed; continuing",
        ),
    }
}

/// Poll for a fresh sidebar heartbeat, returning as soon as one appears, on the
/// same cadence the launch election polls. Held under the election lock so the
/// next launcher observes the daemon we just spawned instead of racing it.
fn wait_for_fresh_sidebar(rt: &RuntimePaths) {
    for _ in 0..LAUNCH_WAIT_STEPS {
        if fresh_sidebar_present(rt) {
            return;
        }
        std::thread::sleep(LAUNCH_WAIT_STEP);
    }
}

fn remove_rebirth_heartbeat(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => debug!(path = %path.display(), "purged sidebar heartbeat at session rebirth"),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            debug!(path = %path.display(), error = %err, "purging rebirth sidebar heartbeat failed")
        }
    }
}

#[cfg(test)]
mod tests;
