use super::*;
use crate::agents::AgentStatus;
use crate::diag::record::{DiagEvent, GateRule};
use crate::sidebar_pane::app::fetch::{FetchHandle, FetchPhase, FetchUpdate, SnapshotSource};
use crate::sidebar_pane::app::fixtures::{serve_config, snapshot, workspace};
use crate::sidebar_pane::app::health::ALERT_AFTER_FAILURES;
use crate::sidebar_pane::app::loop_state::LoopState;
use crate::sidebar_pane::app::view_state::ViewContext;
use crate::sidebar_pane::app::views::ViewsHandle;
use crate::sidebar_pane::pixel::PixelRenderCaps;
use crate::sidebar_pane::render::Alert;
use crate::sidebar_pane::render::PresentationToggles;
use crate::store::snapshot::{AgentCard, RowCard, SidebarStatusCount, SidebarWorktreeGroup};
use crate::{PaneId, RuntimePaths, SidebarInstanceId, WorkspaceId};

fn degraded_health(reason: &str) -> Health {
    Health {
        failure_streak: ALERT_AFTER_FAILURES,
        alert: Some(Alert::active(reason, jiff::Timestamp::now())),
    }
}

fn fixed_time(second: i64) -> jiff::Timestamp {
    jiff::Timestamp::from_second(second).expect("fixed timestamp")
}

fn fetch_failed(reason: &str, committed: &SidebarSnapshot, health: &Health) -> RenderState {
    compute_next_state(
        Err(reason.to_owned()),
        committed,
        health,
        jiff::Timestamp::now(),
    )
}

fn active_alert(health: &Health) -> &Alert {
    health.alert.as_ref().expect("active alert")
}

fn diagnostic_events(sink: &crate::diag::DiagSink) -> Vec<DiagEvent> {
    let path = sink.log_path().unwrap();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => panic!("diagnostic log: {err}"),
    };
    text.lines()
        .map(|line| {
            serde_json::from_str::<crate::diag::record::DiagEnvelope>(line)
                .expect("diagnostic envelope")
                .event
        })
        .collect()
}

fn notification_trace_events(root: &std::path::Path) -> Vec<crate::diag::notify::NotifyTraceEvent> {
    let path =
        crate::StatePaths::class_path(root, crate::disk::paths::Class::Audit, "notify.log.jsonl");
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => panic!("notification trace log: {err}"),
    };
    text.lines()
        .map(|line| {
            serde_json::from_str::<crate::diag::TraceEnvelope<crate::diag::notify::NotifyTraceEvent>>(
                line,
            )
                .expect("notification trace envelope")
                .event
        })
        .collect()
}

fn row_snapshot(ws: &WorkspaceId, status: AgentStatus, focused: bool) -> SidebarSnapshot {
    row_snapshot_at(ws, status, focused, fixed_time(1_700_000_000))
}

fn row_snapshot_at(
    ws: &WorkspaceId,
    status: AgentStatus,
    focused: bool,
    last_activity: jiff::Timestamp,
) -> SidebarSnapshot {
    let pane_id = PaneId::from_parts(crate::MuxName::Tmux, "%1");
    let mut snap = snapshot(ws);
    snap.panes_produced_at_ms = Some(1);
    snap.worktree_groups = vec![SidebarWorktreeGroup {
        stalled_since: None,
        pr_stack: Default::default(),
        key: "/repo/main".to_owned(),
        label: "main".to_owned(),
        label_qualifier: None,
        branch: None,
        kind: crate::store::snapshot::SidebarWorktreeKind::Worktree,
        team: None,
        cohort_effort: None,
        pipeline: None,
        workflows: Vec::new(),
        status_counts: vec![SidebarStatusCount { status, count: 1 }],
        rows: vec![crate::store::snapshot::SidebarRow {
            checkout: None,
            id: "sess-1".to_owned(),
            name: "claude".to_owned(),
            pane: Some(crate::pane::PaneRef::from_id(pane_id.clone())),
            worktree_path: Some("/repo/main".to_owned()),
            worktree_branch: Some("main".to_owned()),
            channel: None,
            lane: None,
            unread: false,
            inactive: false,
            archived: false,
            attention_score: 0,
            attention_at_ms: None,
            last_activity,
            card: RowCard::Agent(std::sync::Arc::new(AgentCard {
                status,
                phase: crate::agents::TurnPhase::Idle,
                ..AgentCard::default()
            })),
        }]
        .into(),
        diff_added: None,
        diff_removed: None,
        commits_ahead: None,
        commits_behind: None,
        trunk: None,
        place: None,
        root_lane: false,
        inactive: None,
        clean: None,
        landed: None,
        trunk_sync: None,
        pr_state: None,
        pr_queue: None,
        pr_conflicting: false,
        ci: None,
        pr_number: None,
        pr_url: None,
    }]
    .into();
    if focused {
        snap.own_view = Some(crate::store::snapshot::SidebarOwnView {
            sibling_count: 2,
            working_pane_ids: vec![pane_id.clone()],
            own_view_is_daemon: false,
        });
        snap.focused_pane = Some(pane_id.clone());
        snap.viewed_panes = vec![pane_id];
    }
    snap
}

#[test]
fn session_focus_without_own_view_is_unseated() {
    let mut snapshot = row_snapshot(&workspace(), AgentStatus::Idle, true);
    snapshot.own_view = None;
    let own = PaneId::from_parts(crate::MuxName::Tmux, "%sidebar");

    assert_eq!(session_focus_baseline(&snapshot, &own), None);
}

#[test]
fn session_focus_with_own_view_is_seated() {
    let snapshot = row_snapshot(&workspace(), AgentStatus::Idle, true);
    let own = PaneId::from_parts(crate::MuxName::Tmux, "%sidebar");

    assert_eq!(
        session_focus_baseline(&snapshot, &own),
        snapshot.focused_pane
    );
}

#[test]
fn child_focus_baseline_selects_the_parent_and_requires_own_view() {
    let mut snapshot = row_snapshot(&workspace(), AgentStatus::Idle, true);
    let parent = snapshot.focused_pane.clone();
    let child = PaneId::from_parts(crate::MuxName::Tmux, "%2");
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)
        [0]
    .as_agent_mut()
    .unwrap()
    .sub_agents
    .push(
        serde_json::from_value(serde_json::json!({
            "id": "child", "kind": "claude", "name": "explorer", "status": "running",
            "last_activity": snapshot.now, "pane": child,
        }))
        .unwrap(),
    );
    snapshot.focused_pane = Some(child);
    let own = PaneId::from_parts(crate::MuxName::Tmux, "%sidebar");
    assert_eq!(session_focus_baseline(&snapshot, &own), parent);
    snapshot.own_view = None;
    assert_eq!(session_focus_baseline(&snapshot, &own), None);
}

fn snapshot_in_group(
    kind: crate::store::snapshot::SidebarWorktreeKind,
    key: &str,
    pane: &str,
    cwd: Option<&str>,
) -> SidebarSnapshot {
    let mut pane_ref =
        crate::pane::PaneRef::from_id(PaneId::from_parts(crate::MuxName::Zellij, pane));
    pane_ref.cwd = cwd.map(ToOwned::to_owned);
    let row = crate::store::snapshot::SidebarRow {
        checkout: None,
        id: pane.to_owned(),
        name: pane.to_owned(),
        pane: Some(pane_ref),
        worktree_path: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: jiff::Timestamp::from_second(1_000).unwrap(),
        card: crate::store::snapshot::RowCard::Process(
            crate::store::snapshot::ProcessCard::default(),
        ),
    };
    let group = SidebarWorktreeGroup {
        stalled_since: None,
        pr_stack: Default::default(),
        key: key.to_owned(),
        label: key.to_owned(),
        label_qualifier: None,
        branch: None,
        kind,
        team: None,
        cohort_effort: None,
        pipeline: None,
        workflows: Vec::new(),
        status_counts: Vec::new(),
        rows: vec![row].into(),
        diff_added: None,
        diff_removed: None,
        commits_ahead: None,
        commits_behind: None,
        trunk: None,
        place: None,
        root_lane: false,
        inactive: None,
        clean: None,
        landed: None,
        trunk_sync: None,
        pr_state: None,
        pr_queue: None,
        pr_conflicting: false,
        ci: None,
        pr_number: None,
        pr_url: None,
    };
    let mut snapshot = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        Vec::new(),
        jiff::Timestamp::from_second(1_000).unwrap(),
    );
    snapshot.panes_produced_at_ms = Some(1);
    snapshot.worktree_groups = vec![group].into();
    snapshot
}

fn runtime_for(ws: &WorkspaceId) -> (tempfile::TempDir, RuntimePaths) {
    let dir = tempfile::TempDir::new().unwrap();
    let runtime = RuntimePaths::under(ws.clone(), dir.path()).expect("runtime");
    runtime.ensure_dirs().expect("runtime dirs");
    (dir, runtime)
}

fn row_unread(snapshot: &SidebarSnapshot) -> bool {
    snapshot.worktree_groups[0].rows[0].unread
}

