//! Managed background views (`dashboard` and `rimzd`): specification,
//! classification, reopen, and repair.
//!
//! Two managed background views exist in a room:
//! - `dashboard`: `sidebar | stats`, where the stats pane runs `rimz daemon content --workspace-id
//!   <id>` and follows the room build. It leads the tab bar and stays closed when wholly closed by
//!   the user until an explicit reopen (`rimz tab dashboard`, `rimz sidebar repair`, `rimz reload
//!   --repair`).
//! - `rimzd`: `sidebar | codex-broker | claude-host` (whichever hosts are scheduled, tiled side by
//!   side). It never leads and exists only while at least one host is scheduled.
//!
//! Managed panes carry their launch command as mux identity so repair remains
//! stable when a foreground child replaces the original command. Repair plans
//! one placement from pane-listing truth, spawns it, waits for its marker to
//! settle, and re-lists before planning the next placement so every newly
//! restored pane is available as the next spec-order anchor.
//!
//! Internals: `docs/internals/rimzd.md`.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::disk::parse_cache::StampedPath;
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::ids::{PaneId, WorkspaceId};
use crate::mux::{
    BackgroundViewLaunch, BackgroundViewOptions, DaemonView, HostPane, MuxBackend, PaneListOptions,
    PaneListing, PaneReadConsistency, SidebarPaneOptions, SplitDirection, SplitPaneOptions,
    SplitPlacement, SplitTarget,
};
use crate::pane::{
    APP_SERVER_MARKER, DAEMONS_VIEW_NAME, DASHBOARD_VIEW_NAME, PaneRef, command_is_claude_host,
    is_background_view_name,
};
use crate::workspace::record;

const REPAIR_LIST_TIMEOUT: Duration = Duration::from_secs(3);
const AUTO_OPEN_LOCK_WAIT: Duration = Duration::from_secs(2);
const SETTLE_ATTEMPTS: usize = 5;
const SETTLE_POLL: Duration = Duration::from_millis(100);

fn auto_open_when_absent(view: &DaemonView) -> bool {
    view.name == DAEMONS_VIEW_NAME && !view.panes.is_empty()
}

fn acquire_background_view_lock(
    backend: &dyn MuxBackend,
    sidebar: &SidebarPaneOptions,
    timeout: Duration,
) -> Result<crate::disk::lock::WorkspaceLock, crate::disk::lock::LockErr> {
    let lock = sidebar
        .runtime
        .sidebar_reconcile_lock(backend.name(), &sidebar.session_name);
    crate::disk::lock::WorkspaceLock::acquire_with_timeout(&lock, timeout)
}

/// Which wholly closed background view(s) explicit reopen targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReopenTarget {
    /// Reopen only the `dashboard` view if wholly closed.
    Dashboard,
    /// Reopen only the `rimzd` daemons view if wholly closed and at least one
    /// room daemon is scheduled; yields [`ReopenOutcome::NoDaemons`] otherwise.
    Daemons,
    /// Reopen any wholly closed managed view (`dashboard`, and `rimzd` when at
    /// least one room daemon is scheduled).
    All,
}

/// Result of explicitly reopening a wholly closed background view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReopenOutcome {
    Reopened,
    Deferred,
    None,
    /// Explicit daemons reopen had no scheduled room daemon to launch.
    NoDaemons,
    Busy,
    Failed,
}

/// Reopen closed background view(s) under the sidebar reconcile lock,
/// preserving every present view.
pub fn reopen_daemon_view(
    backend: &dyn MuxBackend,
    sidebar: &SidebarPaneOptions,
    target: ReopenTarget,
    resolve: impl FnMut() -> Option<(record::WorkspaceRecord, PathBuf)>,
    machine: &crate::config::MachineConfig,
) -> ReopenOutcome {
    let codex_present = target != ReopenTarget::Dashboard
        && crate::agents::runtime_control::installed_broker_bin().is_some();
    reopen_daemon_view_for(backend, sidebar, target, codex_present, resolve, machine)
}

fn reopen_daemon_view_for(
    backend: &dyn MuxBackend,
    sidebar: &SidebarPaneOptions,
    target: ReopenTarget,
    codex_present: bool,
    resolve: impl FnMut() -> Option<(record::WorkspaceRecord, PathBuf)>,
    machine: &crate::config::MachineConfig,
) -> ReopenOutcome {
    // Room policy only waives machine-enabled hosts via `remote_control_off`,
    // so this is a cheap upper bound before taking the lock or reading state.
    let daemons_possible = codex_present || machine.remote_control.enabled_for("claude");
    let target = match target {
        ReopenTarget::Daemons if !daemons_possible => return ReopenOutcome::NoDaemons,
        ReopenTarget::All if !daemons_possible => ReopenTarget::Dashboard,
        other => other,
    };
    let _guard = match acquire_background_view_lock(backend, sidebar, Duration::from_secs(60)) {
        Ok(guard) => guard,
        Err(crate::disk::lock::LockErr::Timeout { .. }) => return ReopenOutcome::Busy,
        Err(error) => {
            tracing::warn!(session = %sidebar.session_name, %error, "daemon reopen lock failed");
            return ReopenOutcome::Failed;
        }
    };
    reopen_daemon_view_with(
        target,
        || list_daemon_panes(backend, &sidebar.session_name, &sidebar.workspace_id),
        resolve,
        |record| {
            if !crate::remote_control::room_config(&machine.remote_control, record)
                .enabled_for("claude")
            {
                return Some(crate::remote_control::ReadinessSnapshot::disabled());
            }
            let state = StatePaths::for_workspace(sidebar.workspace_id.clone())
                .inspect_err(|error| {
                    tracing::warn!(
                        session = %sidebar.session_name,
                        %error,
                        "daemon reopen paths unavailable",
                    );
                })
                .ok()?;
            let envs =
                crate::remote_control::HostLoginEnvs::for_room(&state.workspace_record, machine);
            Some(daemon_readiness(record, machine, &envs))
        },
        |record, rimz_bin, readiness| {
            effective_daemons_spec(
                &sidebar.workspace_id,
                &sidebar.session_name,
                record,
                rimz_bin,
                readiness,
                codex_present,
            )
        },
        |record, rimz_bin| effective_dashboard_view(&sidebar.workspace_id, record, rimz_bin),
        |view, rimz_bin| {
            let mut launch_sidebar = sidebar.clone();
            launch_sidebar.rimz_bin = rimz_bin.to_path_buf();
            let opts = BackgroundViewOptions {
                view,
                sidebar: launch_sidebar,
            };
            backend.open_background_view(&opts).inspect_err(|error| {
                tracing::warn!(
                    session = %sidebar.session_name,
                    view = %opts.view.name,
                    %error,
                    "background view reopen failed",
                );
            })
        },
    )
}