fn row_unread_by_id(snapshot: &SidebarSnapshot, row_id: &str) -> bool {
    snapshot
        .worktree_groups
        .iter()
        .flat_map(|group| group.rows.iter())
        .find(|row| row.id == row_id)
        .expect("row exists")
        .unread
}

fn row_ids(snapshot: &SidebarSnapshot) -> Vec<String> {
    snapshot
        .worktree_groups
        .iter()
        .flat_map(|group| group.rows.iter())
        .map(|row| row.id.clone())
        .collect()
}

fn set_row_status(snapshot: &mut SidebarSnapshot, row_id: &str, status: AgentStatus) {
    let row = std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .flat_map(|group| std::sync::Arc::make_mut(&mut group.rows).iter_mut())
        .find(|row| row.id == row_id)
        .expect("row exists");
    row.as_agent_mut().expect("agent row").status = status;
}

fn append_agent_row(
    snapshot: &mut SidebarSnapshot,
    row_id: &str,
    raw_pane: &str,
    status: AgentStatus,
    unread: bool,
) {
    let mut row = snapshot.worktree_groups[0].rows[0].clone();
    row.id = row_id.to_owned();
    row.name = row_id.to_owned();
    row.pane = Some(crate::pane::PaneRef::from_id(PaneId::from_parts(
        crate::MuxName::Tmux,
        raw_pane,
    )));
    row.unread = unread;
    row.as_agent_mut().expect("agent row").status = status;
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)
        .push(row);
}

fn set_all_rows_unread(snapshot: &mut SidebarSnapshot) {
    for row in std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .flat_map(|group| std::sync::Arc::make_mut(&mut group.rows).iter_mut())
    {
        row.unread = true;
    }
}

fn set_viewed(snapshot: &mut SidebarSnapshot, viewed: bool) {
    if viewed {
        snapshot.viewed_panes = snapshot
            .focused_pane
            .iter()
            .cloned()
            .chain(
                snapshot
                    .own_view
                    .iter()
                    .flat_map(|view| view.working_pane_ids.iter().take(1).cloned()),
            )
            .take(1)
            .collect();
    } else {
        snapshot.viewed_panes.clear();
    }
}

fn force_tab_dwell_elapsed(harness: &mut ApplyHarness) {
    harness.routed_view(|_, view| {
        view.tab_read_dwell_until =
            Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
    });
}

struct ApplyHarness {
    state: LoopState,
    completion: std::sync::Arc<std::sync::atomic::AtomicBool>,
    views: std::sync::Arc<ViewsHandle>,
    own: PaneId,
}

impl ApplyHarness {
    fn new(ws: &WorkspaceId) -> (tempfile::TempDir, Self) {
        let (dir, runtime) = runtime_for(ws);
        (
            dir,
            Self::for_runtime(ws, runtime, SidebarInstanceId::new()),
        )
    }

    fn for_runtime(
        ws: &WorkspaceId,
        runtime: RuntimePaths,
        instance_id: SidebarInstanceId,
    ) -> Self {
        Self::for_runtime_with_diag(ws, runtime, instance_id, crate::diag::DiagSink::disabled())
    }

    fn for_runtime_with_diag(
        ws: &WorkspaceId,
        runtime: RuntimePaths,
        instance_id: SidebarInstanceId,
        diag: crate::diag::DiagSink,
    ) -> Self {
        let mut config = serve_config(ws);
        config.instance_id = instance_id.clone();
        config.room.mux = crate::MuxName::Tmux;
        let own = PaneId::from_parts(crate::MuxName::Tmux, "%sidebar");
        config.own_pane = own.clone();
        let socket_path =
            runtime.sidebar_host_wake_socket_path(config.room.mux, &config.room.session_name);
        let (observe_tx, _observe_rx) = std::sync::mpsc::sync_channel(64);
        let completion: std::sync::Arc<std::sync::atomic::AtomicBool> = Default::default();
        let mut state = LoopState::new(
            crate::sidebar_pane::app::clock::LoopClock::wall(),
            config,
            None,
            runtime.clone(),
            socket_path,
            diag,
            FetchHandle::new(std::sync::mpsc::channel().0, completion.clone()),
            None,
            observe_tx,
            PixelRenderCaps::default(),
            runtime.clone(),
        );
        state.views.scratch_for_test().1.current = snapshot(ws);
        let views = std::sync::Arc::default();
        state.share_views(std::sync::Arc::clone(&views), 0);
        Self {
            state,
            completion,
            views,
            own,
        }
    }

    /// Deliver a snapshot through the attachment's entry; returns whether the gate rejected it.
    fn apply(&mut self, snapshot: SidebarSnapshot) -> bool {
        self.apply_outcome(FetchUpdate::Snapshot {
            snapshot: Box::new(snapshot),
            phase: FetchPhase::Final,
            source: SnapshotSource::Produced,
        })
    }

    fn apply_outcome(&mut self, outcome: FetchUpdate) -> bool {
        let outcome = match outcome {
            FetchUpdate::Snapshot {
                snapshot,
                phase,
                source,
            } => FetchUpdate::Fold {
                fold: std::sync::Arc::new(super::super::fixtures::fold(
                    *snapshot,
                    Some(&self.own),
                    Vec::new(),
                )),
                phase,
                source,
            },
            outcome => outcome,
        };
        {
            let mut views = self.views.lock();
            views.publish(outcome.clone(), std::time::Instant::now());
        }
        self.completion
            .store(outcome.is_final(), std::sync::atomic::Ordering::Release);
        let rejected = self.state.apply_latest_snapshot(outcome);
        self.state.pane.effects.flush();
        rejected
    }

    fn fail(&mut self, reason: &str) -> bool {
        self.apply_outcome(FetchUpdate::Failed {
            error: reason.to_owned(),
        })
    }

    /// The view this pane's next painted fold borrows, routed and made as that borrow would.
    fn routed_view<T>(&mut self, access: impl FnOnce(&mut ViewState, &mut ViewContext) -> T) -> T {
        let now = std::time::Instant::now();
        let mut views = self.views.lock();
        let (_, entry) = views.presentation(&self.own, now, false);
        let context = entry
            .context
            .get_or_insert_with(|| ViewContext::new(self.state.views.mirror().clone(), now));
        access(&mut entry.state, context)
    }
}

impl std::ops::Deref for ApplyHarness {
    type Target = LoopState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl std::ops::DerefMut for ApplyHarness {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.state
    }
}

fn two_pane_snapshot(ws: &WorkspaceId, active: PaneId) -> (SidebarSnapshot, PaneId, PaneId) {
    let first = PaneId::from_parts(crate::MuxName::Tmux, "%1");
    let second = PaneId::from_parts(crate::MuxName::Tmux, "%2");
    let mut snap = row_snapshot(ws, crate::agents::AgentStatus::Running, false);
    let mut second_row = snap.worktree_groups[0].rows[0].clone();
    second_row.id = "sess-2".to_owned();
    second_row.name = "codex".to_owned();
    second_row.pane = Some(crate::pane::PaneRef::from_id(second.clone()));
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut snap.worktree_groups)[0].rows)
        .push(second_row);
    std::sync::Arc::make_mut(&mut snap.worktree_groups)[0].status_counts[0].count = 2;
    snap.own_view = Some(crate::store::snapshot::SidebarOwnView {
        sibling_count: 2,
        working_pane_ids: vec![first.clone(), second.clone()],
        own_view_is_daemon: false,
    });
    snap.focused_pane = Some(active.clone());
    snap.viewed_panes = vec![active];
    (snap, first, second)
}

#[test]
fn cwd_flap_within_one_group_is_not_a_migration() {
    use crate::store::snapshot::SidebarWorktreeKind::External;
    // The pane stays in the `external` group while its cwd flaps between two
    // out-of-project paths — a cwd change, not a row moving between groups.
    let prev = snapshot_in_group(External, "external", "terminal_1", Some("/tmp/a"));
    let next = snapshot_in_group(External, "external", "terminal_1", Some("/tmp/b"));

    assert!(diff_group_migrations(&prev, &next).is_empty());
}

#[test]
fn newborn_worktree_settle_with_stable_cwd_is_not_a_migration() {
    use crate::store::snapshot::SidebarWorktreeKind::{External, Worktree};
    // The pane is born in `external` before the worktree backing resolves, then
    // reclassifies to `worktree` while its cwd was the worktree dir all along.
    let prev = snapshot_in_group(External, "external", "terminal_1", Some("/repo/feature"));
    let next = snapshot_in_group(
        Worktree,
        "/repo/feature",
        "terminal_1",
        Some("/repo/feature"),
    );

    assert!(diff_group_migrations(&prev, &next).is_empty());
}

#[test]
fn moving_between_groups_records_one_migration() {
    let prev = snapshot_in_group(
        crate::store::snapshot::SidebarWorktreeKind::External,
        "external",
        "terminal_1",
        Some("/tmp/a"),
    );
    let next = snapshot_in_group(
        crate::store::snapshot::SidebarWorktreeKind::Worktree,
        "/repo/feature",
        "terminal_1",
        Some("/repo/feature"),
    );

    assert!(matches!(
        diff_group_migrations(&prev, &next).as_slice(),
        [DiagEvent::GroupMigration { pane_id, .. }] if pane_id.raw() == "terminal_1"
    ));
}

#[test]
fn diagnostics_record_group_migrations() {
    let ws = workspace();
    let prev = snapshot_in_group(
        crate::store::snapshot::SidebarWorktreeKind::External,
        "external",
        "terminal_1",
        Some("/tmp/a"),
    );
    let next = snapshot_in_group(
        crate::store::snapshot::SidebarWorktreeKind::Worktree,
        "/repo/feature",
        "terminal_1",
        Some("/repo/feature"),
    );
    let held_gate = GateState {
        reject_streak: 1,
        rejecting_since: Some(fixed_time(1_700_000_000)),
        spend_carry: super::super::gate::SpendCarryEpisodes::default(),
        rule: Some(GateRule::EmptyStampedFrame),
    };
    let active_health = Health {
        failure_streak: ALERT_AFTER_FAILURES,
        alert: Some(Alert::active("snapshot failed", fixed_time(1_700_000_000))),
    };

    let diagnostics_dir = tempfile::tempdir().unwrap();
    let diagnostics_sink = crate::diag::DiagSink::under(
        diagnostics_dir.path().to_path_buf(),
        ws.clone(),
        "rimz-test",
        None,
    );
    emit_diagnostics(
        &diagnostics_sink,
        fetch_diagnostics(FetchDiagnostics {
            prev_snapshot: &prev,
            incoming_panes_produced_at_ms: next.panes_produced_at_ms,
            next_snapshot: &next,
            prev_health: &Health::default(),
            next_health: &active_health,
            prev_gate: &GateState::default(),
            next_gate: &held_gate,
            fetch_failure: Some("pane discovery failed".to_owned()),
            rejected: true,
            released_via_escape_hatch: false,
            now: fixed_time(1_700_000_000),
        }),
    );
    let events = diagnostic_events(&diagnostics_sink);

    assert!(
        events
            .iter()
            .any(|event| matches!(event, DiagEvent::FetchFailure { .. }))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, DiagEvent::GateHold { .. }))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, DiagEvent::HealthAlert { .. }))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, DiagEvent::GroupMigration { .. }))
    );
}

#[test]
fn compute_next_state_keeps_frame_and_tracks_refresh_health() {
    let ws = workspace();
    let committed = snapshot(&ws);
    let ok = compute_next_state(
        Ok(snapshot(&ws)),
        &committed,
        &Health::default(),
        jiff::Timestamp::now(),
    );
    assert!(ok.health.alert.is_none());
    assert_eq!(ok.health.failure_streak, 0);
    assert_eq!(ok.snapshot.workspace_id, ws);

    let previous = snapshot(&ws);
    let first_failure = fetch_failed("store not found", &previous, &Health::default());
    assert!(first_failure.health.alert.is_none());
    assert_eq!(first_failure.health.failure_streak, 1);
    assert_eq!(first_failure.snapshot.workspace_id, previous.workspace_id);

    let second_failure = fetch_failed(
        "store not found",
        &first_failure.snapshot,
        &first_failure.health,
    );
    let alert = active_alert(&second_failure.health);
    assert!(alert.reason.contains("snapshot failed"));
    assert!(alert.reason.contains("store not found"));

    let armed = degraded_health("snapshot failed: first");
    let first_since = armed.alert.as_ref().unwrap().since;
    let still_degraded = fetch_failed("second", &previous, &armed);
    let alert = still_degraded.health.alert.expect("still degraded");
    assert_eq!(alert.since, first_since, "since must remain pinned");
    assert!(alert.reason.contains("second"));

    let recovered =
        compute_next_state(Ok(snapshot(&ws)), &previous, &armed, jiff::Timestamp::now());
    assert!(
        recovered.health.alert.is_none(),
        "recovery clears the refresh alert rather than keeping a recovered indicator"
    );
    assert_eq!(recovered.health.failure_streak, 0);
}

#[test]
fn hook_drainer_outage_leaves_refresh_health_and_search_draft_alone() {
    use crate::store::snapshot::{HookDrainerOutage, HookDrainerOutageAgent};

    for source in [SnapshotSource::Cached, SnapshotSource::Produced] {
        let mut fetched = snapshot(&workspace());
        fetched.now = fixed_time(1_700_000_040);
        fetched.hook_drainer_outage = Some(HookDrainerOutage {
            since: fixed_time(1_700_000_000),
            agents: vec![HookDrainerOutageAgent {
                agent_kind: crate::ids::AgentKind::new_unchecked("claude"),
                agent_name: Some("coder".into()),
            }],
        });
        let mut context = ViewContext::new(snapshot(&workspace()), std::time::Instant::now());
        let mut ui = ViewState {
            toggles: PresentationToggles {
                search_draft: Some("cod".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let update = |snapshot: SidebarSnapshot| FetchUpdate::Snapshot {
            snapshot: Box::new(snapshot),
            phase: FetchPhase::Final,
            source,
        };
        let (_, rejected, diagnostics) =
            context.commit_fetch(update(fetched.clone()), &mut ui, &[], fetched.now);
        assert!(!rejected);
        assert!(context.current.hook_drainer_outage.is_some());
        assert!(context.health.alert.is_none());
        assert_eq!(ui.toggles.search_draft.as_deref(), Some("cod"));
        assert!(
            !diagnostics
                .iter()
                .any(|event| matches!(event, DiagEvent::HealthAlert { .. }))
        );

        fetched.hook_drainer_outage = None;
        fetched.now += jiff::SignedDuration::from_secs(10);
        context.commit_fetch(update(fetched), &mut ui, &[], fixed_time(1_700_000_050));
        assert!(context.current.hook_drainer_outage.is_none());
        assert!(context.health.alert.is_none());
    }
}

#[test]
fn accepted_final_then_failed_final_keeps_rendered_facts() {
    let ws = workspace();
    let (_dir, mut h) = ApplyHarness::new(&ws);
    let mut accepted = row_snapshot(&ws, AgentStatus::Waiting, false);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut accepted.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    append_agent_row(&mut accepted, "sess-2", "%2", AgentStatus::Running, false);

    h.apply(accepted);
    let rows = row_ids(h.state.views.mirror());
    let unread = h
        .state
        .views
        .mirror()
        .rows()
        .map(|row| row.unread)
        .collect::<Vec<_>>();
    let statuses = h
        .state
        .views
        .mirror()
        .rows()
        .map(|row| row.status())
        .collect::<Vec<_>>();
    let gate_held = h.pane.ui.gate_held;

    h.fail("store not found");

    assert_eq!(row_ids(h.state.views.mirror()), rows);
    assert_eq!(
        h.state
            .views
            .mirror()
            .rows()
            .map(|row| row.unread)
            .collect::<Vec<_>>(),
        unread
    );
    assert_eq!(
        h.state
            .views
            .mirror()
            .rows()
            .map(|row| row.status())
            .collect::<Vec<_>>(),
        statuses
    );
    assert_eq!(h.inspect_view(|_, view| view.health.failure_streak), 1);
    assert_eq!(h.pane.ui.gate_held, gate_held);
}

#[test]
fn interim_success_does_not_recover_health_and_final_failure_advances_once() {
    let ws = workspace();
    let (_dir, mut h) = ApplyHarness::new(&ws);
    h.routed_view(|_, view| view.health = degraded_health("snapshot failed: first"));

    h.apply_outcome(FetchUpdate::Snapshot {
        snapshot: Box::new(row_snapshot(&ws, AgentStatus::Running, false)),
        phase: FetchPhase::Interim,
        source: SnapshotSource::Cached,
    });
    let health = h.inspect_view(|_, view| view.health.clone());
    assert_eq!(health.failure_streak, ALERT_AFTER_FAILURES);
    assert!(health.alert.is_some());

    h.fail("produce failed");

    let health = h.inspect_view(|_, view| view.health.clone());
    assert_eq!(health.failure_streak, ALERT_AFTER_FAILURES + 1);
    let alert = active_alert(&health);
    assert!(alert.reason.contains("produce failed"));
}

#[test]
fn focused_read_clear_survives_failure_without_duplicate_trace() {
    let ws = workspace();
    let (dir, runtime) = runtime_for(&ws);
    let instance_id = SidebarInstanceId::new();
    let diag = crate::diag::DiagSink::under(
        dir.path().to_path_buf(),
        ws.clone(),
        "rimz-test",
        Some(instance_id.clone()),
    );
    let mut h = ApplyHarness::for_runtime_with_diag(&ws, runtime, instance_id, diag.clone());
    let mut focused = row_snapshot(&ws, AgentStatus::Waiting, true);
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut focused.worktree_groups)[0].rows)
        [0]
    .unread = true;

    h.apply_outcome(FetchUpdate::Snapshot {
        snapshot: Box::new(focused),
        phase: FetchPhase::Final,
        source: SnapshotSource::Produced,
    });
    assert!(!row_unread(h.state.views.mirror()));
    assert_eq!(
        notification_trace_events(dir.path())
            .iter()
            .filter(|event| matches!(
                event,
                crate::diag::notify::NotifyTraceEvent::UnreadCleared { .. }
            ))
            .count(),
        1
    );

    h.fail("store not found");

    assert!(!row_unread(h.state.views.mirror()));
    assert_eq!(
        notification_trace_events(dir.path())
            .iter()
            .filter(|event| matches!(
                event,
                crate::diag::notify::NotifyTraceEvent::UnreadCleared { .. }
            ))
            .count(),
        1
    );
}

#[test]
fn cold_start_failure_uses_snapshot_builder_defaults() {
    let ws = workspace();
    let committed =
        SidebarSnapshot::build_with_agents(ws.clone(), Vec::new(), Timestamp::UNIX_EPOCH);
    let failed = fetch_failed("store not found", &committed, &Health::default());
    let expected = SidebarSnapshot::build_with_agents(ws, Vec::new(), failed.snapshot.now);

    assert_eq!(
        serde_json::to_value(&failed.snapshot).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
}

#[test]
fn focus_writes_read_receipt_and_clears_current_unread_row() {
    let ws = workspace();
    let (_dir, runtime) = runtime_for(&ws);
    let instance_a = SidebarInstanceId::new();
    let mut a = ApplyHarness::for_runtime(&ws, runtime.clone(), instance_a.clone());
    let mut focused = row_snapshot_at(&ws, AgentStatus::Success, true, fixed_time(1_700_000_000));
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut focused.worktree_groups)[0].rows)
        [0]
    .unread = true;

    a.apply(focused);
    assert!(
        runtime.read_marks_path().exists(),
        "a focused unread row writes a read receipt"
    );
    assert!(!row_unread(a.state.views.mirror()));
}