fn view_present(panes: &[PaneRef], view_name: &str) -> bool {
    panes
        .iter()
        .any(|pane| pane.view_name.as_deref() == Some(view_name))
}

fn closed_targets(
    listing: crate::mux::Result<PaneListing>,
    target: ReopenTarget,
) -> Option<(bool, bool)> {
    let listing = listing.ok()?;
    if !listing.authoritative {
        return None;
    }
    let dashboard = matches!(target, ReopenTarget::Dashboard | ReopenTarget::All)
        && !view_present(&listing.panes, DASHBOARD_VIEW_NAME);
    let daemons = matches!(target, ReopenTarget::Daemons | ReopenTarget::All)
        && !view_present(&listing.panes, DAEMONS_VIEW_NAME);
    Some((dashboard, daemons))
}

fn fold_reopen_launch(
    current: ReopenOutcome,
    launch: crate::mux::Result<BackgroundViewLaunch>,
) -> ReopenOutcome {
    let next = match launch {
        Ok(BackgroundViewLaunch::Launched) => ReopenOutcome::Reopened,
        Ok(BackgroundViewLaunch::AlreadyRunning) => ReopenOutcome::None,
        Ok(BackgroundViewLaunch::Deferred) => ReopenOutcome::Deferred,
        Err(_) => ReopenOutcome::Failed,
    };
    match (current, next) {
        (ReopenOutcome::Failed, _) | (_, ReopenOutcome::Failed) => ReopenOutcome::Failed,
        (ReopenOutcome::Deferred, _) | (_, ReopenOutcome::Deferred) => ReopenOutcome::Deferred,
        (ReopenOutcome::Reopened, _) | (_, ReopenOutcome::Reopened) => ReopenOutcome::Reopened,
        _ => ReopenOutcome::None,
    }
}

fn reopen_daemon_view_with(
    target: ReopenTarget,
    mut list: impl FnMut() -> crate::mux::Result<PaneListing>,
    mut resolve: impl FnMut() -> Option<(record::WorkspaceRecord, PathBuf)>,
    prepare: impl FnOnce(&record::WorkspaceRecord) -> Option<crate::remote_control::ReadinessSnapshot>,
    build_daemons: impl FnOnce(
        &record::WorkspaceRecord,
        &Path,
        &crate::remote_control::ReadinessSnapshot,
    ) -> Option<DaemonView>,
    build_dashboard: impl FnOnce(&record::WorkspaceRecord, &Path) -> DaemonView,
    mut open: impl FnMut(DaemonView, &Path) -> crate::mux::Result<BackgroundViewLaunch>,
) -> ReopenOutcome {
    let Some((dashboard_closed, daemons_closed)) = closed_targets(list(), target) else {
        return ReopenOutcome::None;
    };
    if !dashboard_closed && !daemons_closed {
        return ReopenOutcome::None;
    }

    if !daemons_closed {
        let Some((record, rimz_bin)) = resolve() else {
            return ReopenOutcome::Failed;
        };
        return fold_reopen_launch(
            ReopenOutcome::None,
            open(build_dashboard(&record, &rimz_bin), &rimz_bin),
        );
    }

    let Some((record, _)) = resolve() else {
        return ReopenOutcome::Failed;
    };
    let Some(readiness) = prepare(&record) else {
        return ReopenOutcome::Failed;
    };
    // Readiness can block. Refresh absence and launch inputs after it finishes.
    let Some((dashboard_closed, daemons_closed)) = closed_targets(list(), target) else {
        return ReopenOutcome::None;
    };
    if !dashboard_closed && !daemons_closed {
        return ReopenOutcome::None;
    }
    let Some((record, rimz_bin)) = resolve() else {
        return ReopenOutcome::Failed;
    };

    let mut views = Vec::new();
    if dashboard_closed {
        views.push(build_dashboard(&record, &rimz_bin));
    }
    if daemons_closed {
        match build_daemons(&record, &rimz_bin, &readiness) {
            Some(view) => views.push(view),
            None if target == ReopenTarget::Daemons => return ReopenOutcome::NoDaemons,
            None => {}
        }
    }
    if views.is_empty() {
        return ReopenOutcome::None;
    }
    let mut outcome = ReopenOutcome::None;
    for view in views {
        outcome = fold_reopen_launch(outcome, open(view, &rimz_bin));
    }
    outcome
}