#[test]
fn viewed_child_focus_leaves_parent_unread_without_a_receipt() {
    let ws = workspace();
    let (_dir, runtime) = runtime_for(&ws);
    let instance = SidebarInstanceId::new();
    let mut harness = ApplyHarness::for_runtime(&ws, runtime.clone(), instance.clone());
    let mut snapshot = row_snapshot_at(&ws, AgentStatus::Success, true, fixed_time(1_700_000_000));
    let child = PaneId::from_parts(crate::MuxName::Tmux, "%2");
    let row = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0];
    row.unread = true;
    row.as_agent_mut().unwrap().sub_agents.push(
        serde_json::from_value(serde_json::json!({
            "id": "child", "kind": "claude", "name": "explorer", "status": "running",
            "last_activity": snapshot.now, "pane": child,
        }))
        .unwrap(),
    );
    snapshot.focused_pane = Some(child.clone());
    snapshot.viewed_panes = vec![child];
    harness.apply(snapshot);
    assert!(row_unread(harness.state.views.mirror()));
    assert!(!runtime.read_marks_path().exists());
}

#[test]
fn focusing_waiting_child_answering_pane_writes_parent_read_receipt_for_any_episode() {
    use crate::agents::{DelegatedWait, DelegatedWaitStart};
    for (label, overlay_raised_at) in [
        ("delegated_wait_episode", None),
        ("prior_parent_episode", Some(fixed_time(1_699_999_990))),
    ] {
        let ws = workspace();
        let (_dir, runtime) = runtime_for(&ws);
        let instance = SidebarInstanceId::new();
        let mut harness = ApplyHarness::for_runtime(&ws, runtime.clone(), instance);
        let mut snapshot =
            row_snapshot_at(&ws, AgentStatus::Waiting, true, fixed_time(1_700_000_000));
        let child = PaneId::from_parts(crate::MuxName::Tmux, "%2");
        let row = &mut std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )[0];
        row.unread = true;
        let card = row.as_agent_mut().unwrap();
        card.overlay_raised_at = overlay_raised_at;
        card.delegated_wait = Some(DelegatedWait {
            child_id: "child".to_owned(),
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            handle: "scout".to_owned(),
            pane: Some(child.clone()),
            start: DelegatedWaitStart::Fixed(fixed_time(1_700_000_000)),
            detail: None,
            own_turn_running: false,
        });
        card.sub_agents.push(
            serde_json::from_value(serde_json::json!({
                "id": "child", "kind": "claude", "name": "scout", "status": "waiting",
                "last_activity": snapshot.now, "pane": child,
            }))
            .unwrap(),
        );
        snapshot
            .own_view
            .as_mut()
            .unwrap()
            .working_pane_ids
            .push(child.clone());
        snapshot.focused_pane = Some(child.clone());
        snapshot.viewed_panes = vec![child];
        harness.apply(snapshot);
        assert!(
            runtime.read_marks_path().exists(),
            "{label}: focusing the answering pane must write the parent's read receipt"
        );
        assert!(
            !row_unread(harness.state.views.mirror()),
            "{label}: focusing the answering pane must mark the parent read"
        );
    }
}

#[test]
fn focused_parent_pane_keeps_delegated_wait_unread_and_emits_notification() {
    use crate::agents::{DelegatedWait, DelegatedWaitStart};
    use crate::config::NotificationsPrefs;
    use crate::sidebar::notify::NotificationState;
    use crate::sidebar::unread::UnreadEpisodes;

    let ws = workspace();
    let (_dir, runtime) = runtime_for(&ws);
    UnreadEpisodes::materialize(&runtime).unwrap();

    let wait_at = fixed_time(1_700_000_000);
    let mut base = row_snapshot_at(&ws, AgentStatus::Waiting, true, wait_at);
    base.now = wait_at;
    let child = PaneId::from_parts(crate::MuxName::Tmux, "%2");
    {
        let row = &mut std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut base.worktree_groups)[0].rows,
        )[0];
        let card = row.as_agent_mut().unwrap();
        card.delegated_wait = Some(DelegatedWait {
            child_id: "child".to_owned(),
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            handle: "scout".to_owned(),
            pane: Some(child.clone()),
            start: DelegatedWaitStart::Fixed(wait_at),
            detail: Some("Bash: git status".to_owned()),
            own_turn_running: false,
        });
        card.sub_agents.push(
            serde_json::from_value(serde_json::json!({
                "id": "child", "kind": "claude", "name": "scout", "status": "waiting",
                "last_activity": wait_at, "pane": child,
            }))
            .unwrap(),
        );
    }

    let prefs = NotificationsPrefs {
        enabled: true,
        coalesce_ms: 1_000,
        ..NotificationsPrefs::default()
    };
    let mut notify = NotificationState::default();

    let mut fold_one = base.clone();
    let open = crate::sidebar::engine::reconcile_final_fold(&runtime, &mut fold_one);
    assert_eq!(open.opened.len(), 1);
    assert!(!open.opened[0].focused);
    assert!(row_unread(&fold_one));
    let now_ms = wait_at.as_millisecond() as u64;
    assert!(
        notify
            .evaluate(&fold_one, &open.opened, &prefs, now_ms)
            .is_empty(),
        "coalesce window holds the notification before flushing"
    );

    // Parent tab's renderer folds the snapshot while focus stays on the parent's own pane.
    let mut harness = ApplyHarness::for_runtime(&ws, runtime.clone(), SidebarInstanceId::new());
    harness.apply(fold_one);
    assert!(
        crate::sidebar::read_marks::ReadMarks::load(&runtime)
            .cleared_at_ms("sess-1")
            .is_none(),
        "focusing the parent's own pane must not write a receipt while a launched child waits"
    );
    assert!(
        row_unread(harness.state.views.mirror()),
        "parent row must stay unread locally while its answering pane is unfocused"
    );

    let mut fold_two = base;
    fold_two.now = fixed_time(1_700_000_001);
    let settled = crate::sidebar::engine::reconcile_final_fold(&runtime, &mut fold_two);
    assert!(
        row_unread(&fold_two),
        "host fold must keep the parent unread until its answering pane is visited"
    );
    let emitted = notify.evaluate(&fold_two, &settled.opened, &prefs, now_ms + 1_000);
    assert_eq!(
        emitted.len(),
        1,
        "notification must flush after the coalesce window while the parent's own pane is focused"
    );
    assert_eq!(emitted[0].body, "@scout: Bash: git status");
}

#[test]
fn tab_dwell_keys_delegated_wait_receipt_on_answering_pane_only() {
    use crate::agents::{DelegatedWait, DelegatedWaitStart};

    let ws = workspace();
    let child = PaneId::from_parts(crate::MuxName::Tmux, "%9");
    let wait_at = fixed_time(1_700_000_000);
    let attach_delegated_wait = |snap: &mut SidebarSnapshot| {
        let row = &mut std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snap.worktree_groups)[0].rows,
        )[0];
        let card = row.as_agent_mut().unwrap();
        card.status = AgentStatus::Waiting;
        card.delegated_wait = Some(DelegatedWait {
            child_id: "child".to_owned(),
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            handle: "scout".to_owned(),
            pane: Some(child.clone()),
            start: DelegatedWaitStart::Fixed(wait_at),
            detail: Some("Bash: git status".to_owned()),
            own_turn_running: false,
        });
        card.sub_agents.push(
            serde_json::from_value(serde_json::json!({
                "id": "child", "kind": "claude", "name": "scout", "status": "waiting",
                "last_activity": wait_at, "pane": child,
            }))
            .unwrap(),
        );
    };

    // Dwelling on the parent's tab (focused on sibling `%2`) must not clear the
    // parent row whose answering pane `%9` lives in another tab.
    {
        let (_dir, runtime) = runtime_for(&ws);
        let mut harness = ApplyHarness::for_runtime(&ws, runtime.clone(), SidebarInstanceId::new());
        let (mut background, _, second) =
            two_pane_snapshot(&ws, PaneId::from_parts(crate::MuxName::Tmux, "%2"));
        attach_delegated_wait(&mut background);
        set_all_rows_unread(&mut background);
        set_viewed(&mut background, false);
        harness.apply(background);

        let (mut viewed, _, _) = two_pane_snapshot(&ws, second);
        attach_delegated_wait(&mut viewed);
        set_all_rows_unread(&mut viewed);
        harness.apply(viewed.clone());

        force_tab_dwell_elapsed(&mut harness);
        harness.apply(viewed);

        assert!(
            row_unread_by_id(harness.state.views.mirror(), "sess-1"),
            "dwelling on the parent's tab must leave a pane-backed delegated wait unread"
        );
        assert!(!row_unread_by_id(harness.state.views.mirror(), "sess-2"));
        let marks = crate::sidebar::read_marks::ReadMarks::load(&runtime);
        assert!(
            marks.cleared_at_ms("sess-1").is_none(),
            "parent's tab dwell must write no read receipt while the child answers elsewhere"
        );
        assert!(marks.cleared_at_ms("sess-2").is_some());
    }

    // Dwelling on the tab that hosts the answering pane `%9` (with sibling `%2`
    // focused) writes the parent's read receipt and clears its unread mark.
    {
        let (_dir, runtime) = runtime_for(&ws);
        let mut harness = ApplyHarness::for_runtime(&ws, runtime.clone(), SidebarInstanceId::new());
        let (mut background, _, second) =
            two_pane_snapshot(&ws, PaneId::from_parts(crate::MuxName::Tmux, "%2"));
        attach_delegated_wait(&mut background);
        background.own_view.as_mut().unwrap().working_pane_ids =
            vec![second.clone(), child.clone()];
        set_all_rows_unread(&mut background);
        set_viewed(&mut background, false);
        harness.apply(background);

        let (mut viewed, _, _) = two_pane_snapshot(&ws, second.clone());
        attach_delegated_wait(&mut viewed);
        viewed.own_view.as_mut().unwrap().working_pane_ids = vec![second, child];
        set_all_rows_unread(&mut viewed);
        harness.apply(viewed.clone());

        force_tab_dwell_elapsed(&mut harness);
        harness.apply(viewed);

        assert!(
            !row_unread_by_id(harness.state.views.mirror(), "sess-1"),
            "dwelling on the answering pane's tab must clear the parent's unread mark"
        );
        let marks = crate::sidebar::read_marks::ReadMarks::load(&runtime);
        assert!(marks.cleared_at_ms("sess-1").is_some());
    }
}

#[test]
fn provider_native_delegated_wait_reads_on_parent_pane_focus_and_tab_dwell() {
    use crate::agents::{DelegatedWait, DelegatedWaitStart};

    let ws = workspace();
    let wait_at = fixed_time(1_700_000_000);
    let attach_native_wait = |snap: &mut SidebarSnapshot| {
        let row = &mut std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snap.worktree_groups)[0].rows,
        )[0];
        let card = row.as_agent_mut().unwrap();
        card.status = AgentStatus::Waiting;
        card.delegated_wait = Some(DelegatedWait {
            child_id: "native-child".to_owned(),
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            handle: "explorer".to_owned(),
            pane: None,
            start: DelegatedWaitStart::Fixed(wait_at),
            detail: Some("Bash: ls".to_owned()),
            own_turn_running: false,
        });
    };

    // Focusing the parent's pane clears a provider-native delegated wait (whose answering pane is
    // the parent's pane).
    {
        let (_dir, runtime) = runtime_for(&ws);
        let mut harness = ApplyHarness::for_runtime(&ws, runtime.clone(), SidebarInstanceId::new());
        let mut snap = row_snapshot_at(&ws, AgentStatus::Waiting, true, wait_at);
        attach_native_wait(&mut snap);
        set_all_rows_unread(&mut snap);
        harness.apply(snap);
        assert!(!row_unread(harness.state.views.mirror()));
        assert!(
            crate::sidebar::read_marks::ReadMarks::load(&runtime)
                .cleared_at_ms("sess-1")
                .is_some()
        );
    }

    // Dwelling on the parent's tab clears a provider-native delegated wait too.
    {
        let (_dir, runtime) = runtime_for(&ws);
        let mut harness = ApplyHarness::for_runtime(&ws, runtime.clone(), SidebarInstanceId::new());
        let (mut background, _, second) =
            two_pane_snapshot(&ws, PaneId::from_parts(crate::MuxName::Tmux, "%2"));
        attach_native_wait(&mut background);
        set_all_rows_unread(&mut background);
        set_viewed(&mut background, false);
        harness.apply(background);

        let (mut viewed, _, _) = two_pane_snapshot(&ws, second);
        attach_native_wait(&mut viewed);
        set_all_rows_unread(&mut viewed);
        harness.apply(viewed.clone());

        force_tab_dwell_elapsed(&mut harness);
        harness.apply(viewed);
        assert!(!row_unread_by_id(harness.state.views.mirror(), "sess-1"));
        assert!(
            crate::sidebar::read_marks::ReadMarks::load(&runtime)
                .cleared_at_ms("sess-1")
                .is_some()
        );
    }
}

#[test]
fn refreshed_delegated_wait_does_not_rewrite_read_marks_while_answering_pane_is_focused() {
    use crate::agents::{DelegatedWait, DelegatedWaitStart};
    use crate::sidebar::read_marks::{ReadMarks, write_read_marks};

    let ws = workspace();
    let (_dir, runtime) = runtime_for(&ws);
    let last_activity = fixed_time(1_700_000_000);
    let refreshed_at = fixed_time(1_700_000_050);
    write_read_marks(
        &runtime,
        [String::from("sess-1")],
        last_activity.as_millisecond(),
    )
    .unwrap();
    let marks = ReadMarks::load(&runtime);

    let mut snap = row_snapshot_at(&ws, AgentStatus::Waiting, true, last_activity);
    let child = PaneId::from_parts(crate::MuxName::Tmux, "%2");
    let row = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snap.worktree_groups)[0].rows,
    )[0];
    row.unread = false;
    row.as_agent_mut().unwrap().delegated_wait = Some(DelegatedWait {
        child_id: "agy-child".to_owned(),
        kind: crate::ids::AgentKind::new_unchecked("antigravity"),
        handle: "scout".to_owned(),
        pane: Some(child),
        start: DelegatedWaitStart::Refreshed(refreshed_at),
        detail: None,
        own_turn_running: false,
    });

    let clear = read_receipt_for_row(
        &snap,
        Some("sess-1"),
        UnreadClearCause::Focus,
        &marks,
        refreshed_at,
    );
    assert!(
        clear.ids.is_empty(),
        "an advancing Refreshed wait must not rewrite read marks while already read: {clear:?}"
    );
}

#[test]
fn focusing_shared_answering_pane_marks_both_promoted_parent_and_waiting_grandchild_read() {
    use crate::agents::{DelegatedWait, DelegatedWaitStart};

    let ws = workspace();
    let now = fixed_time(1_700_000_000);
    let child_pane = PaneId::from_parts(crate::MuxName::Tmux, "%1");
    let grandchild_pane = PaneId::from_parts(crate::MuxName::Tmux, "%2");

    let make_row = |id: &str, pane: &PaneId, delegated: bool| {
        let mut card = AgentCard {
            status: AgentStatus::Waiting,
            phase: crate::agents::TurnPhase::Idle,
            ..AgentCard::default()
        };
        if delegated {
            card.delegated_wait = Some(DelegatedWait {
                child_id: "grandchild".to_owned(),
                kind: crate::ids::AgentKind::new_unchecked("claude"),
                handle: "grandchild".to_owned(),
                pane: Some(grandchild_pane.clone()),
                start: DelegatedWaitStart::Fixed(now),
                detail: Some("Bash: echo hi".to_owned()),
                own_turn_running: false,
            });
            card.sub_agents.push(
                serde_json::from_value(serde_json::json!({
                    "id": "grandchild", "kind": "claude", "name": "grandchild",
                    "status": "waiting", "last_activity": now, "pane": grandchild_pane,
                }))
                .unwrap(),
            );
        }
        crate::store::snapshot::SidebarRow {
            checkout: None,
            id: id.to_owned(),
            name: "claude".to_owned(),
            pane: Some(crate::pane::PaneRef::from_id(pane.clone())),
            worktree_path: Some("/repo/main".to_owned()),
            worktree_branch: Some("main".to_owned()),
            channel: None,
            lane: None,
            unread: true,
            inactive: false,
            archived: false,
            attention_score: 0,
            attention_at_ms: None,
            last_activity: now,
            card: RowCard::Agent(std::sync::Arc::new(card)),
        }
    };

    for (order_label, listing_first) in [("listing_first", true), ("grandchild_first", false)] {
        let (_dir, runtime) = runtime_for(&ws);
        let mut harness = ApplyHarness::for_runtime(&ws, runtime.clone(), SidebarInstanceId::new());
        let mut snap = row_snapshot_at(&ws, AgentStatus::Waiting, true, now);
        let rows = if listing_first {
            vec![
                make_row("child", &child_pane, true),
                make_row("grandchild", &grandchild_pane, false),
            ]
        } else {
            vec![
                make_row("grandchild", &grandchild_pane, false),
                make_row("child", &child_pane, true),
            ]
        };
        std::sync::Arc::make_mut(&mut snap.worktree_groups)[0].rows = rows.into();
        snap.own_view = Some(crate::store::snapshot::SidebarOwnView {
            sibling_count: 3,
            working_pane_ids: vec![child_pane.clone(), grandchild_pane.clone()],
            own_view_is_daemon: false,
        });
        snap.focused_pane = Some(grandchild_pane.clone());
        snap.viewed_panes = vec![grandchild_pane.clone()];

        harness.apply(snap);
        assert!(
            !row_unread_by_id(harness.state.views.mirror(), "child"),
            "{order_label}: promoted listing row must be marked read when %2 is focused"
        );
        assert!(
            !row_unread_by_id(harness.state.views.mirror(), "grandchild"),
            "{order_label}: grandchild row must be marked read when %2 is focused"
        );
        let marks = crate::sidebar::read_marks::ReadMarks::load(&runtime);
        assert!(
            marks.cleared_at_ms("child").is_some(),
            "{order_label}: promoted listing row must receive a read receipt"
        );
        assert!(
            marks.cleared_at_ms("grandchild").is_some(),
            "{order_label}: grandchild row must receive a read receipt"
        );
    }
}