/// Build the authoritative managed-pane specification for the `dashboard` view.
pub fn dashboard_view_spec(
    rimz_bin: &Path,
    workspace_id: &WorkspaceId,
    worktree_root: &Path,
) -> DaemonView {
    DaemonView {
        name: DASHBOARD_VIEW_NAME.to_owned(),
        panes: vec![dashboard_stats_pane(rimz_bin, worktree_root, workspace_id)],
        lead: true,
    }
}

/// Inputs that determine the scheduled room daemons in the `rimzd` view.
pub struct DaemonsViewSpecParams<'a> {
    pub claude_host_argv: Option<&'a [String]>,
    pub rimz_bin: &'a Path,
    pub workspace_id: &'a WorkspaceId,
    pub session_name: &'a str,
    pub project_root: &'a Path,
    pub worktree_root: &'a Path,
    pub codex_present: bool,
}

/// Build the authoritative managed-pane specification for the `rimzd` daemons
/// view, returning `None` when no room daemon is scheduled.
pub fn daemons_view_spec(params: DaemonsViewSpecParams<'_>) -> Option<DaemonView> {
    let panes = daemon_hosts(&params);
    (!panes.is_empty()).then(|| DaemonView {
        name: DAEMONS_VIEW_NAME.to_owned(),
        panes,
        lead: false,
    })
}

/// An empty `rimzd` specification used by repair to retire disabled hosts when
/// no room daemon is scheduled.
pub(crate) fn empty_daemons_view() -> DaemonView {
    DaemonView {
        name: DAEMONS_VIEW_NAME.to_owned(),
        panes: Vec::new(),
        lead: false,
    }
}

fn daemon_hosts(params: &DaemonsViewSpecParams<'_>) -> Vec<HostPane> {
    let mut hosts = Vec::new();
    if params.codex_present {
        hosts.push(HostPane {
            argv: vec![
                params.rimz_bin.to_string_lossy().into_owned(),
                "codex".to_owned(),
                "app-server".to_owned(),
                "serve".to_owned(),
                "--workspace-id".to_owned(),
                params.workspace_id.as_str().to_owned(),
                "--session-name".to_owned(),
                params.session_name.to_owned(),
            ],
            cwd: params.worktree_root.to_path_buf(),
        });
    }
    if let Some(argv) = params.claude_host_argv {
        let mut wrapped = vec![
            params.rimz_bin.to_string_lossy().into_owned(),
            "daemon".to_owned(),
            "host".to_owned(),
            "--workspace-id".to_owned(),
            params.workspace_id.as_str().to_owned(),
            "--".to_owned(),
        ];
        wrapped.extend_from_slice(argv);
        hosts.push(HostPane {
            argv: wrapped,
            cwd: params.project_root.to_path_buf(),
        });
    }
    hosts
}