#[test]
fn focused_read_clear_keeps_live_rank_when_unread_clears() {
    let ws = workspace();
    let (_dir, mut a) = ApplyHarness::new(&ws);
    let (mut painted, first, _) =
        two_pane_snapshot(&ws, PaneId::from_parts(crate::MuxName::Tmux, "%1"));
    set_row_status(&mut painted, "sess-1", AgentStatus::Success);
    set_row_status(&mut painted, "sess-2", AgentStatus::Waiting);
    let mut background = painted.clone();
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut background.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    set_viewed(&mut background, false);
    // The client's view painted this tab before it left: its return is a switch in.
    a.apply(painted);

    a.apply(background);
    assert_eq!(row_ids(a.state.views.mirror()), vec!["sess-2", "sess-1"]);

    let (mut viewed, _, _) = two_pane_snapshot(&ws, first.clone());
    set_row_status(&mut viewed, "sess-1", AgentStatus::Success);
    set_row_status(&mut viewed, "sess-2", AgentStatus::Waiting);
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut viewed.worktree_groups)[0].rows)
        [0]
    .unread = true;
    a.apply(viewed.clone());

    assert_eq!(
        row_ids(a.state.views.mirror()),
        vec!["sess-2", "sess-1"],
        "clearing unread keeps the focused row in live time/status rank"
    );
    assert!(!row_unread_by_id(a.state.views.mirror(), "sess-1"));
    assert_eq!(
        a.inspect_view(|ui, _| ui.selected_index),
        Some(1),
        "selection re-anchors to the focused row's ranked position"
    );

    let mut settled = viewed;
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut settled.worktree_groups)[0].rows)
        [0]
    .unread = false;
    // The switch in has painted, which ends its arrival hold, and the freeze has run out.
    a.routed_view(|ui, _| {
        ui.arrival_pending = false;
        ui.freeze.as_mut().expect("hold armed").armed_ms =
            jiff::Timestamp::now().as_millisecond() - 5_001;
    });
    a.apply(settled);

    assert_eq!(
        row_ids(a.state.views.mirror()),
        vec!["sess-2", "sess-1"],
        "after the hold expires the live rank stays unchanged"
    );
    assert_eq!(
        a.inspect_view(|ui, _| ui.selected_index),
        Some(1),
        "selection follows the same pane"
    );
}

#[test]
fn focus_clears_sticky_unread_after_status_returns_to_running() {
    let ws = workspace();
    let (_dir, runtime) = runtime_for(&ws);
    let instance_a = SidebarInstanceId::new();
    let mut a = ApplyHarness::for_runtime(&ws, runtime.clone(), instance_a.clone());
    let mut focused = row_snapshot_at(&ws, AgentStatus::Running, true, fixed_time(1_700_000_100));
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut focused.worktree_groups)[0].rows)
        [0]
    .unread = true;

    a.apply(focused);

    assert!(
        runtime.read_marks_path().exists(),
        "viewing a sticky unread row writes a read receipt even after status recovery"
    );
    assert!(!row_unread(a.state.views.mirror()));
}

#[test]
fn background_register_pane_does_not_focus_clear_until_viewed() {
    let ws = workspace();
    let (_dir, runtime) = runtime_for(&ws);
    let instance_a = SidebarInstanceId::new();
    let mut a = ApplyHarness::for_runtime(&ws, runtime.clone(), instance_a.clone());
    let read_marks = runtime.read_marks_path();
    let mut background =
        row_snapshot_at(&ws, AgentStatus::Waiting, true, fixed_time(1_700_000_000));
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut background.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    background.viewed_panes.clear();

    a.apply(background);

    assert!(row_unread(a.state.views.mirror()));
    assert!(
        !read_marks.exists(),
        "a background register pane must not write a focus receipt until viewed"
    );

    let mut viewed = row_snapshot_at(&ws, AgentStatus::Waiting, true, fixed_time(1_700_000_000));
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut viewed.worktree_groups)[0].rows)
        [0]
    .unread = true;
    a.apply(viewed);

    assert!(
        read_marks.exists(),
        "viewing the register pane writes the normal focus receipt"
    );
    assert!(!row_unread(a.state.views.mirror()));
}

#[test]
fn tab_switch_in_arms_sibling_read_dwell() {
    let ws = workspace();
    let (_dir, runtime) = runtime_for(&ws);
    let instance_a = SidebarInstanceId::new();
    let mut a = ApplyHarness::for_runtime(&ws, runtime.clone(), instance_a);
    let (painted, first, _) =
        two_pane_snapshot(&ws, PaneId::from_parts(crate::MuxName::Tmux, "%1"));
    let mut background = painted.clone();
    set_all_rows_unread(&mut background);
    set_viewed(&mut background, false);
    // The client's view painted this tab before it left: its return is a switch in.
    a.apply(painted);

    a.apply(background);

    assert!(row_unread_by_id(a.state.views.mirror(), "sess-1"));
    assert!(row_unread_by_id(a.state.views.mirror(), "sess-2"));

    let (mut viewed, _, _) = two_pane_snapshot(&ws, first);
    set_all_rows_unread(&mut viewed);
    a.apply(viewed);

    assert!(
        a.inspect_view(|_, view| view.tab_read_dwell_until.is_some()),
        "switching into the tab arms the sibling dwell"
    );
    assert!(
        !row_unread_by_id(a.state.views.mirror(), "sess-1"),
        "the focused row reads immediately"
    );
    assert!(
        row_unread_by_id(a.state.views.mirror(), "sess-2"),
        "the sibling waits for dwell"
    );
    let marks = crate::sidebar::read_marks::ReadMarks::load(&runtime);
    assert!(marks.cleared_at_ms("sess-1").is_some());
    assert!(marks.cleared_at_ms("sess-2").is_none());
}

#[test]
fn first_tab_reveal_arms_sibling_read_dwell() {
    let ws = workspace();
    let (_dir, runtime) = runtime_for(&ws);
    let mut a = ApplyHarness::for_runtime(&ws, runtime.clone(), SidebarInstanceId::new());
    let (mut background, first, _) =
        two_pane_snapshot(&ws, PaneId::from_parts(crate::MuxName::Tmux, "%1"));
    set_all_rows_unread(&mut background);
    set_viewed(&mut background, false);
    a.apply(background);
    assert!(row_unread_by_id(a.state.views.mirror(), "sess-1"));
    assert!(row_unread_by_id(a.state.views.mirror(), "sess-2"));

    let (mut viewed, _, _) = two_pane_snapshot(&ws, first);
    set_all_rows_unread(&mut viewed);
    a.apply(viewed);

    assert!(
        a.inspect_view(|_, view| view.tab_read_dwell_until.is_some()),
        "first reveal arms the sibling dwell"
    );
    assert!(!row_unread_by_id(a.state.views.mirror(), "sess-1"));
    assert!(row_unread_by_id(a.state.views.mirror(), "sess-2"));
    let marks = crate::sidebar::read_marks::ReadMarks::load(&runtime);
    assert!(marks.cleared_at_ms("sess-1").is_some());
    assert!(marks.cleared_at_ms("sess-2").is_none());
}