fn dashboard_stats_pane(
    rimz_bin: &Path,
    worktree_root: &Path,
    workspace_id: &WorkspaceId,
) -> HostPane {
    HostPane {
        argv: vec![
            rimz_bin.to_string_lossy().into_owned(),
            "daemon".to_owned(),
            "content".to_owned(),
            "--workspace-id".to_owned(),
            workspace_id.as_str().to_owned(),
        ],
        cwd: worktree_root.to_path_buf(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ManagedPaneMarker {
    DashboardStats,
    CodexAppServer,
    ClaudeRemoteControl,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ManagedPaneReconciliation {
    spawn: Vec<HostPane>,
    close: Vec<PaneId>,
}

#[derive(Debug, PartialEq, Eq)]
enum RepairStep {
    Open,
    Spawn {
        pane: HostPane,
        anchor_pane_id: PaneId,
        direction: SplitDirection,
    },
    Close(Vec<PaneId>),
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepairOutcome {
    Converged,
    Retry,
}

/// Plan the next background-view mutation from one authoritative pane listing.
fn next_repair_step(panes: &[PaneRef], view: &DaemonView) -> RepairStep {
    if !view_present(panes, &view.name) {
        return if auto_open_when_absent(view) {
            RepairStep::Open
        } else {
            RepairStep::Done
        };
    }
    let reconciliation = managed_pane_reconciliation(view, panes);
    if !reconciliation.close.is_empty() {
        return RepairStep::Close(reconciliation.close);
    }
    next_spawn_step(panes, view, reconciliation.spawn.first())
}

fn next_spawn_step(panes: &[PaneRef], view: &DaemonView, missing: Option<&HostPane>) -> RepairStep {
    let Some(pane) = missing else {
        return RepairStep::Done;
    };
    let Some(marker) = host_marker(pane) else {
        return RepairStep::Done;
    };
    let Some((anchor_pane_id, direction)) = spawn_anchor(panes, view, &marker) else {
        return RepairStep::Done;
    };
    RepairStep::Spawn {
        pane: pane.clone(),
        anchor_pane_id,
        direction,
    }
}

/// Open a background view during room birth, taking the session's
/// `sidebar_reconcile_lock` only for views automatic repair can also open
/// (`auto_open_when_absent`, i.e. `rimzd`). `dashboard` opens unlocked so a
/// busy lock cannot leave a fresh room without one. The guard drops on return
/// so callers may run follow-up repair without re-entering the lock; returning
/// `None` means a locked `rimzd` open was skipped and left for the tracker's
/// next pass.
pub(crate) fn open_background_view_for_birth(
    backend: &dyn MuxBackend,
    sidebar: &SidebarPaneOptions,
    view: &DaemonView,
) -> Option<crate::mux::Result<BackgroundViewLaunch>> {
    let _guard = if auto_open_when_absent(view) {
        match acquire_background_view_lock(backend, sidebar, AUTO_OPEN_LOCK_WAIT) {
            Ok(guard) => Some(guard),
            Err(crate::disk::lock::LockErr::Timeout { .. }) => {
                tracing::debug!(
                    session = %sidebar.session_name,
                    view = %view.name,
                    "background view birth skipped; sidebar reconcile lock busy (tracker will open it on the next pass)",
                );
                return None;
            }
            Err(error) => {
                tracing::warn!(
                    session = %sidebar.session_name,
                    view = %view.name,
                    %error,
                    "background view birth lock failed; skipping open (tracker will open it on the next pass)",
                );
                return None;
            }
        }
    } else {
        None
    };
    let opts = BackgroundViewOptions {
        view: view.clone(),
        sidebar: sidebar.clone(),
    };
    Some(backend.open_background_view(&opts))
}

enum AbsentOpen {
    Outcome(RepairOutcome),
    Present(Box<PaneListing>),
}

fn open_absent_view(
    backend: &dyn MuxBackend,
    sidebar: &SidebarPaneOptions,
    view: &DaemonView,
) -> AbsentOpen {
    let _guard = match acquire_background_view_lock(backend, sidebar, AUTO_OPEN_LOCK_WAIT) {
        Ok(guard) => guard,
        Err(crate::disk::lock::LockErr::Timeout { .. }) => {
            return AbsentOpen::Outcome(RepairOutcome::Retry);
        }
        Err(error) => {
            tracing::warn!(
                session = %sidebar.session_name,
                view = %view.name,
                %error,
                "background view auto-open lock failed",
            );
            return AbsentOpen::Outcome(RepairOutcome::Retry);
        }
    };
    let Ok(listing) = list_daemon_panes(backend, &sidebar.session_name, &sidebar.workspace_id)
    else {
        return AbsentOpen::Outcome(RepairOutcome::Retry);
    };
    if view_present(&listing.panes, &view.name) {
        return AbsentOpen::Present(Box::new(listing));
    }
    let opts = BackgroundViewOptions {
        view: view.clone(),
        sidebar: sidebar.clone(),
    };
    match backend.open_background_view(&opts) {
        Ok(BackgroundViewLaunch::Launched) => AbsentOpen::Outcome(RepairOutcome::Converged),
        Ok(BackgroundViewLaunch::AlreadyRunning | BackgroundViewLaunch::Deferred) => {
            AbsentOpen::Outcome(RepairOutcome::Retry)
        }
        Err(error) => {
            tracing::warn!(
                session = %sidebar.session_name,
                view = %view.name,
                %error,
                "background view auto-open failed",
            );
            AbsentOpen::Outcome(RepairOutcome::Retry)
        }
    }
}

/// Reconcile one managed background view against its specification.
///
/// When the view is absent, the absent-view policy decides whether to open it
/// or treat closure as deliberate (`dashboard` stays closed until explicit
/// reopen; `rimzd` opens whenever hosts are scheduled). When the view is
/// present, surplus or disabled managed panes are closed and missing ones are
/// spawned side by side in spec order.
pub fn repair_daemon_view(
    backend: &dyn MuxBackend,
    sidebar: &SidebarPaneOptions,
    view: &DaemonView,
) -> RepairOutcome {
    let session_name = &sidebar.session_name;
    let workspace_id = &sidebar.workspace_id;
    let Ok(mut listing) = list_daemon_panes(backend, session_name, workspace_id) else {
        return RepairOutcome::Retry;
    };
    if !view_present(&listing.panes, &view.name) {
        if !auto_open_when_absent(view) {
            return RepairOutcome::Converged;
        }
        match open_absent_view(backend, sidebar, view) {
            AbsentOpen::Outcome(outcome) => return outcome,
            AbsentOpen::Present(fresh) => listing = *fresh,
        }
    }
    let reconciliation = managed_pane_reconciliation(view, &listing.panes);
    let missing_count = reconciliation.spawn.len();

    if !close_surplus_panes(
        backend,
        session_name,
        workspace_id,
        &view.name,
        &reconciliation.close,
    ) {
        return RepairOutcome::Retry;
    }
    listing
        .panes
        .retain(|pane| !reconciliation.close.contains(&pane.pane_id));

    for _ in 0..missing_count {
        let reconciliation = managed_pane_reconciliation(view, &listing.panes);
        let RepairStep::Spawn {
            pane,
            anchor_pane_id,
            direction,
        } = next_spawn_step(&listing.panes, view, reconciliation.spawn.first())
        else {
            return RepairOutcome::Retry;
        };
        let Some(marker) = host_marker(&pane) else {
            return RepairOutcome::Retry;
        };
        if !split_managed_pane(
            backend,
            session_name,
            &view.name,
            &listing.panes,
            &pane,
            &anchor_pane_id,
            direction,
        ) {
            return RepairOutcome::Retry;
        }
        let Some(settled) =
            settle_managed_pane(backend, session_name, workspace_id, &view.name, &marker)
        else {
            tracing::debug!(
                session = %session_name,
                view = %view.name,
                argv = ?pane.argv,
                "background view repair stopped; spawned pane did not settle",
            );
            return RepairOutcome::Retry;
        };
        listing = settled;
    }
    if next_repair_step(&listing.panes, view) == RepairStep::Done {
        RepairOutcome::Converged
    } else {
        RepairOutcome::Retry
    }
}

fn list_daemon_panes(
    backend: &dyn MuxBackend,
    session_name: &str,
    workspace_id: &WorkspaceId,
) -> crate::mux::Result<PaneListing> {
    backend
        .list_panes(PaneListOptions {
            session_name: Some(session_name.to_owned()),
            workspace_id: Some(workspace_id.clone()),
            command_timeout: Some(REPAIR_LIST_TIMEOUT),
            consistency: PaneReadConsistency::RequireAuthoritative,
            ..Default::default()
        })
        .inspect_err(|err| {
            tracing::debug!(
                session = %session_name,
                error = err as &dyn std::error::Error,
                "background view repair skipped; pane listing failed",
            );
        })
}

fn close_surplus_panes(
    backend: &dyn MuxBackend,
    session_name: &str,
    workspace_id: &WorkspaceId,
    view_name: &str,
    pane_ids: &[PaneId],
) -> bool {
    if pane_ids.is_empty() {
        return true;
    }
    let Ok(paths) = StatePaths::for_workspace(workspace_id.clone()) else {
        return false;
    };
    close_surplus_panes_with(
        &paths,
        pane_ids,
        |pane| match crate::harness::hibernate::thaw_pane_at(&paths, pane) {
            Ok(_) => true,
            Err(error) => {
                tracing::warn!(%error, %pane, "could not thaw surplus pane before closing");
                false
            }
        },
        |pane_id| {
            if let Err(err) = backend.close_pane(session_name, pane_id) {
                tracing::warn!(
                    session = %session_name,
                    view = %view_name,
                    pane = %pane_id,
                    error = &err as &dyn std::error::Error,
                    "background view repair could not close a surplus managed pane",
                );
                return false;
            }
            true
        },
    )
}

fn close_surplus_panes_with(
    paths: &StatePaths,
    pane_ids: &[PaneId],
    mut wake: impl FnMut(&PaneId) -> bool,
    mut close: impl FnMut(&PaneId) -> bool,
) -> bool {
    let mut converged = true;
    let entries = crate::store::hibernate::read(paths);
    for pane in pane_ids {
        if entries.iter().any(|entry| &entry.pane_id == pane) && !wake(pane) {
            converged = false;
            continue;
        }
        converged &= close(pane);
    }
    converged
}

fn split_managed_pane(
    backend: &dyn MuxBackend,
    session_name: &str,
    view_name: &str,
    panes: &[PaneRef],
    pane: &HostPane,
    anchor_pane_id: &PaneId,
    direction: SplitDirection,
) -> bool {
    let Some(anchor) = panes
        .iter()
        .find(|candidate| &candidate.pane_id == anchor_pane_id)
    else {
        return false;
    };
    let title = pane.argv.join(" ");
    match backend.split_pane(SplitPaneOptions {
        target: SplitTarget::SessionPane {
            session_name: session_name.to_owned(),
            pane_id: anchor.pane_id.clone(),
        },
        cwd: Some(pane.cwd.to_string_lossy().into_owned()),
        command: Some(pane.argv.clone()),
        title: Some(title.into()),
        // Match view-born managed panes on both backends: an exit leaves no pane.
        close_on_exit: true,
        env: Default::default(),
        placement: SplitPlacement::Directional(direction),
        focus: false,
    }) {
        Ok(_) => true,
        Err(err) => {
            tracing::warn!(
                session = %session_name,
                view = %view_name,
                argv = ?pane.argv,
                error = &err as &dyn std::error::Error,
                "background view repair could not recreate managed pane",
            );
            false
        }
    }
}

fn settle_managed_pane(
    backend: &dyn MuxBackend,
    session_name: &str,
    workspace_id: &WorkspaceId,
    view_name: &str,
    marker: &ManagedPaneMarker,
) -> Option<PaneListing> {
    for attempt in 0..SETTLE_ATTEMPTS {
        let listing = list_daemon_panes(backend, session_name, workspace_id).ok()?;
        if !matching_managed_panes(&listing.panes, view_name, marker).is_empty() {
            return Some(listing);
        }
        if attempt + 1 < SETTLE_ATTEMPTS {
            std::thread::sleep(SETTLE_POLL);
        }
    }
    None
}

fn spawn_anchor(
    panes: &[PaneRef],
    view: &DaemonView,
    marker: &ManagedPaneMarker,
) -> Option<(PaneId, SplitDirection)> {
    let view_panes = panes
        .iter()
        .filter(|pane| pane.view_name.as_deref() == Some(view.name.as_str()))
        .collect::<Vec<_>>();
    if view_panes.is_empty() {
        return None;
    }

    let markers = spec_markers(view);
    if let Some(index) = markers.iter().position(|candidate| candidate == marker) {
        for candidate in markers[..index].iter().rev() {
            if let Some(anchor) = oldest_matching_managed_pane(panes, &view.name, candidate) {
                return Some((anchor.pane_id.clone(), SplitDirection::Right));
            }
        }
        for candidate in &markers[index + 1..] {
            if let Some(anchor) = oldest_matching_managed_pane(panes, &view.name, candidate) {
                return Some((anchor.pane_id.clone(), SplitDirection::Left));
            }
        }
    }
    let anchor = view_panes
        .iter()
        .copied()
        .find(|pane| pane.is_rimz_sidebar())
        .or_else(|| view_panes.first().copied())?;
    Some((anchor.pane_id.clone(), SplitDirection::Right))
}

fn spec_markers(view: &DaemonView) -> Vec<ManagedPaneMarker> {
    view.panes.iter().filter_map(host_marker).collect()
}

fn managed_pane_reconciliation(view: &DaemonView, panes: &[PaneRef]) -> ManagedPaneReconciliation {
    let managed = view
        .panes
        .iter()
        .filter_map(|host| host_marker(host).map(|marker| (marker, host)));
    let mut reconciliation = ManagedPaneReconciliation::default();
    let mut claude_enabled = false;
    for (marker, host) in managed {
        claude_enabled |= marker == ManagedPaneMarker::ClaudeRemoteControl;
        let mut matches = matching_managed_panes(panes, &view.name, &marker);
        matches.sort_by(|left, right| {
            left.pane_id
                .creation_ordinal()
                .cmp(&right.pane_id.creation_ordinal())
                .then_with(|| left.pane_id.raw().cmp(right.pane_id.raw()))
        });
        if matches.is_empty() {
            reconciliation.spawn.push(host.clone());
        } else {
            reconciliation
                .close
                .extend(matches.into_iter().skip(1).map(|pane| pane.pane_id.clone()));
        }
    }
    if view.name == DAEMONS_VIEW_NAME && !claude_enabled {
        reconciliation.close.extend(
            matching_managed_panes(
                panes,
                DAEMONS_VIEW_NAME,
                &ManagedPaneMarker::ClaudeRemoteControl,
            )
            .into_iter()
            .map(|pane| pane.pane_id.clone()),
        );
    }
    reconciliation
}

fn matching_managed_panes<'a>(
    panes: &'a [PaneRef],
    view_name: &str,
    marker: &ManagedPaneMarker,
) -> Vec<&'a PaneRef> {
    panes
        .iter()
        .filter(|pane| pane.view_name.as_deref() == Some(view_name))
        .filter(|pane| {
            [
                pane.spawn_command.as_deref(),
                pane.command.as_deref(),
                pane.title.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|command| command_matches_marker(command, marker))
        })
        .collect()
}

fn oldest_matching_managed_pane<'a>(
    panes: &'a [PaneRef],
    view_name: &str,
    marker: &ManagedPaneMarker,
) -> Option<&'a PaneRef> {
    matching_managed_panes(panes, view_name, marker)
        .into_iter()
        .min_by(|left, right| {
            left.pane_id
                .creation_ordinal()
                .cmp(&right.pane_id.creation_ordinal())
                .then_with(|| left.pane_id.raw().cmp(right.pane_id.raw()))
        })
}

fn host_marker(host: &HostPane) -> Option<ManagedPaneMarker> {
    command_marker(&host.argv.join(" "))
}

fn command_marker(command: &str) -> Option<ManagedPaneMarker> {
    [
        ManagedPaneMarker::DashboardStats,
        ManagedPaneMarker::CodexAppServer,
        ManagedPaneMarker::ClaudeRemoteControl,
    ]
    .into_iter()
    .find(|marker| command_matches_marker(command, marker))
}

fn command_matches_marker(command: &str, marker: &ManagedPaneMarker) -> bool {
    match marker {
        ManagedPaneMarker::DashboardStats => command_is_dashboard_stats(command),
        ManagedPaneMarker::CodexAppServer => command
            .split_whitespace()
            .any(|word| word == APP_SERVER_MARKER),
        ManagedPaneMarker::ClaudeRemoteControl => command_is_claude_host(command),
    }
}

fn command_is_dashboard_stats(command: &str) -> bool {
    let argv = crate::proc::command::effective_argv(command);
    let [program, "daemon", "content", rest @ ..] = argv.words.as_slice() else {
        return false;
    };
    if crate::proc::command::basename(program) != "rimz" {
        return false;
    }
    let mut args = rest.iter().copied();
    while let Some(arg) = args.next() {
        let value = if arg == "--workspace-id" {
            args.next()
        } else {
            arg.strip_prefix("--workspace-id=")
        };
        if value.is_some_and(|value| !value.is_empty() && !value.starts_with('-')) {
            return true;
        }
    }
    false
}

/// Whether the managed Claude remote-control host pane is present in `rimzd`.
pub fn claude_host_present(panes: &[PaneRef]) -> bool {
    !matching_managed_panes(
        panes,
        DAEMONS_VIEW_NAME,
        &ManagedPaneMarker::ClaudeRemoteControl,
    )
    .is_empty()
}

#[derive(Clone, Debug)]
struct BackgroundViewSpecs {
    dashboard: DaemonView,
    daemons: DaemonView,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DaemonViewInputsStamp {
    config_generation: u64,
    workspace: DaemonWorkspaceInputs,
    rimz_bin: StampedPath,
    claude_bin: Option<StampedPath>,
    codex_bin: Option<StampedPath>,
    claude_settings: Option<StampedPath>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DaemonWorkspaceInputs {
    project_root: PathBuf,
    worktree_root: PathBuf,
    remote_control_off: BTreeSet<crate::ids::AgentKind>,
}

impl DaemonWorkspaceInputs {
    /// Keep workspace freshness metadata out of daemon invalidation: ordinary
    /// CLI and hook entry points refresh `updated_at`, while only these roots
    /// shape the effective views.
    fn from_record(record: &record::WorkspaceRecord) -> Self {
        Self {
            project_root: record.project_root.clone(),
            worktree_root: record
                .worktree_root
                .clone()
                .unwrap_or_else(|| record.project_root.clone()),
            remote_control_off: record.remote_control_off.clone(),
        }
    }
}

struct ResolvedDaemonInputs {
    stamp: DaemonViewInputsStamp,
    rimz_bin: PathBuf,
    codex_present: bool,
    host_envs: Result<crate::remote_control::HostLoginEnvs, crate::agents::RoomLoginErr>,
}

impl ResolvedDaemonInputs {
    fn read(
        record: &record::WorkspaceRecord,
        record_path: &Path,
        machine: &crate::config::MachineConfig,
    ) -> Self {
        let rimz_bin = crate::proc::rimz_exe();
        let claude_bin = crate::utils::env::which("claude").ok();
        let codex_bin = crate::agents::runtime_control::installed_broker_bin();
        let host_envs = crate::remote_control::HostLoginEnvs::for_room(record_path, machine);
        let claude_settings = host_envs
            .as_ref()
            .ok()
            .and_then(|envs| {
                envs.for_host(crate::remote_control::RemoteControlHost::Claude)
                    .ok()
            })
            .map(crate::remote_control::claude_settings_path);
        Self {
            stamp: DaemonViewInputsStamp {
                config_generation: crate::config::MachineConfig::load_stamp_generation(),
                workspace: DaemonWorkspaceInputs::from_record(record),
                rimz_bin: StampedPath::of(&rimz_bin),
                claude_bin: claude_bin.as_deref().map(StampedPath::of),
                codex_bin: codex_bin.as_deref().map(StampedPath::of),
                claude_settings: claude_settings.as_deref().map(StampedPath::of),
            },
            rimz_bin,
            codex_present: codex_bin.is_some(),
            host_envs,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DaemonFrameAction {
    Skip,
    Repair,
}

fn classify_daemon_frame(
    frame: Option<&crate::sidebar::frame::PaneFrame>,
    session_name: &str,
    specs: &BackgroundViewSpecs,
    now_ms: u64,
) -> DaemonFrameAction {
    let Some(frame) = frame else {
        return DaemonFrameAction::Repair;
    };
    if frame.session_name != session_name
        || !crate::sidebar::cache::snapshot_cache_is_fresh(
            frame,
            now_ms,
            None,
            crate::sidebar::timing::EVENT_PANE_TTL,
        )
    {
        return DaemonFrameAction::Repair;
    }
    let refs = frame.to_pane_refs();
    if next_repair_step(&refs, &specs.dashboard) == RepairStep::Done
        && next_repair_step(&refs, &specs.daemons) == RepairStep::Done
    {
        DaemonFrameAction::Skip
    } else {
        DaemonFrameAction::Repair
    }
}

/// Long-lived elder maintenance state. Stable inputs and a healthy published
/// frame with unchanged pane membership take the pure zero-child path; changed
/// inputs rebuild the effective specifications, while changed membership or
/// stale or unhealthy frame truth falls back to authoritative backend repair.
pub struct DaemonRepairTracker {
    workspace_id: WorkspaceId,
    session_name: String,
    inputs: Option<DaemonViewInputsStamp>,
    specs: Option<BackgroundViewSpecs>,
    repair_pending: bool,
    last_pass_pane_ids: Option<HashSet<PaneId>>,
}

impl DaemonRepairTracker {
    pub fn new(workspace_id: WorkspaceId, session_name: String) -> Self {
        Self {
            workspace_id,
            session_name,
            inputs: None,
            specs: None,
            repair_pending: false,
            last_pass_pane_ids: None,
        }
    }

    pub fn maintain(
        &mut self,
        backend: &dyn MuxBackend,
        frame: Option<&crate::sidebar::frame::PaneFrame>,
    ) {
        let state = match StatePaths::for_workspace(self.workspace_id.clone()) {
            Ok(state) => state,
            Err(err) => {
                tracing::debug!(
                    workspace = %self.workspace_id,
                    error = &err as &dyn std::error::Error,
                    "background view maintenance skipped; state paths unavailable",
                );
                return;
            }
        };
        let runtime = match RuntimePaths::for_state(&state) {
            Ok(runtime) => runtime,
            Err(err) => {
                tracing::debug!(
                    workspace = %self.workspace_id,
                    error = &err as &dyn std::error::Error,
                    "background view maintenance skipped; runtime paths unavailable",
                );
                return;
            }
        };
        let record = match record::read(&state.workspace_record) {
            Ok(record) => record,
            Err(err) => {
                tracing::debug!(
                    workspace = %self.workspace_id,
                    error = &err as &dyn std::error::Error,
                    "background view maintenance skipped; workspace record unavailable",
                );
                return;
            }
        };
        let machine = crate::config::MachineConfig::load_lenient();
        let resolved = ResolvedDaemonInputs::read(&record, &state.workspace_record, &machine);
        let workspace_id = self.workspace_id.clone();
        let session_name = self.session_name.clone();
        self.maintain_with(
            resolved.stamp,
            frame,
            crate::utils::time::unix_now_ms(),
            || {
                let readiness = daemon_readiness(&record, &machine, &resolved.host_envs);
                Some(effective_background_views(
                    &workspace_id,
                    &session_name,
                    &record,
                    &resolved.rimz_bin,
                    &readiness,
                    resolved.codex_present,
                ))
            },
            |specs| {
                let cwd = record
                    .worktree_root
                    .as_deref()
                    .unwrap_or(&record.project_root);
                let sidebar = SidebarPaneOptions::for_recorded_room(
                    &runtime,
                    &workspace_id,
                    &session_name,
                    &record.project_root,
                    cwd,
                    &machine,
                    resolved.rimz_bin.clone(),
                );
                repair_background_views(backend, &sidebar, specs)
            },
        );
    }

    fn maintain_with(
        &mut self,
        inputs: DaemonViewInputsStamp,
        frame: Option<&crate::sidebar::frame::PaneFrame>,
        now_ms: u64,
        build: impl FnOnce() -> Option<BackgroundViewSpecs>,
        repair: impl FnOnce(&BackgroundViewSpecs) -> RepairOutcome,
    ) {
        if self.inputs.as_ref() != Some(&inputs) || self.specs.is_none() {
            let Some(specs) = build() else {
                return;
            };
            self.specs = Some(specs);
            self.inputs = Some(inputs);
            self.repair_pending = true;
        }

        let specs = self.specs.as_ref().expect("specs rebuilt above");
        let pane_ids = frame.map(|frame| {
            frame
                .tabs
                .iter()
                .filter(|tab| tab.name.as_deref().is_some_and(is_background_view_name))
                .flat_map(|tab| tab.panes.iter().map(|pane| pane.pane_id.clone()))
                .collect::<HashSet<_>>()
        });
        if !self.repair_pending
            && pane_ids == self.last_pass_pane_ids
            && classify_daemon_frame(frame, &self.session_name, specs, now_ms)
                == DaemonFrameAction::Skip
        {
            return;
        }
        self.repair_pending = repair(specs) == RepairOutcome::Retry;
        self.last_pass_pane_ids = pane_ids;
    }
}

fn repair_background_views(
    backend: &dyn MuxBackend,
    sidebar: &SidebarPaneOptions,
    specs: &BackgroundViewSpecs,
) -> RepairOutcome {
    let dashboard = repair_daemon_view(backend, sidebar, &specs.dashboard);
    let daemons = repair_daemon_view(backend, sidebar, &specs.daemons);
    if dashboard == RepairOutcome::Converged && daemons == RepairOutcome::Converged {
        RepairOutcome::Converged
    } else {
        RepairOutcome::Retry
    }
}

fn daemon_readiness(
    record: &record::WorkspaceRecord,
    machine: &crate::config::MachineConfig,
    host_envs: &Result<crate::remote_control::HostLoginEnvs, crate::agents::RoomLoginErr>,
) -> crate::remote_control::ReadinessSnapshot {
    let envs = match host_envs {
        Ok(envs) => envs,
        Err(error) => {
            tracing::warn!(
                workspace = %record.workspace_id,
                %error,
                "daemon host accounts unavailable",
            );
            return crate::remote_control::ReadinessSnapshot::disabled();
        }
    };
    let remote_control = crate::remote_control::room_config(&machine.remote_control, record);
    // Repair refills host preconditions before judging them, so a restorable
    // gap does not tear down a working host for the duration of one tick.
    crate::remote_control::prepare_hosts(&remote_control, envs);
    crate::remote_control::ReadinessSnapshot::probe(
        &remote_control,
        envs,
        Some(&record.project_root),
    )
}

pub(crate) fn ensure_daemon_view_with_readiness(
    backend: &dyn MuxBackend,
    workspace_id: &WorkspaceId,
    session_name: &str,
    record: &record::WorkspaceRecord,
    machine: &crate::config::MachineConfig,
    readiness: &crate::remote_control::ReadinessSnapshot,
) {
    let Ok(state) = StatePaths::for_workspace(workspace_id.clone()) else {
        tracing::debug!(
            workspace = %workspace_id,
            "daemon host sync skipped; state paths unavailable",
        );
        return;
    };
    let Ok(runtime) = RuntimePaths::for_state(&state) else {
        tracing::debug!(
            workspace = %workspace_id,
            "daemon host sync skipped; runtime paths unavailable",
        );
        return;
    };
    let rimz_bin =
        crate::workspace::resolve_recorded_rimz_bin(workspace_id, record.rimz_bin.as_deref());
    let cwd = record
        .worktree_root
        .as_deref()
        .unwrap_or(&record.project_root);
    let sidebar = SidebarPaneOptions::for_recorded_room(
        &runtime,
        workspace_id,
        session_name,
        &record.project_root,
        cwd,
        machine,
        rimz_bin.clone(),
    );
    let view = effective_daemons_spec(
        workspace_id,
        session_name,
        record,
        &rimz_bin,
        readiness,
        crate::agents::runtime_control::installed_broker_bin().is_some(),
    )
    .unwrap_or_else(empty_daemons_view);
    let _ = repair_daemon_view(backend, &sidebar, &view);
}

fn effective_dashboard_view(
    workspace_id: &WorkspaceId,
    record: &record::WorkspaceRecord,
    rimz_bin: &Path,
) -> DaemonView {
    let worktree_root = record
        .worktree_root
        .as_deref()
        .unwrap_or(&record.project_root);
    dashboard_view_spec(rimz_bin, workspace_id, worktree_root)
}

fn effective_daemons_spec(
    workspace_id: &WorkspaceId,
    session_name: &str,
    record: &record::WorkspaceRecord,
    rimz_bin: &Path,
    readiness: &crate::remote_control::ReadinessSnapshot,
    codex_present: bool,
) -> Option<DaemonView> {
    let worktree_root = record
        .worktree_root
        .as_deref()
        .unwrap_or(&record.project_root);
    daemons_view_spec(DaemonsViewSpecParams {
        claude_host_argv: readiness.claude_host_argv(),
        rimz_bin,
        workspace_id,
        session_name,
        project_root: &record.project_root,
        worktree_root,
        codex_present,
    })
}

fn effective_background_views(
    workspace_id: &WorkspaceId,
    session_name: &str,
    record: &record::WorkspaceRecord,
    rimz_bin: &Path,
    readiness: &crate::remote_control::ReadinessSnapshot,
    codex_present: bool,
) -> BackgroundViewSpecs {
    BackgroundViewSpecs {
        dashboard: effective_dashboard_view(workspace_id, record, rimz_bin),
        daemons: effective_daemons_spec(
            workspace_id,
            session_name,
            record,
            rimz_bin,
            readiness,
            codex_present,
        )
        .unwrap_or_else(empty_daemons_view),
    }
}

#[cfg(test)]
mod tests;