#[test]
fn tab_dwell_elapsed_while_viewing_sweeps_siblings() {
    let ws = workspace();
    let (_dir, runtime) = runtime_for(&ws);
    let instance_a = SidebarInstanceId::new();
    let mut a = ApplyHarness::for_runtime(&ws, runtime.clone(), instance_a);
    let (mut background, first, _) =
        two_pane_snapshot(&ws, PaneId::from_parts(crate::MuxName::Tmux, "%1"));
    set_all_rows_unread(&mut background);
    set_viewed(&mut background, false);
    a.apply(background);

    let (mut viewed, _, _) = two_pane_snapshot(&ws, first);
    set_all_rows_unread(&mut viewed);
    a.apply(viewed.clone());

    force_tab_dwell_elapsed(&mut a);
    a.apply(viewed);

    assert_eq!(a.inspect_view(|_, view| view.tab_read_dwell_until), None);
    assert!(!row_unread_by_id(a.state.views.mirror(), "sess-1"));
    assert!(!row_unread_by_id(a.state.views.mirror(), "sess-2"));
    let marks = crate::sidebar::read_marks::ReadMarks::load(&runtime);
    assert!(marks.cleared_at_ms("sess-1").is_some());
    assert!(marks.cleared_at_ms("sess-2").is_some());
}

#[test]
fn tab_switch_clear_keeps_live_rank_when_siblings_become_read() {
    let ws = workspace();
    let (_dir, mut a) = ApplyHarness::new(&ws);
    let (mut background, first, _) =
        two_pane_snapshot(&ws, PaneId::from_parts(crate::MuxName::Tmux, "%1"));
    set_row_status(&mut background, "sess-1", AgentStatus::Success);
    set_row_status(&mut background, "sess-2", AgentStatus::Success);
    set_all_rows_unread(&mut background);
    append_agent_row(&mut background, "sess-3", "%3", AgentStatus::Waiting, false);
    set_viewed(&mut background, false);
    a.apply(background);

    let (mut viewed, _, _) = two_pane_snapshot(&ws, first);
    set_row_status(&mut viewed, "sess-1", AgentStatus::Success);
    set_row_status(&mut viewed, "sess-2", AgentStatus::Success);
    set_all_rows_unread(&mut viewed);
    append_agent_row(&mut viewed, "sess-3", "%3", AgentStatus::Waiting, false);
    a.apply(viewed.clone());
    force_tab_dwell_elapsed(&mut a);
    a.apply(viewed);

    assert_eq!(
        row_ids(a.state.views.mirror()),
        vec!["sess-3", "sess-1", "sess-2"],
        "tab-view read clears do not let unread siblings pin above a waiting row"
    );
    assert!(!row_unread_by_id(a.state.views.mirror(), "sess-1"));
    assert!(!row_unread_by_id(a.state.views.mirror(), "sess-2"));
}

#[test]
fn tab_switch_out_before_dwell_leaves_siblings_unread() {
    let ws = workspace();
    let (_dir, runtime) = runtime_for(&ws);
    let instance_a = SidebarInstanceId::new();
    let mut a = ApplyHarness::for_runtime(&ws, runtime.clone(), instance_a);
    let (painted, first, _) =
        two_pane_snapshot(&ws, PaneId::from_parts(crate::MuxName::Tmux, "%1"));
    let mut background = painted.clone();
    set_all_rows_unread(&mut background);
    set_viewed(&mut background, false);
    // The client's view painted this tab before it left: its return is a switch in.
    a.apply(painted);
    a.apply(background);

    let (mut viewed, _, _) = two_pane_snapshot(&ws, first);
    set_all_rows_unread(&mut viewed);
    a.apply(viewed);
    assert!(a.inspect_view(|_, view| view.tab_read_dwell_until.is_some()));

    let mut left = a.state.views.mirror().clone();
    set_viewed(&mut left, false);
    a.apply(left);

    assert_eq!(a.routed_view(|_, view| view.tab_read_dwell_until), None);
    assert!(!row_unread_by_id(a.state.views.mirror(), "sess-1"));
    assert!(row_unread_by_id(a.state.views.mirror(), "sess-2"));
    let marks = crate::sidebar::read_marks::ReadMarks::load(&runtime);
    assert!(marks.cleared_at_ms("sess-1").is_some());
    assert!(marks.cleared_at_ms("sess-2").is_none());
}

#[test]
fn staying_on_tab_does_not_sweep_new_unread() {
    let ws = workspace();
    let (_dir, mut a) = ApplyHarness::new(&ws);
    let (mut background, first, _) =
        two_pane_snapshot(&ws, PaneId::from_parts(crate::MuxName::Tmux, "%1"));
    set_all_rows_unread(&mut background);
    set_viewed(&mut background, false);
    a.apply(background);
    let (mut viewed, _, _) = two_pane_snapshot(&ws, first.clone());
    set_all_rows_unread(&mut viewed);
    a.apply(viewed);

    let (mut still_viewed, _, _) = two_pane_snapshot(&ws, first);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut still_viewed.worktree_groups)[0].rows,
    )[1]
    .unread = true;
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut still_viewed.worktree_groups)[0].rows,
    )[1]
    .last_activity = fixed_time(1_700_000_200);
    a.apply(still_viewed);

    assert!(!row_unread_by_id(a.state.views.mirror(), "sess-1"));
    assert!(row_unread_by_id(a.state.views.mirror(), "sess-2"));
}

#[test]
fn new_ranked_first_unread_takes_its_live_place_during_freeze() {
    let ws = workspace();
    let (_dir, mut a) = ApplyHarness::new(&ws);
    let (mut painted, first, _) =
        two_pane_snapshot(&ws, PaneId::from_parts(crate::MuxName::Tmux, "%1"));
    set_row_status(&mut painted, "sess-1", AgentStatus::Success);
    set_row_status(&mut painted, "sess-2", AgentStatus::Running);
    let mut background = painted.clone();
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut background.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    set_viewed(&mut background, false);
    // The client's view painted this tab before it left: its return is a switch in.
    a.apply(painted);
    a.apply(background);

    let (mut viewed, _, _) = two_pane_snapshot(&ws, first.clone());
    set_row_status(&mut viewed, "sess-1", AgentStatus::Success);
    set_row_status(&mut viewed, "sess-2", AgentStatus::Running);
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut viewed.worktree_groups)[0].rows)
        [0]
    .unread = true;
    a.apply(viewed);

    let (mut with_new_unread, _, _) = two_pane_snapshot(&ws, first);
    set_row_status(&mut with_new_unread, "sess-1", AgentStatus::Success);
    set_row_status(&mut with_new_unread, "sess-2", AgentStatus::Running);
    append_agent_row(
        &mut with_new_unread,
        "sess-new",
        "%9",
        AgentStatus::Waiting,
        true,
    );
    a.apply(with_new_unread.clone());

    assert_eq!(
        row_ids(a.state.views.mirror()),
        vec!["sess-new", "sess-1", "sess-2"],
        "fresh unread rows enter at their live rank within the frozen group"
    );
    assert!(row_unread_by_id(a.state.views.mirror(), "sess-new"));
    // The switch in has painted, which ends its arrival hold, and the freeze has run out.
    a.routed_view(|ui, _| {
        ui.arrival_pending = false;
        ui.freeze.as_mut().expect("hold armed").armed_ms =
            Timestamp::now().as_millisecond() - 5_000;
    });
    a.apply(with_new_unread);
    assert!(a.inspect_view(|ui, _| ui.freeze.is_none()));
    assert_eq!(
        row_ids(a.state.views.mirror()),
        vec!["sess-new", "sess-1", "sess-2"]
    );
}

#[test]
fn attach_to_viewed_tab_keeps_unread_siblings() {
    let ws = workspace();
    let (_dir, runtime) = runtime_for(&ws);
    let mut a = ApplyHarness::for_runtime(&ws, runtime.clone(), SidebarInstanceId::new());
    let (mut viewed, _, _) = two_pane_snapshot(&ws, PaneId::from_parts(crate::MuxName::Tmux, "%1"));
    set_all_rows_unread(&mut viewed);

    a.apply(viewed);

    assert_eq!(a.inspect_view(|ui, _| ui.viewing_own_tab), Some(true));
    assert_eq!(a.inspect_view(|_, view| view.tab_read_dwell_until), None);
    assert!(!row_unread_by_id(a.state.views.mirror(), "sess-1"));
    assert!(row_unread_by_id(a.state.views.mirror(), "sess-2"));
    let marks = crate::sidebar::read_marks::ReadMarks::load(&runtime);
    assert!(marks.cleared_at_ms("sess-1").is_some());
    assert!(marks.cleared_at_ms("sess-2").is_none());
}

#[test]
fn frameless_fold_does_not_blip_switch_in() {
    let ws = workspace();
    let (_dir, mut a) = ApplyHarness::new(&ws);
    let (mut background, first, _) =
        two_pane_snapshot(&ws, PaneId::from_parts(crate::MuxName::Tmux, "%1"));
    set_all_rows_unread(&mut background);
    set_viewed(&mut background, false);
    a.apply(background);
    let (mut viewed, _, _) = two_pane_snapshot(&ws, first.clone());
    set_all_rows_unread(&mut viewed);
    a.apply(viewed);

    let mut frameless = a.state.views.mirror().clone();
    frameless.own_view = None;
    a.apply_outcome(FetchUpdate::Snapshot {
        snapshot: Box::new(frameless),
        phase: FetchPhase::Interim,
        source: SnapshotSource::Cached,
    });
    assert_eq!(a.inspect_view(|ui, _| ui.viewing_own_tab), Some(true));

    let (mut still_viewed, _, _) = two_pane_snapshot(&ws, first);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut still_viewed.worktree_groups)[0].rows,
    )[1]
    .unread = true;
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut still_viewed.worktree_groups)[0].rows,
    )[1]
    .last_activity = fixed_time(1_700_000_200);
    a.apply(still_viewed);

    assert!(!row_unread_by_id(a.state.views.mirror(), "sess-1"));
    assert!(row_unread_by_id(a.state.views.mirror(), "sess-2"));
}

#[test]
fn manual_unread_guard_suppresses_focused_read_until_revisit() {
    let ws = workspace();
    let (_dir, runtime) = runtime_for(&ws);
    let instance_a = SidebarInstanceId::new();
    let mut a = ApplyHarness::for_runtime(&ws, runtime.clone(), instance_a.clone());
    let read_marks = runtime.read_marks_path();

    a.routed_view(|ui, _| ui.unread_guard = Some("sess-1".to_owned()));
    let mut still_focused =
        row_snapshot_at(&ws, AgentStatus::Success, true, fixed_time(1_700_000_000));
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut still_focused.worktree_groups)[0].rows,
    )[0]
    .unread = true;

    a.apply(still_focused);

    assert!(row_unread(a.state.views.mirror()));
    assert_eq!(
        a.inspect_view(|ui, _| ui.unread_guard.clone()).as_deref(),
        Some("sess-1")
    );
    assert!(
        !read_marks.exists(),
        "the guarded focused row must not write a read receipt"
    );

    let mut focus_left =
        row_snapshot_at(&ws, AgentStatus::Success, false, fixed_time(1_700_000_000));
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut focus_left.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    a.apply(focus_left);

    assert!(row_unread(a.state.views.mirror()));
    assert_eq!(a.inspect_view(|ui, _| ui.unread_guard.clone()), None);
    assert!(
        !read_marks.exists(),
        "leaving focus only releases the guard; it does not clear the row"
    );

    let mut refocused = row_snapshot_at(&ws, AgentStatus::Success, true, fixed_time(1_700_000_000));
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut refocused.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    a.apply(refocused);

    assert!(
        read_marks.exists(),
        "revisiting the row writes the normal focused read receipt"
    );
    assert!(!row_unread(a.state.views.mirror()));
}

#[test]
fn published_fast_success_keeps_refresh_alert_active() {
    let ws = workspace();
    let (_dir, mut h) = ApplyHarness::new(&ws);
    h.routed_view(|_, view| view.health = degraded_health("snapshot failed: produce"));

    let rejected = h.apply_outcome(FetchUpdate::Snapshot {
        snapshot: Box::new(snapshot(&ws)),
        phase: FetchPhase::Final,
        source: SnapshotSource::Cached,
    });

    assert!(!h.pane.should_exit);
    assert!(!rejected);
    let health = h.inspect_view(|_, view| view.health.clone());
    assert_eq!(health.failure_streak, ALERT_AFTER_FAILURES);
    assert!(
        health.alert.is_some(),
        "only a produced success may mark producer health recovered"
    );
}

#[test]
fn gate_hold_notice_arms_and_clears_with_gate_state() {
    let ws = workspace();
    let (_dir, mut h) = ApplyHarness::new(&ws);
    h.state.views.scratch_for_test().1.current = row_snapshot(&ws, AgentStatus::Running, false);
    h.state
        .views
        .scratch_for_test()
        .1
        .current
        .panes_produced_at_ms = Some(10);
    let mut empty = snapshot(&ws);
    empty.panes_produced_at_ms = Some(11);

    assert!(h.apply(empty), "the gate holds an empty stamped frame");
    assert!(h.pane.ui.gate_held);
    assert_eq!(
        h.inspect_view(|_, view| view.gate.rule),
        Some(GateRule::EmptyStampedFrame)
    );

    let mut recovered = h.state.views.mirror().clone();
    recovered.panes_produced_at_ms = Some(12);
    assert!(!h.apply(recovered));
    assert!(!h.pane.ui.gate_held);
    assert_eq!(h.inspect_view(|_, view| view.gate.rule), None);
}

#[test]
fn diagnostics_record_fetch_and_gate_transitions() {
    let dir = tempfile::tempdir().unwrap();
    let ws = workspace();
    let sink =
        crate::diag::DiagSink::under(dir.path().to_path_buf(), ws.clone(), "rimz-test", None);
    let mut prev = row_snapshot(&ws, AgentStatus::Running, false);
    prev.panes_produced_at_ms = Some(10);
    let mut incoming = prev.clone();
    incoming.panes_produced_at_ms = Some(11);
    let held_gate = GateState {
        reject_streak: 2,
        rejecting_since: Some(fixed_time(1_700_000_000)),
        spend_carry: super::super::gate::SpendCarryEpisodes::default(),
        rule: Some(GateRule::EmptyStampedFrame),
    };

    emit_diagnostics(
        &sink,
        fetch_diagnostics(FetchDiagnostics {
            prev_snapshot: &prev,
            incoming_panes_produced_at_ms: prev.panes_produced_at_ms,
            next_snapshot: &prev,
            prev_health: &Health::default(),
            next_health: &Health {
                failure_streak: 1,
                alert: None,
            },
            prev_gate: &held_gate,
            next_gate: &held_gate,
            fetch_failure: Some("pane discovery failed".to_owned()),
            rejected: false,
            released_via_escape_hatch: false,
            now: fixed_time(1_700_000_000),
        }),
    );
    emit_diagnostics(
        &sink,
        fetch_diagnostics(FetchDiagnostics {
            prev_snapshot: &prev,
            incoming_panes_produced_at_ms: incoming.panes_produced_at_ms,
            next_snapshot: &prev,
            prev_health: &Health::default(),
            next_health: &Health::default(),
            prev_gate: &GateState::default(),
            next_gate: &held_gate,
            fetch_failure: None,
            rejected: true,
            released_via_escape_hatch: false,
            now: fixed_time(1_700_000_001),
        }),
    );
    emit_diagnostics(
        &sink,
        fetch_diagnostics(FetchDiagnostics {
            prev_snapshot: &prev,
            incoming_panes_produced_at_ms: prev.panes_produced_at_ms,
            next_snapshot: &prev,
            prev_health: &Health::default(),
            next_health: &Health::default(),
            prev_gate: &held_gate,
            next_gate: &GateState::default(),
            fetch_failure: None,
            rejected: false,
            released_via_escape_hatch: true,
            now: fixed_time(1_700_000_003),
        }),
    );

    let events = diagnostic_events(&sink);
    assert_eq!(events.len(), 3);
    assert!(matches!(
        &events[0],
        DiagEvent::FetchFailure {
            reason,
            failure_streak: 1,
        } if reason == "pane discovery failed"
    ));
    assert!(matches!(
        &events[1],
        DiagEvent::GateHold {
            rule: GateRule::EmptyStampedFrame,
            prev_produced_at_ms: Some(10),
            incoming_produced_at_ms: Some(11),
            reject_streak: 2,
        }
    ));
    assert!(matches!(
        &events[2],
        DiagEvent::GateRelease {
            rule: GateRule::EmptyStampedFrame,
            held_ms: 3_000,
            via_escape_hatch: true,
        }
    ));
}

#[test]
fn diagnostics_record_health_alert_activation_and_recovery_when_alert_clears() {
    let ws = workspace();
    let snap = row_snapshot(&ws, AgentStatus::Running, false);
    let since = fixed_time(1_700_000_000);
    let armed = Health {
        failure_streak: ALERT_AFTER_FAILURES,
        alert: Some(Alert::active("snapshot failed: store not found", since)),
    };
    let activated = fetch_diagnostics(FetchDiagnostics {
        prev_snapshot: &snap,
        incoming_panes_produced_at_ms: snap.panes_produced_at_ms,
        next_snapshot: &snap,
        prev_health: &Health::default(),
        next_health: &armed,
        prev_gate: &GateState::default(),
        next_gate: &GateState::default(),
        fetch_failure: None,
        rejected: false,
        released_via_escape_hatch: false,
        now: since,
    });
    assert!(matches!(
        activated.as_slice(),
        [DiagEvent::HealthAlert {
            reason,
            recovered_after_ms: None,
            ..
        }] if reason == "snapshot failed: store not found"
    ));

    let recovered = fetch_diagnostics(FetchDiagnostics {
        prev_snapshot: &snap,
        incoming_panes_produced_at_ms: snap.panes_produced_at_ms,
        next_snapshot: &snap,
        prev_health: &armed,
        next_health: &Health::default(),
        prev_gate: &GateState::default(),
        next_gate: &GateState::default(),
        fetch_failure: None,
        rejected: false,
        released_via_escape_hatch: false,
        now: fixed_time(1_700_000_004),
    });
    assert!(matches!(
        recovered.as_slice(),
        [DiagEvent::HealthAlert {
            reason,
            recovered_after_ms: Some(4_000),
            ..
        }] if reason == "snapshot failed: store not found"
    ));
}
