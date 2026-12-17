use super::*;
use crate::ids::{AgentKind, AgentSessionId, PaneId};
use crate::sidebar::enrich::project_local;
use crate::sidebar::notify::{LinkAlert, Notification, NotificationAgent, NotificationKind};
use crate::sidebar_pane::app::fixtures::{pane, workspace};
use crate::sidebar_pane::app::loop_state::LoopState;
use crate::{MuxName, SidebarInstanceId, WorkspaceId};
use std::path::PathBuf;

#[test]
fn pacer_backstops_and_attention_deadlines_obey_the_floor() {
    let clock = super::super::clock::LoopClock::play("2026-06-01T00:00:00Z".parse().unwrap());
    let returned = clock.now();
    let second = Duration::from_secs(1);
    let started = returned - second / 10;
    let next = |tick, watched, due| {
        idle_cycle_start(span(started, returned), tick, watched, due, FOLD_FLOOR)
            .map(|(at, _)| at.duration_since(returned))
    };
    assert_eq!(
        [
            next(Some(second), true, None),
            next(Some(second), false, None),
            next(Some(10 * second), false, None),
            next(Some(second), true, Some(returned + second / 2)),
            next(Some(second), false, Some(returned + second / 2)),
            next(Some(second), true, Some(returned + second / 10)),
            next(Some(second), false, Some(returned + second / 10)),
            next(Some(second), false, Some(returned - second)),
            next(Some(second), false, Some(started)),
            next(Some(second), false, Some(returned)),
            next(None, false, Some(returned + second / 2)),
            idle_cycle_start(None, Some(second), true, None, FOLD_FLOOR)
                .map(|(at, _)| at.duration_since(returned)),
        ],
        [
            Some(second),
            Some(5 * second),
            Some(10 * second),
            Some(second / 2),
            Some(second / 2),
            Some(FOLD_FLOOR),
            Some(FOLD_FLOOR),
            Some(second),
            Some(second),
            Some(FOLD_FLOOR),
            None,
            None,
        ]
    );
}

fn span(started: Instant, returned: Instant) -> Option<CycleSpan> {
    Some(CycleSpan { started, returned })
}

#[test]
fn pacer_requests_stay_prompt_at_every_phase_and_without_subscribers() {
    let returned = Instant::now();
    for elapsed_ms in [0, 100, 250, 750, 6_000] {
        let arrival = returned + Duration::from_millis(elapsed_ms);
        assert_eq!(
            request_cycle_start(Some(returned), arrival, FOLD_FLOOR),
            arrival.max(returned + FOLD_FLOOR)
        );
    }
    assert_eq!(request_cycle_start(None, returned, FOLD_FLOOR), returned);
}

#[test]
fn pacer_timeout_rechecks_from_the_same_previous_return() {
    let clock = super::super::clock::LoopClock::play("2026-06-01T00:00:00Z".parse().unwrap());
    let returned = clock.now();
    let tick = Duration::from_secs(1);
    assert_eq!(
        idle_cycle_start(span(returned, returned), Some(tick), true, None, FOLD_FLOOR)
            .map(|(at, _)| at),
        Some(returned + tick)
    );
    clock.advance(tick);
    let next = idle_cycle_start(
        span(returned, returned),
        Some(tick),
        false,
        None,
        FOLD_FLOOR,
    )
    .map(|(at, _)| at);
    assert_eq!(next, Some(returned + 5 * tick));
    assert!(
        next.is_some_and(|at| at > clock.now()),
        "wait again, do not fold"
    );
}

#[test]
fn idle_cadence_composes_worker_watchdogs_and_refresher_over_sixty_seconds() {
    let snapshot = WorkspaceSnapshot(super::super::fixtures::snapshot(&workspace()));
    let counts = [(false, 1), (true, 1), (true, 10)].map(|(watched, seconds)| {
        let clock = super::super::clock::LoopClock::play("2026-06-01T00:00:00Z".parse().unwrap());
        let tick = Duration::from_secs(seconds);
        let mut returned = clock.now();
        let mut completed = [returned; 100];
        let views = super::super::views::ViewsHandle::default();
        if watched {
            views.lock().presentation(
                &PaneId::from_parts(MuxName::Zellij, "watcher"),
                returned,
                true,
            );
        }
        let publish = |at| {
            views.lock().fold = Some(Arc::new(WorkspaceFold {
                sampled_at: at,
                workspace: snapshot.clone(),
                frame: None,
            }));
        };
        publish(returned);
        let mut cycles = 0_u64;
        for elapsed_ms in (250..=60_000_u64).step_by(250) {
            clock.advance(FOLD_FLOOR);
            let now = clock.now();
            let watchdog = super::super::timing::self_close_interval(
                false,
                views.read().watched(),
                false,
                tick,
            );
            let watchdog_request = completed
                .iter()
                .any(|stamp| now.duration_since(*stamp) >= watchdog);
            let refresher_request = u128::from(elapsed_ms).is_multiple_of(tick.as_millis())
                && views
                    .lock()
                    .fresh_fold(now, tick, views.read().watched())
                    .is_none();
            let next = if watchdog_request || refresher_request {
                Some(request_cycle_start(Some(returned), now, FOLD_FLOOR))
            } else {
                idle_cycle_start(
                    span(returned, returned),
                    Some(tick),
                    views.read().watched(),
                    None,
                    FOLD_FLOOR,
                )
                .map(|(at, _)| at)
            };
            if next.is_some_and(|at| at <= now) {
                cycles += 1;
                returned = now;
                completed.fill(now);
                publish(now);
            }
        }
        cycles
    });
    assert_eq!(
        counts,
        [12, 60, 30],
        "unwatched, watched, watched with a 10 s tick"
    );
}

#[test]
fn coalesced_attention_reaches_the_sink_at_its_due_while_unwatched() {
    assert_unwatched_attention_delivery(false);
}

#[test]
fn room_reminder_reaches_the_sink_at_its_due_while_unwatched() {
    assert_unwatched_attention_delivery(true);
}

fn assert_unwatched_attention_delivery(reminder: bool) {
    let fixture = FetchFixture::new();
    let mut worker = fixture.worker();
    let mut snapshot = crate::sidebar_pane::app::fixtures::agent_snapshot(&fixture.workspace_id);
    let row = &mut Arc::make_mut(&mut Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)[0];
    row.as_agent_mut().unwrap().status = crate::agents::AgentStatus::Waiting;
    row.unread = true;
    snapshot.viewed_panes.clear();
    worker.clock = super::super::clock::LoopClock::play(snapshot.now);
    worker.config.notification_prefs.coalesce_ms = if reminder { 0 } else { 1_000 };
    worker.config.notification_prefs.remind_secs = if reminder { 2 } else { 0 };
    if !reminder {
        UnreadEpisodes::materialize(&fixture.runtime).unwrap();
    }
    let (wake, events) = wake_channel();
    let (mut sink, _reader) = single_sink(fixture.host_data.clone(), wake);
    let started = worker.clock.now();
    let epoch_ms = worker.clock.now_ms();
    worker.publish_fold(
        &fixture.state,
        frameless(snapshot.clone()),
        FetchPhase::Final,
        SnapshotSource::Cached,
        &mut sink,
    );
    assert!(
        events
            .try_iter()
            .all(|event| !matches!(event, Wakeup::Event(_)))
    );
    assert!(!fixture.host_data.lock().unwrap().views.read().watched());
    let published = fixture
        .host_data
        .lock()
        .unwrap()
        .views
        .lock()
        .fold
        .clone()
        .unwrap();
    let prefs = &worker.config.notification_prefs;
    if reminder {
        assert!(
            worker
                .remind
                .clone()
                .evaluate(u64::MAX, published.workspace.snapshot(), prefs)
                .is_some()
        );
    } else {
        assert_eq!(
            worker
                .notifications
                .clone()
                .evaluate(published.workspace.snapshot(), &[], prefs, u64::MAX)
                .len(),
            1
        );
    }
    let delay = Duration::from_secs(if reminder { 2 } else { 1 });
    assert_eq!(
        worker.attention_due_ms(),
        Some(epoch_ms + delay.as_millis() as u64)
    );
    let due = worker.clock.instant_at(
        jiff::Timestamp::from_millisecond(worker.attention_due_ms().unwrap() as i64).unwrap(),
    );
    let next = idle_cycle_start(
        span(started, started),
        Some(Duration::from_secs(1)),
        false,
        Some(due),
        FOLD_FLOOR,
    )
    .map(|(at, _)| at);
    assert!(
        next.is_some(),
        "a pending attention deadline must schedule a cycle"
    );
    worker.clock.advance(next.unwrap().duration_since(started));
    let fold_time = Duration::from_millis(17);
    worker.clock.advance(fold_time);
    snapshot.now = worker.clock.timestamp();
    worker.publish_fold(
        &fixture.state,
        frameless(snapshot),
        FetchPhase::Final,
        SnapshotSource::Cached,
        &mut sink,
    );
    let delivered: Vec<_> = events
        .try_iter()
        .filter_map(|event| match event {
            Wakeup::Event(event) => match event.event {
                SidebarEvent::Notify {
                    notification_kind, ..
                } => notification_kind,
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(delivered, [if reminder { "reminder" } else { "waiting" }]);
    assert_eq!(
        worker.clock.now().duration_since(started),
        delay + fold_time
    );
}

#[test]
fn room_reminder_delivery_fans_out_once_with_the_room_count() {
    let fixture = FetchFixture::new();
    let mut worker = fixture.worker();
    let mut snapshot = crate::sidebar_pane::app::fixtures::agent_snapshot(&fixture.workspace_id);
    let group = &mut Arc::make_mut(&mut snapshot.worktree_groups)[0];
    let mut row = group.rows[0].clone();
    row.unread = true;
    let crate::store::snapshot::RowCard::Agent(card) = &mut row.card else {
        panic!("agent")
    };
    Arc::make_mut(card).status = crate::agents::AgentStatus::Waiting;
    let mut other = row.clone();
    other.id = "agent-2".into();
    other.pane = Some(pane("terminal_10", "tab_1"));
    group.rows = vec![row, other].into();
    snapshot.viewed_panes.clear();
    worker.config.notification_prefs.remind_secs = 1;
    let log = fixture._dir.path().join("reminder.log");
    worker.config.notification_prefs.command = Some(format!(
        "printf '%s:%s\\n' \"$RIMZ_NOTIFY_KIND\" \"$RIMZ_NOTIFY_UNREAD\" >> {}",
        shlex::try_quote(log.to_str().unwrap()).unwrap(),
    ));
    worker.clock = super::super::clock::LoopClock::play(snapshot.now);
    let (wake, events) = wake_channel();
    let (mut sink, _reader) = single_sink(fixture.host_data.clone(), wake);
    let publish = |worker: &mut FetchWorker, sink: &mut ResultSink| {
        worker.publish_fold(
            &fixture.state,
            frameless(snapshot.clone()),
            FetchPhase::Final,
            SnapshotSource::Cached,
            sink,
        );
    };
    publish(&mut worker, &mut sink);
    assert!(
        events
            .try_iter()
            .all(|event| !matches!(event, Wakeup::Event(_)))
    );
    worker.clock.advance(Duration::from_secs(1));
    publish(&mut worker, &mut sink);
    let notices: Vec<_> = events
        .try_iter()
        .filter_map(|event| match event {
            Wakeup::Event(event) => Some(event),
            _ => None,
        })
        .collect();
    assert_eq!(
        notices.len(),
        1,
        "one room reminder per interval, without an agent notification"
    );
    let event = &notices[0];
    assert!(
        matches!(event.event, SidebarEvent::Notify { recheck_unread: false, notification_kind: Some(ref kind), .. } if kind == "reminder")
    );
    publish(&mut worker, &mut sink);
    assert!(
        events
            .try_iter()
            .all(|event| !matches!(event, Wakeup::Event(_)))
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while std::fs::read_to_string(&log).unwrap_or_default() != "reminder:2\n"
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(std::fs::read_to_string(log).unwrap(), "reminder:2\n");
}

#[test]
fn agent_delivery_pushes_the_room_reminder_out_by_an_interval() {
    let fixture = FetchFixture::new();
    let mut worker = fixture.worker();
    let mut snapshot = crate::sidebar_pane::app::fixtures::agent_snapshot(&fixture.workspace_id);
    let set_status = |snapshot: &mut SidebarSnapshot, index: usize, status| {
        let row =
            &mut Arc::make_mut(&mut Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)[index];
        let crate::store::snapshot::RowCard::Agent(card) = &mut row.card else {
            panic!("agent")
        };
        Arc::make_mut(card).status = status;
    };
    let group = &mut Arc::make_mut(&mut snapshot.worktree_groups)[0];
    let mut row = group.rows[0].clone();
    row.unread = true;
    let mut other = row.clone();
    other.id = "agent-2".into();
    other.pane = Some(pane("terminal_10", "tab_1"));
    group.rows = vec![row, other].into();
    set_status(&mut snapshot, 0, crate::agents::AgentStatus::Waiting);
    set_status(&mut snapshot, 1, crate::agents::AgentStatus::Running);
    snapshot.viewed_panes.clear();
    worker.config.notification_prefs.remind_secs = 2;
    worker.config.notification_prefs.coalesce_ms = 0;
    worker.clock = super::super::clock::LoopClock::play(snapshot.now);
    let (wake, events) = wake_channel();
    let (mut sink, _reader) = single_sink(fixture.host_data.clone(), wake);
    let mut publish = |worker: &mut FetchWorker, snapshot: &SidebarSnapshot| {
        worker.publish_fold(
            &fixture.state,
            frameless(snapshot.clone()),
            FetchPhase::Final,
            SnapshotSource::Cached,
            &mut sink,
        );
        events
            .try_iter()
            .filter_map(|event| match event {
                Wakeup::Event(event) => match event.event {
                    SidebarEvent::Notify {
                        notification_kind, ..
                    } => notification_kind,
                    _ => None,
                },
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(publish(&mut worker, &snapshot).is_empty(), "arms at t");
    worker.clock.advance(Duration::from_secs(1));
    set_status(&mut snapshot, 1, crate::agents::AgentStatus::Waiting);
    let rung = publish(&mut worker, &snapshot);
    assert!(
        !rung.is_empty() && rung.iter().all(|kind| kind != "reminder"),
        "an agent notification rings at t+1: {rung:?}"
    );
    worker.clock.advance(Duration::from_secs(1));
    assert!(
        publish(&mut worker, &snapshot).is_empty(),
        "the ring re-armed the reminder past t+2"
    );
    worker.clock.advance(Duration::from_secs(1));
    assert_eq!(publish(&mut worker, &snapshot), ["reminder"]);
}

#[test]
fn hook_drainer_outages_are_content_not_a_clock_only_change() {
    let left = crate::sidebar_pane::app::fixtures::snapshot(&workspace());
    let mut value = serde_json::to_value(&left).unwrap();
    value["hook_drainer_outage"] = serde_json::json!({
        "since": jiff::Timestamp::from_millisecond(100).unwrap(),
        "agents": [{"agent_kind": "claude", "agent_name": "coder"}]
    });
    let right = serde_json::from_value(value.clone()).unwrap();
    assert!(
        !same_snapshot_content(&left, &right),
        "a new outage must reach the renderer as content"
    );
    value["hook_drainer_outage"]["agents"][0]["agent_name"] = serde_json::json!("reviewer");
    let changed = serde_json::from_value(value).unwrap();
    assert!(!same_snapshot_content(&right, &changed));
    assert!(!same_snapshot_content(&right, &left));
}

#[test]
fn hook_drain_lag_is_content_not_a_clock_only_change() {
    let left = crate::sidebar_pane::app::fixtures::snapshot(&workspace());
    let mut value = serde_json::to_value(&left).unwrap();
    value["hook_drain_lag"] = serde_json::json!({
        "since": jiff::Timestamp::from_millisecond(100).unwrap(),
        "applied_frames": 4
    });
    let right = serde_json::from_value(value.clone()).unwrap();
    assert!(
        !same_snapshot_content(&left, &right),
        "a new lag must reach the renderer as content"
    );
    value["hook_drain_lag"]["applied_frames"] = serde_json::json!(5);
    let moved = serde_json::from_value(value).unwrap();
    assert!(
        !same_snapshot_content(&right, &moved),
        "a moved frame count must reach the rate as content"
    );
}

#[test]
fn upload_progress_is_content_not_a_clock_only_change() {
    let mut left = crate::sidebar_pane::app::fixtures::snapshot(&workspace());
    left.upload = Some(crate::store::snapshot::SidebarUpload::Running {
        received: 1,
        total: 9,
    });
    let mut right = left.clone();
    assert!(same_snapshot_content(&left, &right));
    right.upload = Some(crate::store::snapshot::SidebarUpload::Running {
        received: 2,
        total: 9,
    });
    assert!(!same_snapshot_content(&left, &right));
}

#[test]
fn a_rejudged_skipped_list_of_equal_size_is_content() {
    let mut left = crate::sidebar_pane::app::fixtures::snapshot(&workspace());
    left.skipped_settings = Some(crate::store::snapshot::SkippedSettings {
        count: 2,
        digest: "aa".into(),
    });
    let mut right = left.clone();
    assert!(same_snapshot_content(&left, &right));
    right.skipped_settings.as_mut().unwrap().digest = "bb".into();
    assert!(!same_snapshot_content(&left, &right));
}

#[test]
fn typing_deadlines_are_content_not_a_clock_only_change() {
    let left = crate::sidebar_pane::app::fixtures::snapshot(&workspace());
    let mut right = left.clone();
    let pane = PaneId::from_parts(MuxName::Tmux, "%1");
    right.typing_until.insert(pane.clone(), left.now);
    let mut changed = right.clone();
    changed
        .typing_until
        .insert(pane, left.now + Duration::from_secs(1));
    assert_eq!(
        [
            same_snapshot_content(&left, &right),
            same_snapshot_content(&right, &changed),
            same_snapshot_content(&right, &left),
        ],
        [false; 3],
        "new input and cleared holds must reach the renderer"
    );
}

#[test]
fn untracked_kinds_are_content_not_a_clock_only_change() {
    let left = crate::sidebar_pane::app::fixtures::snapshot(&workspace());
    let mut right = left.clone();
    right.untracked_kinds.insert(
        "unregistered".to_owned(),
        crate::agents::NotTracked {
            reason: crate::agents::NotTrackedReason::HooksMissing,
            fix: "rimz hooks install unregistered, then restart".to_owned(),
        },
    );
    let mut changed = right.clone();
    changed.untracked_kinds.get_mut("unregistered").unwrap().fix =
        "enable hooks, then restart".to_owned();
    assert_eq!(
        [
            same_snapshot_content(&left, &right),
            same_snapshot_content(&right, &changed),
            same_snapshot_content(&right, &left)
        ],
        [false; 3],
    );
}

#[test]
fn client_modes_are_content_not_a_clock_only_change() {
    let left = crate::sidebar_pane::app::fixtures::snapshot(&workspace());
    let mut right = left.clone();
    right.client_modes.push(crate::pane::ClientRoomMode {
        client_id: crate::ids::MuxClientId::Zellij(1),
        mode: crate::pane::RoomMode::Prefix,
    });
    let mut changed = right.clone();
    changed.client_modes[0].mode = crate::pane::RoomMode::Resize;
    assert_eq!(
        [
            same_snapshot_content(&left, &right),
            same_snapshot_content(&right, &changed),
            same_snapshot_content(&right, &left),
        ],
        [false; 3]
    );
}

#[test]
fn throttle_notices_are_content_not_a_clock_only_change() {
    let left = crate::sidebar_pane::app::fixtures::snapshot(&workspace());
    let mut value = serde_json::to_value(&left).unwrap();
    value["throttle_notices"] = serde_json::json!([
        {"kind": "disk", "reason": "free disk low", "count": 1}
    ]);
    let right = serde_json::from_value(value.clone()).unwrap();
    let mut changes = vec![!same_snapshot_content(&left, &right)];
    for (field, changed) in [
        ("count", serde_json::json!(2)),
        ("kind", serde_json::json!("store")),
        ("reason", serde_json::json!("cannot count agents")),
    ] {
        let mut updated = value.clone();
        updated["throttle_notices"][0][field] = changed;
        changes.push(!same_snapshot_content(
            &right,
            &serde_json::from_value(updated).unwrap(),
        ));
    }
    changes.push(!same_snapshot_content(&right, &left));
    assert_eq!(
        changes,
        vec![true; 5],
        "every visible wait change must publish"
    );
}

#[test]
fn stall_is_content_not_a_clock_only_change() {
    let left = crate::sidebar_pane::app::fixtures::snapshot(&workspace());
    let mut value = serde_json::to_value(&left).unwrap();
    value["stall"] = serde_json::json!([
        {"resource": "memory", "percent": 34, "phase": "active"}
    ]);
    let right = serde_json::from_value(value.clone()).unwrap();
    let mut changes = vec![!same_snapshot_content(&left, &right)];
    for (field, changed) in [
        ("resource", serde_json::json!("cpu")),
        ("percent", serde_json::json!(35)),
        ("phase", serde_json::json!("fading")),
    ] {
        let mut updated = value.clone();
        updated["stall"][0][field] = changed;
        changes.push(!same_snapshot_content(
            &right,
            &serde_json::from_value(updated).unwrap(),
        ));
    }
    changes.push(!same_snapshot_content(&right, &left));
    assert_eq!(
        changes,
        vec![true; 5],
        "every visible stall change must publish"
    );
}

fn stalled_memory() -> Vec<crate::store::snapshot::SidebarStallItem> {
    serde_json::from_value(serde_json::json!([
        {"resource":"memory", "percent":34, "phase":"active"}
    ]))
    .unwrap()
}

#[test]
fn one_cycle_reads_pressure_once_without_the_host_lock_and_projects_it() {
    thread_local! {
        static HOST: std::cell::RefCell<Option<Arc<Mutex<HostData>>>> = const {
            std::cell::RefCell::new(None)
        };
        static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    let fixture = FetchFixture::new();
    fixture.write_pane_frame();
    let mut worker = fixture.worker();
    HOST.set(Some(fixture.host_data.clone()));
    worker.read_stall = || {
        HOST.with_borrow(|host| assert!(host.as_ref().unwrap().try_lock().is_ok()));
        READS.set(READS.get() + 1);
        stalled_memory()
    };
    let updates = fixture.run_with(FetchRequest::default(), &mut worker);
    let actual: Vec<_> = updates
        .iter()
        .map(|update| serde_json::to_value(snapshot(update)).unwrap()["stall"].clone())
        .collect();
    assert_eq!(
        (READS.get(), actual),
        (1, vec![serde_json::to_value(stalled_memory()).unwrap()])
    );
}

#[test]
fn both_publication_phases_stamp_the_cycle_stall_before_projection() {
    let fixture = FetchFixture::new();
    let mut worker = fixture.worker();
    let (mut sink, reader) = single_sink(fixture.host_data.clone(), wake_channel().0);
    sink.begin_cycle();
    sink.inputs = Arc::new(FoldInputs {
        stall: stalled_memory(),
        ..Default::default()
    });
    let mut actual = Vec::new();
    for phase in [FetchPhase::Interim, FetchPhase::Final] {
        let mut fold = frameless(crate::sidebar_pane::app::fixtures::snapshot(&workspace()));
        fold.workspace.0.display_name = format!("{phase:?}");
        worker.publish_fold(
            &fixture.state,
            fold,
            phase,
            SnapshotSource::Cached,
            &mut sink,
        );
        let update = reader.wait_first_unseen().unwrap();
        actual.push(serde_json::to_value(snapshot(&update)).unwrap()["stall"].clone());
    }
    assert_eq!(
        actual,
        vec![serde_json::to_value(stalled_memory()).unwrap(); 2]
    );
}

#[test]
fn only_a_final_fold_writes_the_attention_and_unread_records() {
    let fixture = FetchFixture::new();
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let runtime = RuntimePaths::under(fixture.workspace_id.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let mut worker = fixture.worker();
    worker.runtime = runtime.clone();
    let (mut sink, reader) = single_sink(fixture.host_data.clone(), wake_channel().0);
    sink.begin_cycle();
    let mut shared = crate::sidebar_pane::app::fixtures::agent_snapshot(&fixture.workspace_id);
    Arc::make_mut(&mut Arc::make_mut(&mut shared.worktree_groups)[0].rows)[0]
        .as_agent_mut()
        .unwrap()
        .status = crate::agents::AgentStatus::Waiting;
    let mut written = Vec::new();
    for phase in [FetchPhase::Interim, FetchPhase::Final] {
        worker.publish_fold(
            &fixture.state,
            frameless(shared.clone()),
            phase,
            SnapshotSource::Cached,
            &mut sink,
        );
        reader.wait_first_unseen().unwrap();
        written.push((
            runtime.attention_path().exists(),
            runtime.unread_path().exists(),
        ));
    }
    assert_eq!(written, [(false, false), (true, true)]);
}

#[test]
fn renderer_fixture_moves_the_clients_presentation_without_reducing_hidden_views() {
    let fixture = FetchFixture::new();
    let mut panes = Vec::new();
    for index in 0..2 {
        let tab = format!("tab_{index}");
        panes.push(pane(&format!("terminal_{index}"), &tab));
        let mut chrome = pane(&format!("sidebar_{index}"), &tab);
        chrome.command = Some("rimz-sidebar".into());
        panes.push(chrome);
    }
    let mut frame = crate::sidebar::frame::assemble_frame(
        panes,
        crate::utils::time::unix_now_ms(),
        "rimz-test",
    );
    frame.viewed_panes = vec![PaneId::from_parts(MuxName::Zellij, "terminal_0")];
    frame.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: frame.viewed_panes[0].clone(),
    }];
    frame.client_view_fresh = true;
    let mut cycles =
        IdleCycleFixture::new(fixture.state.clone(), fixture.runtime.clone(), frame, 2);
    cycles.enable_renderer_apply();
    cycles.run_cycle();
    let source = cycles
        .renderers
        .iter()
        .position(|renderer| {
            renderer
                .views
                .mirror()
                .own_view
                .as_ref()
                .unwrap()
                .working_pane_ids[0]
                .raw()
                == "terminal_0"
        })
        .unwrap();
    let destination = 1 - source;
    let mut terminal =
        ratatui::Terminal::new(super::super::backend::PaneBackend::captured(40, 60)).unwrap();
    let renderer = &mut cycles.renderers[source];
    renderer
        .on_input(
            super::super::input::Wakeup::Key(super::super::input::KeyAction::Help),
            &mut terminal,
        )
        .unwrap();
    let before = cycles.renderers[destination].pane.content_applications;
    for _ in 0..3 {
        cycles.run_cycle();
    }
    assert_eq!(
        cycles.renderers[destination].pane.content_applications,
        before
    );
    {
        let mut data = cycles.sink.host_data.lock().unwrap();
        let frame = Arc::make_mut(&mut data.inputs.as_mut().unwrap().frame);
        frame.viewed_panes = vec![PaneId::from_parts(MuxName::Zellij, "terminal_1")];
        frame.client_views[0].pane_id = frame.viewed_panes[0].clone();
    }
    cycles.run_cycle();
    assert!(
        cycles
            .sink
            .host_data
            .lock()
            .unwrap()
            .views
            .lock()
            .peek(&PaneId::from_parts(MuxName::Zellij, "sidebar_1"))
            .is_some_and(|(state, _)| state.toggles.help_visible),
        "the fixture must carry the client's presentation, not independent pane copies"
    );
}

#[test]
fn identity_free_nudges_keep_every_idle_consumer_clock_only() {
    let fixture = FetchFixture::new();
    let frame = crate::testkit::fleet::seed_scale_room(
        &fixture.state,
        &fixture.runtime,
        crate::testkit::fleet::ScaleRoom {
            agents: 50,
            panes: 57,
            ended_sessions: 0,
            orphan_contexts: 0,
        },
    )
    .unwrap();
    let mut panes = frame.to_pane_refs();
    let mut sidebars = Vec::new();
    for (index, pane) in panes.iter_mut().enumerate() {
        pane.first_seen_at_ms = Some(frame.produced_at_ms - 60_000);
        pane.view_id = Some(format!("tab_{index}"));
        let mut sidebar = pane.clone();
        sidebar.pane_id = PaneId::from_parts(MuxName::Zellij, format!("sidebar_{index}"));
        sidebar.command = Some("rimz-sidebar".into());
        sidebars.push(sidebar);
    }
    let viewed = sidebars[0].pane_id.clone();
    panes.extend(sidebars);
    let mut frame =
        crate::sidebar::frame::assemble_frame(panes, frame.produced_at_ms, frame.session_name);
    frame.viewed_panes = vec![viewed.clone()];
    frame.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: viewed,
    }];
    let mut cycles =
        IdleCycleFixture::new(fixture.state.clone(), fixture.runtime.clone(), frame, 57);
    cycles.enable_renderer_apply();
    cycles.run_cycle();
    cycles.run_cycle();
    let before = cycles
        .renderers
        .iter()
        .map(|renderer| renderer.pane.content_applications)
        .collect::<Vec<_>>();
    assert!(
        before.iter().all(|count| *count > 0),
        "every consumer has its initial content"
    );
    for event in [
        SidebarEvent::StoreDelta {
            event_method: None,
            agent_signal: None,
        },
        SidebarEvent::PanesChanged,
        SidebarEvent::PaneOpened {
            pane_id: PaneId::from_parts(crate::MuxName::Zellij, "terminal_0"),
            command: None,
        },
    ] {
        cycles.deliver_event(event.clone());
        cycles.run_cycle();
        assert_eq!(
            cycles
                .renderers
                .iter()
                .map(|renderer| renderer.pane.content_applications)
                .collect::<Vec<_>>(),
            before,
            "{event:?}: identity-free nudges must not force content onto idle consumers"
        );
    }
}

#[test]
fn concurrent_settled_hidden_threads_never_acquire_views() {
    let fixture = FetchFixture::new();
    let frame = crate::testkit::fleet::seed_scale_room(
        &fixture.state,
        &fixture.runtime,
        crate::testkit::fleet::ScaleRoom {
            agents: 2,
            panes: 101,
            ended_sessions: 0,
            orphan_contexts: 0,
        },
    )
    .unwrap();
    let mut panes = frame.to_pane_refs();
    let mut sidebars = Vec::new();
    for (index, pane) in panes.iter_mut().enumerate() {
        pane.view_id = Some(format!("tab_{index}"));
        let mut sidebar = pane.clone();
        sidebar.pane_id = PaneId::from_parts(MuxName::Zellij, format!("sidebar_{index}"));
        sidebar.command = Some("rimz-sidebar".into());
        sidebars.push(sidebar);
    }
    let viewed = sidebars[0].pane_id.clone();
    panes.extend(sidebars);
    let mut frame =
        crate::sidebar::frame::assemble_frame(panes, frame.produced_at_ms, frame.session_name);
    frame.viewed_panes = vec![viewed.clone()];
    frame.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: viewed,
    }];
    let report = IdleCycleFixture::new(fixture.state.clone(), fixture.runtime.clone(), frame, 101)
        .run_concurrent(5);
    assert_eq!(report.hidden.len(), 100);
    for thread in &report.hidden {
        assert!(
            thread.backstops >= 1,
            "every hidden consumer timed out after settling"
        );
        assert_eq!(thread.publication_wakes, 0);
        assert_eq!(thread.views_locks, 0);
        assert!(thread.record_loads <= report.generations);
    }
    assert_eq!(
        report.total_views_locks,
        report.watched.views_locks + report.publisher_views_locks
    );
    assert_eq!(report.watched.publication_wakes, 5);
    assert_eq!(report.paint_latency.len(), 5);
    assert!(report.watched.paints >= 5);
    assert!(
        report.reveal_latency < Duration::from_millis(500),
        "publication-only reveal painted without waiting for the idle pass: {:?}",
        report.reveal_latency
    );
    assert_eq!(
        report.reveal_publication_wakes, 1,
        "publication-only reveal woke on Wakeup::Snapshot"
    );
}

#[test]
fn completion_latch_never_precedes_its_published_record() {
    let fixture = FetchFixture::new();
    let (wake, _events) = wake_channel();
    let (mut sink, reader) = single_sink(fixture.host_data.clone(), wake);
    let views = reader.views.clone();
    let mut handle = FetchHandle::new(std::sync::mpsc::channel().0, reader.completion.clone());
    let (ack, acknowledged) = std::sync::mpsc::channel();
    std::thread::scope(move |scope| {
        scope.spawn(move || {
            for _ in 1..=64 {
                sink.publish(Err("failed publication still completes".into()));
                acknowledged.recv_timeout(Duration::from_secs(15)).unwrap();
            }
        });
        for revision in 1..=64 {
            let deadline = Instant::now() + Duration::from_secs(15);
            while !handle.completed() {
                assert!(Instant::now() < deadline, "publication completes");
                std::thread::yield_now();
            }
            assert!(
                views.read().revision >= revision,
                "latch includes revision {revision}"
            );
            ack.send(()).unwrap();
        }
    });
}

#[test]
fn fetch_window_records_reductions_once_per_window() {
    let fixture = FetchFixture::new();
    let diag = crate::diag::DiagSink::under(
        fixture.state.root.clone(),
        fixture.workspace_id.clone(),
        "rimz-test",
        None,
    );
    let frame = crate::testkit::fleet::seed_scale_room(
        &fixture.state,
        &fixture.runtime,
        crate::testkit::fleet::ScaleRoom {
            agents: 2,
            panes: 2,
            ended_sessions: 0,
            orphan_contexts: 0,
        },
    )
    .unwrap();
    let mut cycles =
        IdleCycleFixture::new(fixture.state.clone(), fixture.runtime.clone(), frame, 2);
    cycles.renderers = consumers(&mut cycles);
    cycles.worker.diag = diag.clone();
    cycles.run_cycle();
    let subscriber = &cycles.sink.cycle[0];
    let reader = Replay::new(&cycles.sink.host_data, subscriber);
    let mut config = pane_config(cycles.worker.config.clone());
    config.own_pane = subscriber.own_pane.clone();
    let mut co_viewer = consumer(config, fixture.runtime.clone(), reader);
    co_viewer.on_snapshot();
    let views = cycles.sink.host_data.lock().unwrap().views.clone();
    assert_eq!(views.lock().reductions.content, 2);
    assert_eq!(views.lock().reductions.unchanged, 0);
    cycles.run_cycle();
    assert!(
        !diag.log_path().unwrap().exists(),
        "ordinary ticks write no record"
    );
    cycles.worker.window.started -= Duration::from_secs(60);
    cycles.run_cycle();
    assert!(
        diag.log_path().unwrap().exists(),
        "the worker must emit its elapsed reduction window"
    );
    let records = diagnostic_events(&diag);
    assert_eq!(records.len(), 1);
    let record = serde_json::to_value(&records[0]).unwrap();
    assert_eq!(record["kind"], "fetch_cycle_stats");
    assert_eq!(record["cycles"], 3);
    assert_eq!(record["content_reductions"], 2);
    assert_eq!(record["unchanged_reductions"], 2);
    let triggers: u64 = [
        "backstop_cycles",
        "deadline_cycles",
        "normal_request_cycles",
        "fresh_panes_request_cycles",
        "hard_refresh_request_cycles",
    ]
    .map(|field| record[field].as_u64().unwrap())
    .into_iter()
    .sum();
    assert_eq!(triggers, 3);
    assert_eq!(record["unwatched_cycles"], 0);
    cycles.run_cycle();
    assert_eq!(diagnostic_events(&diag).len(), 1);
}

#[test]
fn fetch_window_attributes_merged_requests_deadlines_and_backstops() {
    let tick = Duration::from_millis(30);
    let (tx, rx) = std::sync::mpsc::channel();
    for request in [
        FetchRequest::default(),
        FetchRequest::fresh_panes(),
        FetchRequest::hard_refresh(),
    ] {
        tx.send(request).unwrap();
    }
    let sender = std::cell::RefCell::new(Some(tx));
    let completed = std::cell::Cell::new(0);
    let due = std::cell::Cell::new(None);
    let mut starts = Vec::new();
    let mut window = FetchWindow::default();
    drive(
        &rx,
        Duration::from_millis(5),
        || Some(tick),
        || completed.get() == 0 || completed.get() >= 4,
        || {
            if completed.get() != 3 {
                return None;
            }
            let at = due.get().unwrap_or_else(|| {
                let at = Instant::now() + tick;
                due.set(Some(at));
                at
            });
            Some(at)
        },
        |_, trigger, watched| {
            starts.push((trigger, watched));
            window.record(trigger, watched);
            completed.set(starts.len());
            match starts.len() {
                1 => sender
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .send(FetchRequest::default())
                    .unwrap(),
                2 => sender
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .send(FetchRequest::fresh_panes())
                    .unwrap(),
                5 => drop(sender.borrow_mut().take()),
                _ => {}
            }
        },
    );
    assert_eq!(
        starts,
        [
            (CycleTrigger::Request(FetchMode::HardRefresh), true),
            (CycleTrigger::Request(FetchMode::Normal), false),
            (CycleTrigger::Request(FetchMode::FreshPanes), false),
            (CycleTrigger::Deadline, false),
            (CycleTrigger::Backstop, true),
        ]
    );
    let views = super::super::views::ViewsHandle::default();
    let now = window.started + Duration::from_secs(60);
    let record = serde_json::to_value(window.finish(&views, now).unwrap()).unwrap();
    assert_eq!(record["kind"], "fetch_cycle_stats");
    assert_eq!(record["cycles"], 5);
    assert_eq!(record["unwatched_cycles"], 3);
    for field in [
        "backstop_cycles",
        "deadline_cycles",
        "normal_request_cycles",
        "fresh_panes_request_cycles",
        "hard_refresh_request_cycles",
    ] {
        assert_eq!(record[field], 1, "{field}");
    }
    assert!(window.finish(&views, now).is_none());
    let empty = serde_json::to_value(
        window
            .finish(&views, now + Duration::from_secs(60))
            .unwrap(),
    )
    .unwrap();
    for field in [
        "cycles",
        "backstop_cycles",
        "deadline_cycles",
        "normal_request_cycles",
        "fresh_panes_request_cycles",
        "hard_refresh_request_cycles",
        "unwatched_cycles",
    ] {
        assert_eq!(empty[field], 0, "{field}: reset at rollover");
    }
}

#[test]
fn idle_scale_cycles_advance_renderer_clocks_without_content_application() {
    let fixture = FetchFixture::new();
    let mut frame = crate::testkit::fleet::seed_scale_room(
        &fixture.state,
        &fixture.runtime,
        crate::testkit::fleet::ScaleRoom {
            agents: 200,
            panes: 100,
            ended_sessions: 5_000,
            orphan_contexts: 0,
        },
    )
    .unwrap();
    // A live room's plain shell: no agent, no derived process start, and the
    // producer's first-seen stamp.
    let mut panes = frame.to_pane_refs();
    let mut shell = panes[0].clone();
    shell.pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_shell");
    shell.cwd = Some("/repo".to_owned());
    shell.first_seen_at_ms = Some(frame.produced_at_ms - 60_000);
    panes.push(shell);
    frame = crate::sidebar::frame::assemble_frame(
        panes,
        frame.produced_at_ms,
        frame.session_name.clone(),
    );
    let now_ms = crate::utils::time::unix_now_ms();
    frame.presence = Some(crate::store::snapshot::PresenceSample {
        human_clients: 1,
        last_input_ms: Some(now_ms - 3_600_000),
        client_input_ms: Default::default(),
        client_views: Vec::new(),
        sampled_at_ms: now_ms,
    });
    let mut cycles =
        IdleCycleFixture::new(fixture.state.clone(), fixture.runtime.clone(), frame, 100);
    let mut renderers = consumers(&mut cycles);
    assert_eq!(renderers.len(), 100);
    let mut previous: Option<Arc<WorkspaceFold>> = None;
    for cycle in 0..3 {
        cycles.run_cycle();
        let fold = cycles
            .sink
            .host_data
            .lock()
            .unwrap()
            .views
            .lock()
            .fold
            .clone()
            .unwrap();
        assert!(
            fold.workspace.0.rows().any(|row| row.is_process()),
            "the room carries a plain shell row"
        );
        if let Some(previous) = &previous {
            let current = &fold.workspace.0;
            let previous = &previous.workspace.0;
            assert!(
                Arc::ptr_eq(&current.worktree_groups, &previous.worktree_groups),
                "equal groups must be shared across idle cycles"
            );
            assert!(Arc::ptr_eq(&current.agents, &previous.agents));
            assert!(Arc::ptr_eq(&current.agent_panes, &previous.agent_panes));
            assert!(Arc::ptr_eq(
                &current.fenced_sessions,
                &previous.fenced_sessions
            ));
            assert!(Arc::ptr_eq(
                current.resume_outcomes.as_ref().unwrap(),
                previous.resume_outcomes.as_ref().unwrap()
            ));
        }
        previous = Some(fold);
        for renderer in &mut renderers {
            let before = renderer.views.mirror().now;
            renderer.on_snapshot();
            assert!(
                renderer.views.mirror().now > before,
                "clock advances on cycle {cycle}"
            );
            assert!(matches!(
                renderer.views.mirror().presence,
                Some(crate::store::snapshot::SidebarPresence::Idle { .. })
            ));
            assert_eq!(
                renderer.pane.content_applications, 1,
                "only the first idle delivery applies content (cycle {cycle})"
            );
        }
    }
}

fn consumer(config: ServeConfig, runtime: RuntimePaths, reader: Replay) -> LoopState {
    {
        let mut views = reader.views.lock();
        if views.peek(&config.own_pane).is_none() {
            let (_, entry) = views.presentation(&config.own_pane, Instant::now(), false);
            // These fixtures start independent consumers, not carried client views.
            entry.cursor = Default::default();
        }
    }
    let mut state = LoopState::new(
        crate::sidebar_pane::app::clock::LoopClock::wall(),
        config,
        None,
        runtime.clone(),
        PathBuf::new(),
        crate::diag::DiagSink::disabled(),
        FetchHandle::new(std::sync::mpsc::channel().0, reader.completion),
        None,
        std::sync::mpsc::sync_channel(1).0,
        Default::default(),
        runtime,
    );
    state.share_views(reader.views, reader.cursor.lock().unwrap().revision);
    state
}

fn consumers(cycles: &mut IdleCycleFixture) -> Vec<LoopState> {
    cycles.sink.begin_cycle();
    cycles.cursors.clear();
    cycles
        .sink
        .cycle
        .iter()
        .map(|subscriber| {
            let mut config = pane_config(cycles.worker.config.clone());
            config.instance_id = subscriber.instance_id.clone();
            config.own_pane = subscriber.own_pane.clone();
            let reader = Replay::new(&cycles.sink.host_data, subscriber);
            consumer(config, cycles.worker.runtime.clone(), reader)
        })
        .collect()
}

#[test]
fn event_context_and_shared_input_changes_reach_every_idle_consumer() {
    let fixture = FetchFixture::new();
    let frame = crate::testkit::fleet::seed_scale_room(
        &fixture.state,
        &fixture.runtime,
        crate::testkit::fleet::ScaleRoom {
            agents: 2,
            panes: 2,
            ended_sessions: 0,
            orphan_contexts: 0,
        },
    )
    .unwrap();
    let target = frame.to_pane_refs()[0].pane_id.clone();
    crate::store::agent_context::write(
        &fixture.runtime,
        "claude",
        "agent-0",
        &serde_json::from_value(serde_json::json!({
            "source": "claude", "model_id": "claude-opus-4-8", "observed_at": jiff::Timestamp::now()
        }))
        .unwrap(),
        None,
        false,
    )
    .unwrap();
    let mut cycles =
        IdleCycleFixture::new(fixture.state.clone(), fixture.runtime.clone(), frame, 100);
    let mut renderers = consumers(&mut cycles);
    for _ in 0..2 {
        cycles.run_cycle();
        for renderer in &mut renderers {
            renderer.on_snapshot();
            assert_eq!(renderer.pane.content_applications, 1);
        }
    }

    let (new_subscriber, mut rx) = subscriber(&fixture, "99", "sidebar_new", 1, wake_channel().0);
    rx.views = cycles.sink.host_data.lock().unwrap().views.clone();
    let mut config = pane_config(cycles.worker.config.clone());
    config.instance_id = new_subscriber.instance_id.clone();
    config.own_pane = new_subscriber.own_pane.clone();
    subscribe(&cycles.sink.subscribers, new_subscriber);
    renderers.push(consumer(config, fixture.runtime.clone(), rx));
    cycles.run_cycle();
    for renderer in &mut renderers {
        renderer.on_snapshot();
        assert_eq!(
            renderer.pane.content_applications, 1,
            "new subscriber gets content while established consumers stay idle"
        );
    }

    for (index, change) in ["event", "context", "anchor", "filter"]
        .into_iter()
        .enumerate()
    {
        match change {
            "event" => crate::store::event_log::append(&fixture.state.events_log, &crate::testkit::fleet::registered_lifecycle(&fixture.workspace_id, 2)).unwrap(),
            "context" => crate::store::agent_context::write(&fixture.runtime, "claude", "agent-0", &serde_json::from_value(serde_json::json!({
                "source": "claude", "model_id": "claude-sonnet-4-6", "observed_at": jiff::Timestamp::now()
            })).unwrap(), None, false).unwrap(),
            "anchor" => crate::mux::focus_anchor::store(&fixture.runtime, &crate::mux::focus_anchor::FocusAnchor {
                nonce: crate::ids::FocusNonce::new(),
                session_name: crate::testkit::fleet::SESSION_NAME.to_owned(),
                pane_id: target.clone(),
                origin: crate::mux::focus_anchor::FocusOrigin::User,
                repair_generation: None,
                input_at_ms: None,
                issued_at_ms: crate::utils::time::unix_now_ms(),
                applied_at_ms: None,
                state: crate::mux::focus_anchor::FocusIntentState::Requested,
                    pre_action: Vec::new(), source_pane: None, placement: None, order: None,
            }).unwrap(),
            "filter" => crate::sidebar::body_filter::write(&fixture.runtime, &crate::sidebar::body_filter::BodyLens { query: Some("claude".into()), ..Default::default() }).unwrap(),
            _ => unreachable!(),
        }
        cycles.run_cycle();
        for renderer in &mut renderers {
            renderer.on_snapshot();
            if change == "context" {
                let agent = renderer
                    .views
                    .mirror()
                    .agents
                    .iter()
                    .find(|agent| agent.agent_id.as_str() == "agent-0")
                    .expect("seeded session remains visible");
                assert_eq!(
                    agent
                        .context
                        .as_ref()
                        .and_then(|context| context.model_id.as_deref()),
                    Some("claude-sonnet-4-6")
                );
            }
            assert_eq!(
                renderer.pane.content_applications,
                index as u64 + 2,
                "{change} reaches each consumer on the next cycle"
            );
        }
    }
}

#[test]
fn clock_thresholds_reach_every_consumer_as_content() {
    let fixture = FetchFixture::new();
    let start = jiff::Timestamp::from_second(1_750_000_000).unwrap();
    for presence in [true, false] {
        let mut live_pane = pane("terminal_7", "tab_1");
        live_pane.command = Some("claude".into());
        let mut frame = crate::sidebar::frame::assemble_frame(
            vec![live_pane.clone()],
            start.as_millisecond() as u64,
            "rimz-test",
        );
        frame.presence = Some(crate::store::snapshot::PresenceSample {
            human_clients: 1,
            last_input_ms: Some(start.as_millisecond() as u64),
            client_input_ms: Default::default(),
            client_views: Vec::new(),
            sampled_at_ms: start.as_millisecond() as u64,
        });
        let frame = Arc::new(frame);
        let mut cycles = IdleCycleFixture::new(
            fixture.state.clone(),
            fixture.runtime.clone(),
            (*frame).clone(),
            100,
        );
        let mut renderers = consumers(&mut cycles);
        let mut agent = crate::testkit::agent_state("claude", "stall", start);
        agent.status = crate::agents::AgentStatus::Running;
        agent.pane = Some(live_pane.clone());
        let threshold = if presence {
            SidebarSnapshot::build_with_agents(fixture.workspace_id.clone(), Vec::new(), start)
                .sidebar
                .afk_after_ms()
                / 1_000
        } else {
            120
        };
        for (step, seconds) in [threshold - 1, threshold].into_iter().enumerate() {
            let now = start + jiff::SignedDuration::from_secs(seconds as i64);
            let mut snapshot = SidebarSnapshot::build_with_agents(
                fixture.workspace_id.clone(),
                if presence {
                    Vec::new()
                } else {
                    vec![agent.clone()]
                },
                now,
            );
            if !presence {
                snapshot.attention.stalled_after_secs = std::num::NonZeroU32::new(120).unwrap();
                snapshot = snapshot.with_live_panes(vec![live_pane.clone()], None);
            }
            let projected = WorkspaceFold {
                sampled_at: Instant::now(),
                workspace: WorkspaceSnapshot(snapshot),
                frame: Some(frame.clone()),
            };
            cycles.sink.publish(Ok((
                Arc::new(projected),
                FetchPhase::Final,
                SnapshotSource::Cached,
            )));
            for renderer in &mut renderers {
                renderer.on_snapshot();
                assert_eq!(renderer.pane.content_applications, step as u64 + 1);
                if presence {
                    assert_eq!(
                        matches!(
                            renderer.views.mirror().presence,
                            Some(crate::store::snapshot::SidebarPresence::Idle { .. })
                        ),
                        step == 1
                    );
                } else {
                    assert_eq!(
                        renderer.views.mirror().rows().next().unwrap().status(),
                        Some(if step == 0 {
                            crate::agents::AgentStatus::Running
                        } else {
                            crate::agents::AgentStatus::Failed
                        })
                    );
                }
            }
        }
    }
}

fn assert_shared_fields(shown: &SidebarSnapshot, original: &SidebarSnapshot) {
    assert!(Arc::ptr_eq(
        &shown.worktree_groups,
        &original.worktree_groups
    ));
    assert!(Arc::ptr_eq(&shown.agents, &original.agents));
    assert!(Arc::ptr_eq(
        &shown.fenced_sessions,
        &original.fenced_sessions
    ));
    assert!(Arc::ptr_eq(&shown.agent_panes, &original.agent_panes));
    for (group, original) in shown
        .worktree_groups
        .iter()
        .zip(original.worktree_groups.iter())
    {
        assert!(Arc::ptr_eq(&group.rows, &original.rows));
    }
    if let (Some(shown), Some(original)) = (&shown.resume_outcomes, &original.resume_outcomes) {
        assert!(Arc::ptr_eq(shown, original));
    }
}

#[test]
fn steady_state_fusion_and_gate_preserve_shared_fields() {
    use crate::sidebar_pane::app::{gate, state::RenderState};
    let fixture = FetchFixture::new();
    let shared = crate::sidebar_pane::app::fixtures::agent_snapshot(&fixture.workspace_id);
    let frame = crate::sidebar::frame::assemble_frame(Vec::new(), 1, "rimz-test");
    let own = PaneId::from_parts(MuxName::Zellij, "sidebar_absent");
    let projected = project_local(WorkspaceSnapshot(shared.clone()), Some(&frame), Some(&own));
    let (fused, baseline, _) =
        crate::sidebar::fuse::fuse_owned(projected, Default::default(), None, 1);
    assert!(baseline.is_none());
    assert_shared_fields(&fused, &shared);
    let (state, _, rejected, escaped, _) = gate::apply_gate(
        RenderState {
            snapshot: fused,
            health: Default::default(),
        },
        true,
        &shared,
        &Default::default(),
        shared.now,
    );
    assert!(!rejected && !escaped);
    assert_shared_fields(&state.snapshot, &shared);
}

#[test]
fn publication_shares_agent_scaled_fields_at_room_scale() {
    for count in [24, 100] {
        let fixture = FetchFixture::new();
        let mut shared = crate::sidebar_pane::app::fixtures::agent_snapshot(&fixture.workspace_id);
        let template = shared.worktree_groups[0].clone();
        Arc::make_mut(&mut shared.worktree_groups).clear();
        for group_index in 0..4 {
            let mut group = template.clone();
            Arc::make_mut(&mut group.rows).clear();
            for index in 0..50 {
                let mut row = template.rows[0].clone();
                row.id = format!("row-{group_index}-{index}");
                Arc::make_mut(&mut group.rows).push(row);
            }
            Arc::make_mut(&mut shared.worktree_groups).push(group);
        }
        Arc::make_mut(&mut shared.agents).clear();
        for index in 0..200 {
            Arc::make_mut(&mut shared.agents).push(crate::testkit::agent_state(
                "claude",
                &format!("agent-{index}"),
                jiff::Timestamp::UNIX_EPOCH,
            ));
        }
        for index in 0..4000 {
            Arc::make_mut(&mut shared.fenced_sessions).insert((
                AgentKind::new_unchecked("claude"),
                AgentSessionId::from(format!("ended-{index}")),
            ));
        }
        shared.value_tally = Some(crate::SpendTally::default().into());
        shared.workspace_value_tally = Some(crate::SpendTally::default().into());
        let retained = shared.clone();
        let subscribers = Subscribers::default();
        let mut receivers = Vec::new();
        for index in 0..count {
            let (sub, rx) = subscriber(
                &fixture,
                &format!("{index:02}"),
                &format!("sidebar_{index}"),
                2,
                wake_channel().0,
            );
            subscribe(&subscribers, sub);
            receivers.push(rx);
        }
        let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());

        let projected = WorkspaceFold {
            sampled_at: Instant::now(),
            workspace: WorkspaceSnapshot(shared),
            frame: Some(Arc::new(crate::sidebar::frame::assemble_frame(
                Vec::new(),
                1,
                "rimz-test",
            ))),
        };
        sink.publish(Ok((
            Arc::new(projected),
            FetchPhase::Final,
            SnapshotSource::Cached,
        )));
        let delivered: Vec<_> = receivers
            .iter()
            .map(|rx| rx.first_unseen().unwrap())
            .collect();
        for update in &delivered {
            let shown = snapshot(update);
            assert_eq!(shown.rows().count(), 200);
            assert_eq!(shown.agents.len(), 200);
            assert_eq!(shown.fenced_sessions.len(), 4000);
            assert_shared_fields(shown, &retained);
            for (shown, retained) in [
                (&shown.value_tally, &retained.value_tally),
                (
                    &shown.workspace_value_tally,
                    &retained.workspace_value_tally,
                ),
            ] {
                assert!(std::ptr::eq(
                    &shown.as_ref().unwrap().headline,
                    &retained.as_ref().unwrap().headline,
                ));
            }
        }
    }
}

#[test]
fn unchanged_pane_overlays_keep_group_vector_shared() {
    let fixture = FetchFixture::new();
    let shared = crate::sidebar_pane::app::fixtures::agent_snapshot(&fixture.workspace_id);
    let mut local = shared.clone();

    let missing = PaneId::from_parts(MuxName::Zellij, "sidebar_absent");
    local.remove_pane_rows(&missing);
    local.overlay_pane_command(&missing, "zsh");
    let present = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    local.overlay_pane_command(&present, "zsh");
    local.overlay_pane_command(&present, "rimz");
    local.sort_groups_for_presentation();
    crate::sidebar_pane::app::state::set_rows_unread(&mut local, &["absent".into()], false);
    assert_shared_fields(&local, &shared);
}

#[test]
fn unread_write_back_copies_only_the_changed_group() {
    let fixture = FetchFixture::new();
    let subscribers = Subscribers::default();
    let (elder, elder_rx) = subscriber(&fixture, "01", "sidebar_1", 2, wake_channel().0);
    let (younger, younger_rx) = subscriber(&fixture, "02", "sidebar_2", 2, wake_channel().0);
    subscribe(&subscribers, elder);
    subscribe(&subscribers, younger);
    let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
    let mut shared = crate::sidebar_pane::app::fixtures::agent_snapshot(&fixture.workspace_id);
    let mut second = shared.worktree_groups[0].rows[0].clone();
    second.id = "second".into();
    Arc::make_mut(&mut Arc::make_mut(&mut shared.worktree_groups)[0].rows).push(second);
    for row in Arc::make_mut(&mut Arc::make_mut(&mut shared.worktree_groups)[0].rows) {
        row.as_agent_mut().unwrap().status = crate::agents::AgentStatus::Idle;
    }
    let mut unchanged = shared.worktree_groups[0].clone();
    Arc::make_mut(&mut unchanged.rows).truncate(1);
    Arc::make_mut(&mut unchanged.rows)[0].id = "unchanged".into();
    Arc::make_mut(&mut shared.worktree_groups).push(unchanged);
    let mut worker = fixture.worker();
    // The entry first, so it records attention and clears no bit set below.
    crate::sidebar::engine::reconcile_final_fold(&worker.runtime, &mut shared);
    for row in Arc::make_mut(&mut Arc::make_mut(&mut shared.worktree_groups)[0].rows) {
        row.unread = true;
    }
    let retained = shared.clone();
    let projected = frameless(shared);

    worker.publish_fold(
        &fixture.state,
        projected,
        FetchPhase::Final,
        SnapshotSource::Cached,
        &mut sink,
    );
    for rx in [elder_rx, younger_rx] {
        let update = rx.first_unseen().unwrap();
        let shown = snapshot(&update);
        assert!(shown.rows().all(|row| !row.unread));
        assert!(!Arc::ptr_eq(
            &shown.worktree_groups,
            &retained.worktree_groups
        ));
        assert!(Arc::ptr_eq(&shown.agents, &retained.agents));
        assert!(Arc::ptr_eq(
            &shown.fenced_sessions,
            &retained.fenced_sessions
        ));
        assert!(Arc::ptr_eq(&shown.agent_panes, &retained.agent_panes));
        for group in shown.worktree_groups.iter() {
            let unchanged = group.rows.iter().any(|row| row.id == "unchanged");
            let original = &retained.worktree_groups[usize::from(unchanged)];
            assert_eq!(Arc::ptr_eq(&group.rows, &original.rows), unchanged);
        }
    }
    assert!(
        retained.worktree_groups[0]
            .rows
            .iter()
            .all(|row| row.unread)
    );
}

struct Replay {
    views: Arc<super::super::views::ViewsHandle>,
    cursor: Mutex<super::super::views::Cursor>,
    completion: Arc<AtomicBool>,
    own_pane: PaneId,
}

impl Replay {
    fn new(host_data: &Mutex<HostData>, subscriber: &Subscriber) -> Self {
        Self {
            views: host_data.lock().unwrap().views.clone(),
            cursor: Mutex::default(),
            completion: subscriber.completion.clone(),
            own_pane: subscriber.own_pane.clone(),
        }
    }

    /// Every outcome the cursor has not seen yet, oldest first.
    fn take_unseen(&self) -> Vec<FetchUpdate> {
        let views = self.views.lock();
        let mut cursor = self.cursor.lock().unwrap();
        let updates = views
            .latest
            .since(cursor.revision)
            .into_iter()
            .map(|update| {
                cursor.replay(
                    update,
                    |fold| LoopState::project_fold(fold, Some(&self.own_pane), None),
                    true,
                )
            })
            .collect();
        cursor.revision = views.revision;
        updates
    }

    /// Takes every unseen outcome and returns the first.
    fn first_unseen(&self) -> Result<FetchUpdate, std::sync::mpsc::TryRecvError> {
        self.take_unseen()
            .into_iter()
            .next()
            .ok_or(std::sync::mpsc::TryRecvError::Empty)
    }

    /// Polls `first_unseen` until an outcome arrives or five seconds pass.
    fn wait_first_unseen(&self) -> Result<FetchUpdate, NoOutcomeWithin5s> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(update) = self.first_unseen() {
                return Ok(update);
            }
            if Instant::now() >= deadline {
                return Err(NoOutcomeWithin5s);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[derive(Debug)]
struct NoOutcomeWithin5s;

/// The single sink's synthetic owner; a producing fixture lists it so the witness is present.
const SINGLE_SINK_PANE: &str = "sidebar_0";

fn single_sink(host_data: Arc<Mutex<HostData>>, wake: SyncSender<Wakeup>) -> (ResultSink, Replay) {
    sink_for_pane(
        host_data,
        wake,
        PaneId::from_parts(MuxName::Zellij, SINGLE_SINK_PANE),
    )
}

fn sink_for_pane(
    host_data: Arc<Mutex<HostData>>,
    wake: SyncSender<Wakeup>,
    own_pane: PaneId,
) -> (ResultSink, Replay) {
    let subscriber = Subscriber {
        mirror_offer: Arc::default(),
        deferred_revision: Arc::default(),
        instance_id: SidebarInstanceId::new(),
        own_pane,
        tick_seconds: 1,
        completion: Arc::default(),
        wake,
    };
    let reader = Replay::new(&host_data, &subscriber);
    let subscribers = Arc::new(Mutex::new(BTreeMap::from([(
        subscriber.instance_id.as_str().to_owned(),
        subscriber,
    )])));
    (ResultSink::shared(subscribers, host_data), reader)
}

fn frameless(snapshot: SidebarSnapshot) -> WorkspaceFold {
    WorkspaceFold {
        sampled_at: Instant::now(),
        workspace: WorkspaceSnapshot(snapshot),
        frame: None,
    }
}

fn wake_channel() -> (SyncSender<Wakeup>, std::sync::mpsc::Receiver<Wakeup>) {
    std::sync::mpsc::sync_channel(64)
}

fn guarded_reader() -> (tempfile::TempDir, RollupCursor) {
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(workspace(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    (dir, RollupCursor::new())
}

fn run_cycle(
    worker: &mut FetchWorker,
    state: &StatePaths,
    request: FetchRequest,
    host_data: Arc<Mutex<HostData>>,
) -> Vec<FetchUpdate> {
    run_cycle_for_pane(
        worker,
        state,
        request,
        host_data,
        PaneId::from_parts(MuxName::Zellij, SINGLE_SINK_PANE),
    )
}

/// Runs one cycle with `own_pane` as the sink's witness, for a production over a real topology
/// cache, which cannot list the synthetic [`SINGLE_SINK_PANE`].
fn run_cycle_for_pane(
    worker: &mut FetchWorker,
    state: &StatePaths,
    request: FetchRequest,
    host_data: Arc<Mutex<HostData>>,
    own_pane: PaneId,
) -> Vec<FetchUpdate> {
    let (mut sink, reader) = sink_for_pane(host_data, wake_channel().0, own_pane);
    reader.cursor.lock().unwrap().revision = reader.views.lock().revision;
    worker.run_cycle(
        state,
        request,
        CycleTrigger::Request(request.mode),
        true,
        &mut sink,
    );
    reader
        .take_unseen()
        .into_iter()
        .map(|update| update.into_parts().0)
        .collect()
}

fn snapshot(update: &FetchUpdate) -> &SidebarSnapshot {
    match update {
        FetchUpdate::Shared { update, .. } => snapshot(update),
        FetchUpdate::Snapshot { snapshot, .. } => snapshot,
        FetchUpdate::Fold { .. } => panic!("expected a projected snapshot"),
        FetchUpdate::Unchanged { .. } => panic!("expected content, got clock-only delivery"),
        FetchUpdate::Failed { error, .. } => panic!("expected snapshot, got: {error}"),
    }
}

#[test]
fn produce_guard_maps_failures_and_suppresses_renderer_panic_diagnostics() {
    let (_dir, mut reader) = guarded_reader();
    let result: std::result::Result<SidebarSnapshot, String> =
        run_produce_guarded(&mut reader, |_| {
            Err(crate::sidebar::produce::ProduceErr::Fixture {
                path: PathBuf::from("/nonexistent/panes.json"),
                reason: "injected failure".to_owned(),
            })
        });
    assert!(result.unwrap_err().contains("injected failure"));

    let _hook_guard = crate::sidebar_pane::app::PANIC_HOOK_TEST_LOCK
        .lock()
        .unwrap();
    let observed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed_hook = observed.clone();
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |_| {
        observed_hook.store(
            super::super::produce_panic_diagnostic_suppressed(),
            std::sync::atomic::Ordering::SeqCst,
        );
    }));

    let result: std::result::Result<SidebarSnapshot, String> =
        run_produce_guarded(&mut reader, |_| panic!("boom"));
    std::panic::set_hook(previous_hook);

    assert_eq!(result.unwrap_err(), "sidebar produce panicked: boom");
    assert!(
        observed.load(std::sync::atomic::Ordering::SeqCst),
        "caught producer panics run under the diagnostic-suppression guard"
    );
}

#[test]
fn refresh_override_stamps_folded_snapshot() {
    let fixture = FetchFixture::new();
    let mut folded = SidebarSnapshot::build_with_agents(
        fixture.workspace_id.clone(),
        Vec::new(),
        jiff::Timestamp::UNIX_EPOCH,
    );
    folded.theme.display.refresh_ms = 250;
    let subscribers = Subscribers::default();
    let mut readers = Vec::new();
    for id in ["01", "02"] {
        let (subscriber, reader) =
            subscriber(&fixture, id, &format!("sidebar_{id}"), 1, wake_channel().0);
        subscribe(&subscribers, subscriber);
        readers.push(reader);
    }
    let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
    sink.publish(Ok((
        Arc::new(frameless(folded)),
        FetchPhase::Final,
        SnapshotSource::Cached,
    )));
    for reader in readers {
        let mut config = pane_config(fixture.worker().config);
        config.own_pane = reader.own_pane.clone();
        config.refresh_ms_override = Some(50);
        let mut renderer = consumer(config, fixture.runtime.clone(), reader);
        renderer.on_snapshot();
        assert_eq!(renderer.views.mirror().theme.display.refresh_ms, 50);
        assert_eq!(
            renderer.views.mirror().theme.display.resolved_refresh_ms(),
            50
        );
    }
    assert_eq!(
        fixture
            .host_data
            .lock()
            .unwrap()
            .views
            .lock()
            .fold
            .as_ref()
            .unwrap()
            .workspace
            .snapshot()
            .theme
            .display
            .refresh_ms,
        250
    );
}

#[test]
fn notification_panes_target_agent_panes() {
    let first = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let second = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let notification = Notification {
        agents: vec![
            notification_agent("a1", Some(first.clone())),
            notification_agent("a2", None),
            notification_agent("a3", Some(second.clone())),
        ],
        notification_kind: NotificationKind::Coalesced,
        title: "RimZ: 3 agents need attention".to_owned(),
        body: "a1: waiting | a2: failed | a3: waiting".to_owned(),
        unread_count: None,
    };

    assert_eq!(notification_panes(&notification), vec![first, second]);
}

#[test]
fn reconciled_unread_is_published_before_notice_and_permits_the_younger_bell() {
    use super::super::notify::{BellDecision, bell_decision};

    let fixture = FetchFixture::new();
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let runtime = RuntimePaths::under(fixture.workspace_id.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    UnreadEpisodes::materialize(&runtime).unwrap();
    let mut worker = fixture.worker();
    worker.runtime = runtime.clone();
    let (observer_tx, _observer_rx) = std::sync::mpsc::sync_channel(64);
    worker.observer = Some(crate::sidebar::observe::RoomObserver::new(
        observer_tx,
        Arc::default(),
    ));
    worker.config.notification_prefs.coalesce_ms = 0;
    let subscribers = Subscribers::default();
    let (elder, elder_rx) = subscriber(&fixture, "01", "terminal_7", 2, wake_channel().0);
    let (wake, notices) = wake_channel();
    let (younger, younger_rx) = subscriber(&fixture, "02", "terminal_8", 2, wake);
    subscribe(&subscribers, elder);
    subscribe(&subscribers, younger);
    let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
    let mut shared = crate::sidebar_pane::app::fixtures::agent_snapshot(&fixture.workspace_id);
    let birth_ms = shared.now.as_millisecond();
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut shared.worktree_groups)[0].rows)
        [0]
    .as_agent_mut()
    .unwrap()
    .status = crate::agents::AgentStatus::Waiting;
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut shared.worktree_groups)[0].rows)
        [0]
    .pane = Some(pane("terminal_9", "tab_2"));
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    let frame = Arc::new(crate::sidebar::frame::assemble_frame(
        vec![
            pane("terminal_7", "tab_1"),
            pane("terminal_8", "tab_2"),
            pane("terminal_9", "tab_2"),
        ],
        crate::utils::time::unix_now_ms(),
        "rimz-test",
    ));
    let projected = WorkspaceFold {
        sampled_at: Instant::now(),
        workspace: WorkspaceSnapshot(shared),
        frame: Some(frame),
    };
    worker.publish_fold(
        &fixture.state,
        projected,
        FetchPhase::Final,
        SnapshotSource::Cached,
        &mut sink,
    );

    assert!(
        snapshot(&elder_rx.wait_first_unseen().unwrap())
            .rows()
            .any(|row| row.unread)
    );
    let younger = younger_rx.wait_first_unseen().unwrap();
    assert_eq!(
        snapshot(&younger).rows().next().unwrap().attention_at_ms,
        Some(birth_ms)
    );
    let FetchUpdate::Shared { context, .. } = &younger else {
        panic!("shared observation missing");
    };
    assert_eq!(
        context.observation.as_ref().unwrap().rows[0].attention_at_ms,
        Some(birth_ms)
    );
    assert!(
        snapshot(&younger).rows().any(|row| row.unread),
        "this publication must carry the newly reconciled episode"
    );
    assert!(
        sink.host_data
            .lock()
            .unwrap()
            .views
            .lock()
            .fold
            .as_ref()
            .unwrap()
            .workspace
            .snapshot()
            .rows()
            .any(|row| row.unread),
        "a new attachment gets the post-notification unread fold too"
    );
    let mut plane = super::super::plane::DataPlane::detached();
    plane.views = fixture.host_data.lock().unwrap().views.clone();
    let mut config = pane_config(worker.config.clone());
    config.instance_id = SidebarInstanceId::new();
    let subscription = plane.subscribe(&config, wake_channel().0);
    assert!(
        subscription
            .seed
            .unwrap()
            .workspace
            .snapshot()
            .rows()
            .any(|row| row.unread)
    );
    assert_eq!(
        notices.recv_timeout(Duration::from_secs(1)).unwrap(),
        Wakeup::Snapshot,
        "the snapshot wake precedes the notice"
    );
    let Wakeup::Event(notice) = notices.recv_timeout(Duration::from_secs(1)).unwrap() else {
        panic!("expected notification");
    };
    let notice = notice.event;
    assert!(
        matches!(notice, SidebarEvent::Notify { ref panes, recheck_unread: true, .. } if panes.as_slice() == std::slice::from_ref(&target))
    );
    assert_eq!(
        bell_decision(snapshot(&younger), &[target], true),
        BellDecision::Fired
    );
}

#[test]
fn a_worker_notification_reaches_every_subscribed_pane_after_its_snapshot() {
    let fixture = FetchFixture::new();
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let runtime = RuntimePaths::under(fixture.workspace_id.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    UnreadEpisodes::materialize(&runtime).unwrap();
    let mut worker = fixture.worker();
    worker.runtime = runtime.clone();
    worker.config.notification_prefs.coalesce_ms = 0;
    worker.config.notification_prefs.enabled = true;
    let subscribers = Subscribers::default();
    let mut receivers = Vec::new();
    for (id, own) in [("01", "terminal_7"), ("02", "terminal_8")] {
        let (wake, inbox) = wake_channel();
        let (sub, rx) = subscriber(&fixture, id, own, 2, wake);
        receivers.push((inbox, rx));
        subscribe(&subscribers, sub);
    }
    let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
    let mut shared = crate::sidebar_pane::app::fixtures::agent_snapshot(&fixture.workspace_id);
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut shared.worktree_groups)[0].rows)
        [0]
    .as_agent_mut()
    .unwrap()
    .status = crate::agents::AgentStatus::Waiting;
    let frame = Arc::new(crate::sidebar::frame::assemble_frame(
        vec![pane("terminal_7", "tab_1"), pane("terminal_8", "tab_2")],
        crate::utils::time::unix_now_ms(),
        "rimz-test",
    ));
    let projected = WorkspaceFold {
        sampled_at: Instant::now(),
        workspace: WorkspaceSnapshot(shared),
        frame: Some(frame),
    };
    worker.publish_fold(
        &fixture.state,
        projected,
        FetchPhase::Final,
        SnapshotSource::Cached,
        &mut sink,
    );
    for (inbox, rx) in receivers {
        assert_eq!(
            inbox.recv_timeout(Duration::from_secs(1)).unwrap(),
            Wakeup::Snapshot
        );
        assert!(
            snapshot(&rx.wait_first_unseen().unwrap())
                .rows()
                .any(|row| row.unread)
        );
        let Wakeup::Event(envelope) = inbox.recv_timeout(Duration::from_secs(1)).unwrap() else {
            panic!("expected notification");
        };
        assert_eq!(envelope.workspace_id, fixture.workspace_id);
        assert_eq!(envelope.session_name.as_deref(), Some("rimz-test"));
        assert!(matches!(envelope.event, SidebarEvent::Notify { .. }));
    }
}

#[test]
fn diagnostics_name_link_alerts() {
    let dir = tempfile::tempdir().unwrap();
    let sink =
        crate::diag::DiagSink::under(dir.path().to_path_buf(), workspace(), "rimz-test", None);
    emit_link_alert(
        &sink,
        LinkAlert {
            tier: crate::ids::LinkTier::Degraded,
            rtt_ms: Some(230),
            miss_pct: 4,
            since_ms: 10,
            recovered_after_ms: None,
        },
    );

    let events = diagnostic_events(&sink);
    assert!(matches!(
        &events[0],
        crate::diag::record::DiagEvent::LinkAlert {
            tier: crate::ids::LinkTier::Degraded,
            rtt_ms: Some(230),
            miss_pct: 4,
            since_ms: 10,
            recovered_after_ms: None,
        }
    ));
}

/// One forced cycle folds retained inputs, then produces on the same warm cursor and delivers the
/// final reconciling outcome. The pane producer is seeded in memory and heavy lanes are
/// pre-published fresh, so the hermetic cycle forks nothing.
#[test]
fn forced_cycle_retains_the_reconciling_produce_for_a_stalled_renderer() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = workspace();
    let state = StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap();
    let runtime = RuntimePaths::under(workspace_id.clone(), &dir.path().join("runtime")).unwrap();
    state.ensure_dirs().unwrap();
    runtime.ensure_dirs().unwrap();

    let now_ms = crate::utils::time::unix_now_ms();
    let frame = crate::sidebar::frame::assemble_frame(
        vec![pane("terminal_7", "tab_1"), pane(SINGLE_SINK_PANE, "tab_1")],
        now_ms,
        "rimz-test",
    );
    crate::agents::spending::write_provider_spending_cache(
        &runtime.shared_provider_spending_path(),
        &crate::agents::spending::ProviderSpendingCache {
            refreshed_at_ms: now_ms,
            day_cutoff_secs: crate::agents::spending::local_day_start_secs(now_ms / 1000, None)
                .unwrap(),
            timezone: "UTC".into(),
            chart: crate::agents::spending::ChartSpend {
                today: (now_ms / 86_400_000) as i64,
                ..Default::default()
            },
            spending: crate::agents::spending::Spending::default(),
            ..Default::default()
        },
    );
    let accounts = crate::agents::account::AccountsCache {
        logins: crate::agents::known_kinds()
            .map(|kind| {
                (
                    crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(kind)),
                    crate::agents::account::ProviderRecord {
                        consecutive_failures: 0,
                        version_probed_at_ms: None,
                        inputs_stamp: None,
                        profile: None,
                        probe_error: None,
                        login: None,
                        probed_at_ms: now_ms,
                        ok: true,
                        account: None,
                        login_at_ms: None,
                        stamps: Default::default(),
                        live_credentials: Default::default(),
                    },
                )
            })
            .collect(),
    };
    std::fs::write(
        runtime.shared_accounts_path(),
        serde_json::to_vec(&accounts).unwrap(),
    )
    .unwrap();

    let config = test_config(workspace_id);
    let request = FetchRequest {
        mode: FetchMode::HardRefresh,
        ..FetchRequest::default()
    };
    let producer = PaneProducer::seeded(&runtime, &config.session_name);
    let mut worker = FetchWorker::new(
        config,
        runtime,
        crate::diag::DiagSink::disabled(),
        producer,
        None,
    );
    let inputs = HostInputs::from_frame(frame);
    worker.producer.seed_test_frame(Some(inputs.frame.clone()));
    let outcomes = run_cycle(
        &mut worker,
        &state,
        request,
        Arc::new(Mutex::new(HostData {
            inputs: Some(inputs),
            ..Default::default()
        })),
    );

    assert_eq!(
        outcomes.len(),
        1,
        "the reconciling produce replaces the unread fast snapshot"
    );
    let produced = &outcomes[0];
    assert!(produced.is_final(), "the produce closes the cycle");
    assert!(matches!(
        produced,
        FetchUpdate::Snapshot {
            source: SnapshotSource::Produced,
            ..
        }
    ));
    let produced_snapshot = snapshot(produced);
    assert!(
        !produced_snapshot.worktree_groups.is_empty(),
        "the produce folds the same pane frame"
    );
}

#[test]
fn produce_gate_bounds_normal_attempts_and_forces_refreshes() {
    let tick = Duration::from_secs(1);
    let start = Instant::now();
    for (name, mode, frame_age_ms, expected) in [
        (
            "fresh producer frame skips produce",
            FetchMode::Normal,
            Some(100),
            false,
        ),
        (
            "stale producer frame produces",
            FetchMode::Normal,
            Some(1000),
            true,
        ),
        ("cold producer produces", FetchMode::Normal, None, true),
        (
            "producer-only freshness stays producer-only",
            FetchMode::FreshPanes,
            Some(0),
            true,
        ),
        (
            "producer hard refresh produces",
            FetchMode::HardRefresh,
            Some(0),
            true,
        ),
    ] {
        let mut cadence = ProducerCadence::default();
        assert_eq!(
            cadence.start_attempt_if_due(mode, frame_age_ms, tick, start),
            expected,
            "{name}"
        );
    }
}

#[test]
fn produce_gate_throttles_cold_stale_and_failed_attempts_at_tick_boundary() {
    let tick = Duration::from_secs(1);
    let start = Instant::now();
    let mut cadence = ProducerCadence::default();

    assert!(cadence.start_attempt_if_due(FetchMode::Normal, None, tick, start));
    assert!(
        !cadence.start_attempt_if_due(
            FetchMode::Normal,
            Some(10_000),
            tick,
            start + tick - Duration::from_nanos(1),
        ),
        "recording before the produce path throttles a failed cold attempt",
    );
    assert!(cadence.start_attempt_if_due(FetchMode::Normal, Some(10_000), tick, start + tick,));
}

#[test]
fn produce_gate_forced_attempts_bypass_and_advance_local_cadence() {
    let tick = Duration::from_secs(1);
    let start = Instant::now();
    let mut cadence = ProducerCadence::default();

    assert!(cadence.start_attempt_if_due(FetchMode::Normal, None, tick, start));
    let forced_at = start + Duration::from_millis(10);
    assert!(cadence.start_attempt_if_due(FetchMode::FreshPanes, Some(0), tick, forced_at,));
    assert!(cadence.start_attempt_if_due(
        FetchMode::HardRefresh,
        Some(0),
        tick,
        forced_at + Duration::from_millis(10),
    ));
    assert!(
        !cadence.start_attempt_if_due(FetchMode::Normal, Some(10_000), tick, forced_at + tick,)
    );
}

#[test]
fn tab_name_memo_deduplicates_within_one_pane_observation() {
    let mut frame =
        crate::sidebar::frame::assemble_frame(vec![pane("terminal_7", "tab_1")], 12, "rimz-test");
    frame.topology_stamp_ms = Some(11);
    let anchor = PaneId::from_parts(MuxName::Zellij, "terminal_7");
    let rename = crate::sidebar::produce::tab_status::TabRename {
        anchor: anchor.clone(),
        desired_name: "#feat ?".to_owned(),
        intent: crate::mux::tab_name::TabNameIntent::Status {
            observed: "#feat".to_owned(),
        },
    };
    let mut memo = TabNameMemo::default();

    assert_eq!(
        memo.pending(&frame, vec![rename.clone()]),
        vec![rename.clone()]
    );
    assert!(
        memo.pending(&frame, vec![rename.clone()]).is_empty(),
        "the same desired name is attempted once per pane observation",
    );

    let changed = crate::sidebar::produce::tab_status::TabRename {
        desired_name: "#feat !".to_owned(),
        ..rename.clone()
    };
    assert_eq!(
        memo.pending(&frame, vec![changed.clone()]),
        vec![changed.clone()],
        "a status change within the same observation still dispatches",
    );

    frame.observed_at_ms += 1;
    assert_eq!(
        memo.pending(&frame, vec![changed.clone()]),
        vec![changed],
        "a fresh pane observation permits a retry",
    );
}

#[test]
fn released_tab_deduplicates_and_settles_on_the_next_observation() {
    let mut pane = pane("terminal_7", "tab_1");
    pane.title = Some("opus".to_owned());
    pane.view_name = Some("opus".to_owned());
    let mut frame = crate::sidebar::frame::assemble_frame(vec![pane], 12, "rimz-test");
    frame.tabs[0].naming.owner = Some(crate::mux::tab_name::TabOwnerRecord {
        base: "opus".to_owned(),
        founders: Vec::new(),
    });
    let snapshot = SidebarSnapshot::build_with_agents(
        crate::ids::WorkspaceId::parse("ws_0123456789abcdef01234567").expect("workspace"),
        Vec::new(),
        jiff::Timestamp::from_second(1_700_000_000).expect("time"),
    );
    let mut memo = TabNameMemo::default();
    let renames =
        crate::sidebar::produce::tab_status::desired_tab_renames(&snapshot, &frame, "zsh");
    assert!(matches!(
        renames[0].intent,
        crate::mux::tab_name::TabNameIntent::Release { .. }
    ));
    assert_eq!(memo.pending(&frame, renames.clone()).len(), 1);
    assert!(memo.pending(&frame, renames).is_empty());
    frame.observed_at_ms += 1;
    frame.tabs[0].name = Some("zsh".to_owned());
    let renames =
        crate::sidebar::produce::tab_status::desired_tab_renames(&snapshot, &frame, "zsh");
    assert!(memo.pending(&frame, renames).is_empty());
}

fn notification_agent(id: &str, pane_id: Option<PaneId>) -> NotificationAgent {
    NotificationAgent {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from(id),
        label: format!("claude {id}"),
        handle: format!("claude {id}"),
        worktree: None,
        task: None,
        pane_id,
        root: None,
        ask_id: None,
        new_status: None,
    }
}

fn test_config(workspace_id: WorkspaceId) -> RoomConfig {
    RoomConfig {
        workspace_id,
        mux: MuxName::Zellij,
        session_name: "rimz-test".to_owned(),
        tick_seconds: 2,
        timezone: jiff::tz::TimeZone::UTC,
        notification_prefs: NotificationsPrefs::default(),
    }
}

/// A synthetic, non-addressable owner that collides with no fixture pane.
fn sidebar_pane(instance_id: &SidebarInstanceId) -> PaneId {
    PaneId::from_parts(MuxName::Zellij, format!("sidebar_{}", instance_id.as_str()))
}

fn pane_config(room: RoomConfig) -> ServeConfig {
    let instance_id = SidebarInstanceId::new();
    ServeConfig {
        own_pane: sidebar_pane(&instance_id),
        instance_id,
        tick_seconds: room.tick_seconds,
        refresh_ms_override: None,
        room,
    }
}

fn diagnostic_events(sink: &crate::diag::DiagSink) -> Vec<crate::diag::record::DiagEvent> {
    std::fs::read_to_string(sink.log_path().unwrap())
        .expect("diagnostic log")
        .lines()
        .map(|line| {
            serde_json::from_str::<crate::diag::record::DiagEnvelope>(line)
                .expect("diagnostic envelope")
                .event
        })
        .collect()
}

struct FetchFixture {
    _dir: tempfile::TempDir,
    workspace_id: WorkspaceId,
    state: StatePaths,
    runtime: RuntimePaths,
    host_data: Arc<Mutex<HostData>>,
}

#[test]
fn retained_fold_is_stamped_before_its_first_input_read() {
    let fixture = FetchFixture::new();
    let mut worker = fixture.worker();
    let read_at = Arc::new(Mutex::new(None));
    let observed = read_at.clone();
    worker.on_read = Some(Box::new(move || {
        *observed.lock().unwrap() = Some(Instant::now())
    }));
    fixture.run_with(FetchRequest::default(), &mut worker);
    let views = fixture.host_data.lock().unwrap().views.clone();
    let sampled_at = views.lock().fold.as_ref().unwrap().sampled_at;
    assert!(
        sampled_at <= read_at.lock().unwrap().unwrap(),
        "a publication must include the time spent reading its inputs"
    );
}

#[test]
fn publication_and_completion_precede_the_narrowing_probe() {
    thread_local! {
        static UPDATES: std::cell::RefCell<Option<Replay>> =
            const { std::cell::RefCell::new(None) };
        static SENT_BEFORE_PROBE: std::cell::Cell<Option<bool>> =
            const { std::cell::Cell::new(None) };
    }
    let fixture = FetchFixture::new();
    let mut worker = fixture.worker();
    let lost = [(AgentKind::new_unchecked("claude"), "lost".into())].into();
    crate::store::live_roster::publish(&fixture.state.live_roster, lost).unwrap();
    let (mut sink, reader) = single_sink(fixture.host_data.clone(), wake_channel().0);
    UPDATES.set(Some(reader));
    worker.session_listed = |_, _| {
        let sent = UPDATES.with_borrow(|updates| {
            let reader = updates.as_ref().unwrap();
            let views = reader.views.lock();
            views.revision == 1
                && reader.completion.load(Ordering::Relaxed)
                && views
                    .latest
                    .since(0)
                    .first()
                    .is_some_and(|update| update.is_final() && update.is_success())
        });
        SENT_BEFORE_PROBE.set(Some(sent));
        false
    };
    worker.publish_fold(
        &fixture.state,
        frameless(SidebarSnapshot::build(
            fixture.workspace_id.clone(),
            Vec::new(),
            jiff::Timestamp::UNIX_EPOCH,
        )),
        FetchPhase::Final,
        SnapshotSource::Produced,
        &mut sink,
    );
    assert_eq!(SENT_BEFORE_PROBE.get(), Some(true));
}

#[test]
fn roster_narrowing_needs_a_listed_session() {
    let fixture = FetchFixture::new();
    let diag = crate::diag::DiagSink::under(
        fixture._dir.path().to_path_buf(),
        fixture.workspace_id.clone(),
        "rimz-test",
        None,
    );
    let mut worker = fixture.worker();
    worker.diag = diag.clone();
    let roster = |ids: &[&str]| -> std::collections::BTreeSet<(AgentKind, AgentSessionId)> {
        ids.iter()
            .map(|id| (AgentKind::new_unchecked("claude"), (*id).into()))
            .collect()
    };
    let produced = |ids: &[&str]| {
        let now = jiff::Timestamp::now();
        let panes: Vec<_> = ids
            .iter()
            .map(|id| crate::sidebar::produce::test_support::pane(id, Some("claude"), None))
            .collect();
        let agents = ids
            .iter()
            .zip(&panes)
            .map(|(id, pane)| crate::agents::AgentState {
                status: crate::agents::AgentStatus::Running,
                pane: Some(pane.clone()),
                ..crate::testkit::agent_state("claude", id, now)
            })
            .collect();
        let mut snapshot =
            SidebarSnapshot::build_with_agents(fixture.workspace_id.clone(), agents, now);
        snapshot.panes_produced_at_ms = Some(1);
        frameless(snapshot.with_live_panes(panes, None))
    };
    let on_disk = || {
        crate::store::live_roster::read(&fixture.state.live_roster)
            .unwrap()
            .agents
    };
    let (mut sink, _rx) = single_sink(fixture.host_data.clone(), wake_channel().0);
    crate::store::live_roster::publish(&fixture.state.live_roster, roster(&["a", "b"])).unwrap();
    let before = std::fs::read(&fixture.state.live_roster).unwrap();

    // A producer that outlived its session sees no agents, every cycle.
    worker.session_listed = |_, _| false;
    worker.publish_fold(
        &fixture.state,
        produced(&[]),
        FetchPhase::Final,
        SnapshotSource::Produced,
        &mut sink,
    );
    worker.publish_fold(
        &fixture.state,
        produced(&["a"]),
        FetchPhase::Final,
        SnapshotSource::Produced,
        &mut sink,
    );
    worker.publish_fold(
        &fixture.state,
        produced(&[]),
        FetchPhase::Final,
        SnapshotSource::Produced,
        &mut sink,
    );
    assert_eq!(std::fs::read(&fixture.state.live_roster).unwrap(), before);
    assert_eq!(on_disk(), roster(&["a", "b"]), "a birth still parks both");
    assert_eq!(
        diagnostic_events(&diag),
        [
            crate::diag::record::DiagEvent::LiveRosterHeld {
                dropped: roster(&["a", "b"]).into_iter().collect(),
            },
            crate::diag::record::DiagEvent::LiveRosterHeld {
                dropped: roster(&["b"]).into_iter().collect(),
            },
        ],
        "a repeat of one held set is rate-limited to one record",
    );

    // Nothing removed: written without asking the mux.
    worker.session_listed = |_, _| panic!("an additive publication must not probe");
    worker.publish_fold(
        &fixture.state,
        produced(&["a", "b", "c"]),
        FetchPhase::Final,
        SnapshotSource::Produced,
        &mut sink,
    );
    assert_eq!(on_disk(), roster(&["a", "b", "c"]));

    // An agent that exits in a living room leaves the roster.
    worker.session_listed = |_, _| true;
    worker.publish_fold(
        &fixture.state,
        produced(&["a"]),
        FetchPhase::Final,
        SnapshotSource::Produced,
        &mut sink,
    );
    assert_eq!(on_disk(), roster(&["a"]));
}

impl FetchFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let workspace_id = workspace();
        let mut state = StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap();
        let runtime =
            RuntimePaths::under(workspace_id.clone(), &dir.path().join("runtime")).unwrap();
        state.bind_runtime_checkpoint(&runtime);
        state.ensure_dirs().unwrap();
        runtime.ensure_dirs().unwrap();
        Self {
            _dir: dir,
            workspace_id,
            state,
            runtime,
            host_data: Arc::default(),
        }
    }

    fn worker(&self) -> FetchWorker {
        let config = test_config(self.workspace_id.clone());
        let producer = PaneProducer::seeded(&self.runtime, &config.session_name);
        let mut worker = FetchWorker::new(
            config,
            self.runtime.clone(),
            crate::diag::DiagSink::disabled(),
            producer,
            None,
        );
        worker.producer.seed_test_frame(
            self.host_data
                .lock()
                .unwrap()
                .inputs
                .as_ref()
                .map(|inputs| inputs.frame.clone()),
        );
        worker.producer.forbid_mux_commands();
        worker.producer_cadence.last_attempt = Some(Instant::now() + Duration::from_secs(3600));
        worker.session_listed = |_, _| panic!("a unit test must not ask a multiplexer");
        worker
    }

    fn run(&self, request: FetchRequest) -> Vec<FetchUpdate> {
        self.run_with(request, &mut self.worker())
    }

    fn run_with(&self, request: FetchRequest, worker: &mut FetchWorker) -> Vec<FetchUpdate> {
        run_cycle(worker, &self.state, request, self.host_data.clone())
    }

    fn write_pane_frame(&self) {
        let mut frame = crate::sidebar::frame::assemble_frame(
            vec![pane("terminal_7", "tab_1")],
            crate::utils::time::unix_now_ms(),
            "rimz-test",
        );
        frame.topology_stamp_ms = Some(11);
        self.host_data.lock().unwrap().inputs = Some(HostInputs::from_frame(frame));
    }
}

#[test]
fn host_start_fast_fold_uses_publications_before_the_first_produce() {
    let fixture = FetchFixture::new();
    let session = "rimz-test";
    let producer = PaneProducer::seeded(&fixture.runtime, session);
    assert!(HostInputs::seeded(&producer, session, None).is_none());

    let frame =
        crate::sidebar::frame::assemble_frame(vec![pane("terminal_7", "tab_1")], 1, session);
    let projection = serde_json::from_value(serde_json::json!({
        "session_name": session,
        "wiring": { "kinds": ["codex"], "default_models": {} },
        "inputs": { "by_kind": {} },
        "observations": []
    }))
    .unwrap();
    std::fs::write(
        fixture.runtime.pane_frame_path(),
        serde_json::to_vec(&frame).unwrap(),
    )
    .unwrap();
    std::fs::write(
        fixture.runtime.agent_projection_path(),
        serde_json::to_vec(&projection).unwrap(),
    )
    .unwrap();
    let producer = PaneProducer::seeded(&fixture.runtime, session);
    let last_projection =
        crate::sidebar::agent_projection::read_publication(&fixture.runtime, session);
    fixture.host_data.lock().unwrap().inputs =
        HostInputs::seeded(&producer, session, last_projection.clone());
    assert!(
        fixture.host_data.lock().unwrap().inputs.is_some(),
        "a previous publication seeds both host folds before the first produce"
    );
    let mut worker = FetchWorker::new(
        test_config(fixture.workspace_id.clone()),
        fixture.runtime.clone(),
        crate::diag::DiagSink::disabled(),
        producer,
        last_projection,
    );
    assert_eq!(
        worker.projection_state.last_published_for_test(),
        Some(&projection)
    );
    worker.producer_cadence.last_attempt = Some(Instant::now() + Duration::from_secs(3600));
    worker.session_listed = |_, _| panic!("the fast fold must not query a mux");
    std::fs::remove_file(fixture.runtime.pane_frame_path()).unwrap();
    std::fs::remove_file(fixture.runtime.agent_projection_path()).unwrap();

    let outcomes = fixture.run_with(FetchRequest::default(), &mut worker);
    assert_eq!(outcomes.len(), 1, "the first produce is deferred");
    let folded = snapshot(&outcomes[0]);
    assert_eq!(folded.panes_produced_at_ms, Some(1));
    assert!(
        folded.rows().next().is_some(),
        "the first fast fold has rows"
    );
    assert!(folded.wired_kinds.contains(&"codex".to_owned()));
    assert_eq!(
        fixture
            .host_data
            .lock()
            .unwrap()
            .views
            .lock()
            .fold
            .as_ref()
            .unwrap()
            .frame
            .as_deref(),
        Some(&frame)
    );
}

#[test]
fn a_delivered_fold_is_already_the_hosts_latest_fold() {
    let fixture = FetchFixture::new();
    let (wake, wakes) = wake_channel();
    let (mut sink, reader) = single_sink(fixture.host_data.clone(), wake);
    for (index, name) in ["first", "second"].into_iter().enumerate() {
        let mut snapshot = crate::sidebar_pane::app::fixtures::snapshot(&workspace());
        snapshot.display_name = name.into();
        sink.publish(Ok((
            Arc::new(frameless(snapshot)),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            wakes.recv_timeout(Duration::from_secs(1)).unwrap(),
            Wakeup::Snapshot
        );
        let views = reader.views.lock();
        assert_eq!(views.revision, index as u64 + 1);
        let latest = views
            .latest
            .since(index as u64)
            .pop()
            .unwrap()
            .into_parts()
            .0;
        let FetchUpdate::Fold { fold, .. } = latest else {
            panic!("room fold")
        };
        assert_eq!(fold.workspace.snapshot().display_name, name);
        assert!(
            Arc::ptr_eq(views.fold.as_ref().unwrap(), &fold),
            "a woken painter must read the fold that woke it, not its predecessor"
        );
    }
}

#[test]
fn fast_fold_replaces_the_retained_seed_and_failure_preserves_it() {
    let fixture = FetchFixture::new();
    fixture.write_pane_frame();
    let mut rollup = SidebarSnapshot::build(
        fixture.workspace_id.clone(),
        Vec::new(),
        jiff::Timestamp::now(),
    );
    rollup.display_name = "first".to_owned();
    rollup.reflects_log = Some(crate::store::event_log::LogExtent {
        generation: 0,
        offset: 0,
    });
    std::fs::write(
        fixture.state.latest_snapshot().unwrap(),
        serde_json::to_vec(&rollup).unwrap(),
    )
    .unwrap();
    let mut worker = fixture.worker();
    let (mut sink, rx) = single_sink(fixture.host_data.clone(), wake_channel().0);
    worker.run_cycle(
        &fixture.state,
        FetchRequest::default(),
        CycleTrigger::Request(FetchMode::Normal),
        true,
        &mut sink,
    );
    assert!(matches!(
        rx.wait_first_unseen().unwrap().into_parts().0,
        FetchUpdate::Snapshot { .. }
    ));
    assert_eq!(sink.cycle.len(), 1);
    assert_eq!(
        sink.host_data
            .lock()
            .unwrap()
            .views
            .lock()
            .fold
            .as_ref()
            .unwrap()
            .workspace
            .snapshot()
            .display_name,
        "first"
    );

    rollup.display_name = "second-and-longer".to_owned();
    std::fs::write(
        fixture.state.latest_snapshot().unwrap(),
        serde_json::to_vec(&rollup).unwrap(),
    )
    .unwrap();
    worker.run_cycle(
        &fixture.state,
        FetchRequest::default(),
        CycleTrigger::Request(FetchMode::Normal),
        true,
        &mut sink,
    );
    assert!(matches!(
        rx.wait_first_unseen().unwrap().into_parts().0,
        FetchUpdate::Snapshot { .. }
    ));
    assert_eq!(
        sink.host_data
            .lock()
            .unwrap()
            .views
            .lock()
            .fold
            .as_ref()
            .unwrap()
            .workspace
            .snapshot()
            .display_name,
        "second-and-longer",
    );
    sink.publish(Err("no fold".into()));
    assert_eq!(
        sink.host_data
            .lock()
            .unwrap()
            .views
            .lock()
            .fold
            .as_ref()
            .unwrap()
            .workspace
            .snapshot()
            .display_name,
        "second-and-longer",
        "a failure preserves the last successful seed"
    );
}

#[test]
fn fast_fold_posts_frameless_rollup_before_first_publish() {
    let fixture = FetchFixture::new();
    let mut rollup = SidebarSnapshot::build(
        fixture.workspace_id.clone(),
        Vec::new(),
        jiff::Timestamp::now(),
    );
    rollup.display_name = "cold-room".to_owned();
    rollup.reflects_log = Some(crate::store::event_log::LogExtent {
        generation: 0,
        offset: 0,
    });
    std::fs::write(
        fixture.state.latest_snapshot().unwrap(),
        serde_json::to_vec(&rollup).unwrap(),
    )
    .unwrap();

    let mut outcomes = fixture.run(FetchRequest::default());

    assert_eq!(outcomes.len(), 1);
    let outcome = outcomes.pop().unwrap();
    assert!(outcome.is_final());
    let folded = snapshot(&outcome);
    assert_eq!(folded.display_name, "cold-room");
    assert_eq!(folded.panes_produced_at_ms, None);
    assert!(
        folded.worktree_groups.is_empty(),
        "frameless folds carry rollup metadata but admit no pane cards"
    );
}

#[test]
fn fast_fold_miss_posts_the_rollup_error_as_the_final_outcome() {
    let fixture = FetchFixture::new();
    std::fs::create_dir_all(&fixture.state.events_log).unwrap();
    let mut outcomes = fixture.run(FetchRequest::default());

    assert_eq!(outcomes.len(), 1);
    let outcome = outcomes.pop().unwrap();
    assert!(outcome.is_final());
    let reason = match &outcome {
        FetchUpdate::Failed { error, .. } => error,
        _ => panic!("expected failed cache read"),
    };
    assert!(
        reason.contains(&fixture.state.events_log.display().to_string()),
        "the outcome names the unreadable path, got: {reason}"
    );
}

#[test]
fn fetch_handle_holds_due_deadlines_until_completion() {
    let (tx, rx) = std::sync::mpsc::channel();
    let completion: Arc<AtomicBool> = Arc::default();
    let mut handle = FetchHandle::new(tx, Arc::clone(&completion));
    handle.request_if_idle(FetchRequest::default());
    assert!(rx.try_recv().is_ok());
    assert!(!handle.completed());
    handle.request_if_idle(FetchRequest::fresh_panes());
    assert!(rx.try_recv().is_err());
    handle.request(FetchRequest::fresh_panes());
    assert!(rx.try_recv().unwrap().is_fresh_panes());

    completion.store(true, Ordering::Relaxed);
    assert!(handle.completed());
    assert!(!handle.completed());
    handle.request_if_idle(FetchRequest::fresh_panes());
    assert!(rx.try_recv().unwrap().is_fresh_panes());

    let (tx, rx) = std::sync::mpsc::channel();
    drop(rx);
    let mut closed = FetchHandle::new(tx, Arc::default());
    closed.request(FetchRequest::default());
    assert!(!closed.awaiting);
    closed.request_if_idle(FetchRequest::fresh_panes());
    assert!(!closed.awaiting);
}

#[test]
fn one_cycle_projects_each_pane_excluding_only_itself() {
    let fixture = FetchFixture::new();
    let panes = ["terminal_7", "terminal_8", "terminal_9"];
    let frame = crate::sidebar::frame::assemble_frame(
        panes.iter().map(|raw| pane(raw, "tab_1")).collect(),
        crate::utils::time::unix_now_ms(),
        "rimz-test",
    );
    fixture.host_data.lock().unwrap().inputs = Some(HostInputs::from_frame(frame));

    let subscribers = Subscribers::default();
    let mut updates = Vec::new();
    for (id, own) in [("01", "terminal_7"), ("02", "terminal_8")] {
        let (subscriber, rx) = subscriber(&fixture, id, own, 2, wake_channel().0);
        subscribe(&subscribers, subscriber);
        updates.push((own, rx));
    }
    let mut worker = fixture.worker();
    let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
    worker.run_cycle(
        &fixture.state,
        FetchRequest::default(),
        CycleTrigger::Request(FetchMode::Normal),
        true,
        &mut sink,
    );

    for (own, rx) in updates {
        let mut config = pane_config(worker.config.clone());
        config.own_pane = PaneId::from_parts(MuxName::Zellij, own);
        let mut renderer = consumer(config, fixture.runtime.clone(), rx);
        renderer.on_snapshot();
        assert_eq!(
            renderer
                .views
                .mirror()
                .own_view
                .as_ref()
                .unwrap()
                .sibling_count,
            2
        );
        let shown: Vec<String> = renderer
            .views
            .mirror()
            .rows()
            .filter_map(|row| row.pane.as_ref().map(|pane| pane.pane_id.raw().to_owned()))
            .collect();
        let expected: Vec<&str> = panes.iter().copied().filter(|raw| *raw != own).collect();
        assert_eq!(
            shown, expected,
            "the renderer of {own} excludes only itself"
        );
    }
}

#[test]
fn a_failed_final_is_not_replaced_by_its_projected_interim() {
    let fixture = FetchFixture::new();
    let frame = crate::sidebar::frame::assemble_frame(Vec::new(), 0, "rimz-test");
    let mut cycles =
        IdleCycleFixture::new(fixture.state.clone(), fixture.runtime.clone(), frame, 1);
    cycles.enable_renderer_apply();
    let snapshot = crate::sidebar_pane::app::fixtures::snapshot(&fixture.workspace_id);
    cycles.sink.context = Some(Arc::new(FoldShared::default()));
    cycles.sink.publish(Ok((
        Arc::new(frameless(snapshot)),
        FetchPhase::Interim,
        SnapshotSource::Cached,
    )));
    cycles
        .sink
        .publish(Err("producer failed after the interim fold".into()));
    let views = cycles.sink.host_data.lock().unwrap().views.clone();
    let renderer = &mut cycles.renderers[0];
    renderer.on_snapshot();
    assert_eq!(
        views
            .lock()
            .peek(&PaneId::from_parts(MuxName::Zellij, "sidebar_0"))
            .unwrap()
            .1
            .health
            .failure_streak,
        1,
        "the latest final failure must reach the view despite the shared fold context"
    );
}

#[test]
fn hidden_lazy_folds_project_only_on_reveal_and_count_only_takes() {
    let fixture = FetchFixture::new();
    let frame = crate::testkit::fleet::seed_scale_room(
        &fixture.state,
        &fixture.runtime,
        crate::testkit::fleet::ScaleRoom {
            agents: 2,
            panes: 3,
            ended_sessions: 0,
            orphan_contexts: 0,
        },
    )
    .unwrap();
    let mut panes = frame.to_pane_refs();
    let mut sidebars = Vec::new();
    for (index, pane) in panes.iter_mut().enumerate() {
        pane.view_id = Some(format!("tab_{index}"));
        let mut sidebar = pane.clone();
        sidebar.pane_id = PaneId::from_parts(MuxName::Zellij, format!("sidebar_{index}"));
        sidebar.command = Some("rimz-sidebar".into());
        sidebars.push(sidebar);
    }
    panes.extend(sidebars);
    let mut frame = crate::sidebar::frame::assemble_frame(panes, frame.produced_at_ms, "rimz-test");
    frame.viewed_panes = vec![PaneId::from_parts(MuxName::Zellij, "terminal_1")];
    let mut cycles =
        IdleCycleFixture::new(fixture.state.clone(), fixture.runtime.clone(), frame, 3);
    cycles.enable_renderer_apply();
    cycles.run_cycle();
    let hidden = cycles
        .renderers
        .iter()
        .enumerate()
        .find_map(|(index, r)| {
            r.views
                .mirror()
                .own_view
                .as_ref()
                .is_some_and(|view| {
                    !view
                        .working_pane_ids
                        .iter()
                        .any(|pane| r.views.mirror().viewed_panes.contains(pane))
                })
                .then_some(index)
        })
        .expect("a hidden pane");
    assert_eq!(hidden, 0, "the eldest pane is hidden too");
    assert_eq!(
        cycles.renderers[hidden].pane.projections, 1,
        "a hidden pane projects on its first reduction"
    );
    let views = cycles.sink.host_data.lock().unwrap().views.clone();
    let before = {
        let guard = views.lock();
        let counts = &guard.reductions;
        (counts.content, counts.unchanged)
    };
    for _ in 0..3 {
        cycles.run_cycle();
    }
    assert_eq!(
        cycles.renderers[hidden].pane.projections, 1,
        "hidden equal folds never project"
    );
    let guard = views.lock();
    let counts = &guard.reductions;
    assert_eq!(
        (counts.content - before.0) + (counts.unchanged - before.1),
        3,
        "only the watched renderer consumes each cycle"
    );
    drop(guard);
    let own = cycles.renderers[hidden]
        .views
        .mirror()
        .own_view
        .as_ref()
        .unwrap()
        .working_pane_ids[0]
        .clone();
    {
        let mut data = cycles.sink.host_data.lock().unwrap();
        Arc::make_mut(&mut data.inputs.as_mut().unwrap().frame).viewed_panes = vec![own.clone()];
    }
    cycles.run_cycle();
    assert_eq!(
        cycles.renderers[hidden].pane.projections, 2,
        "reveal projects the unread fold once"
    );
    assert!(
        cycles.renderers[hidden]
            .views
            .mirror()
            .viewed_panes
            .contains(&own)
    );
}

#[test]
fn one_cycle_shares_rosters_and_cards_across_renderers() {
    let fixture = FetchFixture::new();
    let mut agent_pane = pane("terminal_9", "tab_1");
    agent_pane.command = Some("codex".into());
    let frame = crate::sidebar::frame::assemble_frame(
        vec![
            pane("terminal_7", "tab_1"),
            pane("terminal_8", "tab_1"),
            agent_pane,
        ],
        crate::utils::time::unix_now_ms(),
        "rimz-test",
    );
    let projection = serde_json::from_value(serde_json::json!({
        "session_name": "rimz-test",
        "wiring": { "kinds": ["codex"], "default_models": {} },
        "inputs": { "by_kind": {} },
        "observations": []
    }))
    .unwrap();
    let mut producer = PaneProducer::seeded(&fixture.runtime, "rimz-test");
    producer.seed_test_frame(Some(Arc::new(frame)));
    fixture.host_data.lock().unwrap().inputs =
        HostInputs::seeded(&producer, "rimz-test", Some(projection));
    let subscribers = Subscribers::default();
    let (first, first_rx) = subscriber(&fixture, "01", "terminal_7", 60, wake_channel().0);
    let (second, second_rx) = subscriber(&fixture, "02", "terminal_8", 60, wake_channel().0);
    subscribe(&subscribers, first);
    subscribe(&subscribers, second);
    let mut worker = fixture.worker();
    let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
    worker.run_cycle(
        &fixture.state,
        FetchRequest::default(),
        CycleTrigger::Request(FetchMode::Normal),
        true,
        &mut sink,
    );
    let first = first_rx.first_unseen().unwrap();
    let second = second_rx.first_unseen().unwrap();
    let host = fixture.host_data.lock().unwrap();
    let views = host.views.lock();
    let remembered = views.fold.as_ref().unwrap().workspace.snapshot();
    assert!(remembered.rows().any(|row| row.is_agent()));
    for projected in [snapshot(&first), snapshot(&second)] {
        assert!(Arc::ptr_eq(&projected.agents, &remembered.agents));
        assert!(Arc::ptr_eq(
            &projected.fenced_sessions,
            &remembered.fenced_sessions
        ));
        for row in projected.rows().filter(|row| row.is_agent()) {
            let prior = remembered.rows().find(|prior| prior.id == row.id).unwrap();
            let (
                crate::store::snapshot::RowCard::Agent(card),
                crate::store::snapshot::RowCard::Agent(prior),
            ) = (&row.card, &prior.card)
            else {
                panic!("agent cards")
            };
            assert!(Arc::ptr_eq(card, prior));
        }
    }
}

#[test]
fn a_lagging_cursor_replays_only_the_latest_room_fold() {
    let fixture = FetchFixture::new();
    let subscribers = Subscribers::default();
    let (stalled, stalled_rx) = subscriber(&fixture, "01", "terminal_7", 60, wake_channel().0);
    let (advancing, advancing_rx) = subscriber(&fixture, "02", "terminal_8", 60, wake_channel().0);
    subscribe(&subscribers, stalled);
    subscribe(&subscribers, advancing);
    let mut worker = fixture.worker();
    let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
    let now = crate::utils::time::unix_now_ms();
    for fold in 0..64 {
        tick_clock();
        let newest = format!("terminal_{}", 100 + fold);
        let frame = crate::sidebar::frame::assemble_frame(
            ["terminal_7", "terminal_8", &newest]
                .into_iter()
                .map(|id| pane(id, "tab_1"))
                .collect(),
            now + fold,
            "rimz-test",
        );
        fixture.host_data.lock().unwrap().inputs = Some(HostInputs::from_frame(frame));
        worker.run_cycle(
            &fixture.state,
            FetchRequest::default(),
            CycleTrigger::Request(FetchMode::Normal),
            true,
            &mut sink,
        );
        let updates = advancing_rx.take_unseen();
        assert_eq!(updates.len(), 1, "unrelated subscriber keeps advancing");
        let mut shown = shown_panes(&updates[0]);
        shown.sort();
        assert_eq!(shown, [newest.as_str(), "terminal_7"]);
    }
    assert_eq!(
        stalled_rx
            .views
            .lock()
            .latest
            .since(stalled_rx.cursor.lock().unwrap().revision)
            .len(),
        1
    );
    let updates = stalled_rx.take_unseen();
    assert_eq!(
        updates.len(),
        1,
        "a stalled consumer retains one snapshot, not one per fold"
    );
    let mut shown = shown_panes(&updates[0]);
    shown.sort();
    assert_eq!(shown, ["terminal_163", "terminal_8"]);
    let (_, context) = updates.into_iter().next().unwrap().into_parts();
    assert!(
        Arc::ptr_eq(&context.unwrap(), sink.context.as_ref().unwrap()),
        "the newest snapshot keeps its own shared context"
    );
}

#[test]
fn shared_observation_extracts_common_once_and_keeps_each_own_view() {
    use crate::sidebar::observe;
    let fixture = FetchFixture::new();
    let frame = crate::sidebar::frame::assemble_frame(
        (0..40)
            .flat_map(|n| {
                [
                    pane(&format!("terminal_{n}"), &format!("tab_{n}")),
                    pane(&format!("terminal_{}", n + 100), &format!("tab_{n}")),
                ]
            })
            .collect(),
        crate::utils::time::unix_now_ms(),
        "rimz-test",
    );
    fixture.host_data.lock().unwrap().inputs = Some(HostInputs::from_frame(frame));
    let subscribers = Subscribers::default();
    let mut receivers = Vec::new();
    for n in 0..40 {
        let (sub, rx) = subscriber(
            &fixture,
            &format!("{n:02}"),
            &format!("terminal_{n}"),
            2,
            wake_channel().0,
        );
        receivers.push((sub.clone(), rx));
        subscribe(&subscribers, sub);
    }
    let (tx, _rx) = std::sync::mpsc::sync_channel(64);
    let mut worker = fixture.worker();
    worker.observer = Some(observe::RoomObserver::new(tx.clone(), Arc::default()));
    let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
    observe::take_extractions();
    worker.run_cycle(
        &fixture.state,
        FetchRequest::default(),
        CycleTrigger::Request(FetchMode::Normal),
        true,
        &mut sink,
    );
    assert_eq!(
        observe::take_extractions(),
        (1, 0),
        "one common extraction for forty projections"
    );
    let mut common = None;
    for (n, (sub, rx)) in receivers.into_iter().enumerate() {
        let update = rx.first_unseen().unwrap();
        let FetchUpdate::Shared { context, .. } = &update else {
            panic!("shared context missing")
        };
        let sig = context.observation.as_ref().unwrap();
        if let Some(first) = &common {
            assert!(Arc::ptr_eq(first, sig));
        } else {
            common = Some(sig.clone());
        }
        let mut config = pane_config(worker.config.clone());
        config.instance_id = sub.instance_id;
        config.own_pane = sub.own_pane;
        let own = config.own_pane.clone();
        let mut state = super::super::loop_state::LoopState::new(
            crate::sidebar_pane::app::clock::LoopClock::wall(),
            config,
            None,
            fixture.runtime.clone(),
            PathBuf::from("missing.sock"),
            crate::diag::DiagSink::disabled(),
            FetchHandle::new(std::sync::mpsc::channel().0, Arc::default()),
            None,
            tx.clone(),
            crate::sidebar_pane::pixel::PixelRenderCaps::default(),
            fixture.runtime.clone(),
        );
        state.apply_latest_snapshot(update);
        assert!(
            !state
                .views
                .mirror()
                .rows()
                .any(|row| row.pane.as_ref().is_some_and(|pane| pane.pane_id == own))
        );
        assert_eq!(
            state
                .views
                .mirror()
                .own_view
                .as_ref()
                .unwrap()
                .working_pane_ids,
            vec![PaneId::from_parts(
                MuxName::Zellij,
                format!("terminal_{}", n + 100)
            )]
        );
    }
    assert_eq!(
        observe::take_extractions(),
        (0, 40),
        "only own parts are extracted per pane"
    );
}

#[test]
fn fold_file_reads_are_shared_across_forty_attachment_threads() {
    use crate::mux::focus_anchor;
    use crate::sidebar::body_filter;
    let fixture = FetchFixture::new();
    let frame = crate::sidebar::frame::assemble_frame(
        (0..40)
            .flat_map(|n| {
                [
                    pane(&format!("terminal_{n}"), &format!("tab_{n}")),
                    pane(&format!("terminal_{}", n + 100), &format!("tab_{n}")),
                ]
            })
            .collect(),
        crate::utils::time::unix_now_ms(),
        "rimz-test",
    );
    fixture.host_data.lock().unwrap().inputs = Some(HostInputs::from_frame(frame));
    let subscribers = Subscribers::default();
    let mut worker = fixture.worker();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let mut panes = Vec::new();
    for n in 0..40 {
        let (sub, rx) = subscriber(
            &fixture,
            &format!("{n:02}"),
            &format!("terminal_{n}"),
            2,
            wake_channel().0,
        );
        let mut config = pane_config(worker.config.clone());
        config.instance_id = sub.instance_id.clone();
        config.own_pane = sub.own_pane.clone();
        subscribe(&subscribers, sub);
        let runtime = fixture.runtime.clone();
        let ready = ready_tx.clone();
        panes.push(std::thread::spawn(move || {
            let mut state = super::super::loop_state::LoopState::new(
                crate::sidebar_pane::app::clock::LoopClock::wall(),
                config,
                None,
                runtime.clone(),
                PathBuf::from("missing.sock"),
                crate::diag::DiagSink::disabled(),
                FetchHandle::new(std::sync::mpsc::channel().0, Arc::default()),
                None,
                std::sync::mpsc::sync_channel(64).0,
                crate::sidebar_pane::pixel::PixelRenderCaps::default(),
                runtime,
            );
            focus_anchor::take_reads();
            body_filter::take_reads();
            ready.send(()).unwrap();
            drop(ready);
            state.apply_latest_snapshot(rx.wait_first_unseen().unwrap());
            (focus_anchor::take_reads(), body_filter::take_reads())
        }));
    }
    drop(ready_tx);
    for _ in 0..40 {
        ready_rx.recv().unwrap();
    }
    focus_anchor::take_reads();
    body_filter::take_reads();
    let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
    worker.run_cycle(
        &fixture.state,
        FetchRequest::default(),
        CycleTrigger::Request(FetchMode::Normal),
        true,
        &mut sink,
    );
    let mut reads = (focus_anchor::take_reads(), body_filter::take_reads());
    for pane in panes {
        let own = pane.join().unwrap();
        reads.0 += own.0;
        reads.1 += own.1;
    }
    assert_eq!(
        reads.0, 1,
        "focus-anchor observation is one room file read per fold"
    );
    assert_eq!(
        reads.1, 1,
        "body-filter observation is one room file read per fold"
    );
}

fn subscriber(
    fixture: &FetchFixture,
    id: &str,
    own: &str,
    tick_seconds: u64,
    wake: SyncSender<Wakeup>,
) -> (Subscriber, Replay) {
    subscriber_for_mux(fixture, MuxName::Zellij, id, own, tick_seconds, wake)
}

fn subscriber_for_mux(
    fixture: &FetchFixture,
    mux: MuxName,
    id: &str,
    own: &str,
    tick_seconds: u64,
    wake: SyncSender<Wakeup>,
) -> (Subscriber, Replay) {
    let subscriber = Subscriber {
        mirror_offer: Arc::default(),
        deferred_revision: Arc::default(),
        instance_id: SidebarInstanceId::parse(&format!("sb_{id:0>32}")).unwrap(),
        own_pane: PaneId::from_parts(mux, own),
        tick_seconds,
        completion: Arc::default(),
        wake,
    };
    let reader = Replay::new(&fixture.host_data, &subscriber);
    (subscriber, reader)
}

fn subscribe(subscribers: &Subscribers, subscriber: Subscriber) {
    subscribers
        .lock()
        .unwrap()
        .insert(subscriber.instance_id.as_str().to_owned(), subscriber);
}

fn unsubscribe(subscribers: &Subscribers, id: &str) {
    subscribers.lock().unwrap().remove(&format!("sb_{id:0>32}"));
}

fn shown_panes(update: &FetchUpdate) -> Vec<String> {
    snapshot(update)
        .rows()
        .filter_map(|row| row.pane.as_ref().map(|pane| pane.pane_id.raw().to_owned()))
        .collect()
}

/// Let successive fixture publications observe distinct clock ticks.
fn tick_clock() {
    std::thread::sleep(Duration::from_millis(2));
}

#[test]
fn fetch_floor_merges_requests_after_the_previous_cycle_returns() {
    let floor = Duration::from_millis(150);
    let (tx, rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    tx.send(FetchRequest::default()).unwrap();
    let queued = FetchRequest {
        min_pane_cache_ms: Some(20),
        ..FetchRequest::fresh_panes()
    };
    std::thread::scope(|scope| {
        let mut gap_tx = Some(tx.clone());
        let worker = scope.spawn(move || {
            let mut cycles = Vec::new();
            drive(
                &rx,
                floor,
                || None,
                || true,
                || None,
                |request, _, _| {
                    cycles.push((Instant::now(), request));
                    if let Some(gap_tx) = gap_tx.take() {
                        // A start-to-start floor would already have expired.
                        std::thread::sleep(floor + Duration::from_millis(10));
                        // Queued before the return, so they merge however late
                        // either thread is scheduled.
                        gap_tx.send(FetchRequest::default()).unwrap();
                        gap_tx.send(queued).unwrap();
                        finished_tx.send(Instant::now()).unwrap();
                    }
                },
            );
            cycles
        });
        let returned_at = finished_rx.recv().unwrap();
        tx.send(FetchRequest::default()).unwrap();
        drop(tx);

        let cycles = worker.join().unwrap();
        assert!(cycles[1].0.duration_since(returned_at) >= floor);
        assert!(
            (2..=3).contains(&cycles.len()),
            "queued gap requests merge into one fold"
        );
        assert_eq!(cycles[1].1.mode, FetchMode::FreshPanes);
        assert_eq!(cycles[1].1.min_pane_cache_ms, Some(20));
    });
}

#[test]
fn fetch_floor_does_not_delay_a_request_after_a_long_idle() {
    let floor = Duration::from_millis(600);
    let (tx, rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    tx.send(FetchRequest::default()).unwrap();
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let mut cycles = Vec::new();
            drive(
                &rx,
                floor,
                || None,
                || true,
                || None,
                |request, _, _| {
                    cycles.push((Instant::now(), request));
                    if cycles.len() == 1 {
                        finished_tx.send(()).unwrap();
                    }
                },
            );
            cycles
        });
        finished_rx.recv().unwrap();
        // Past the rest; a wait counted from receipt would still cost a whole
        // floor, far more than scheduling jitter.
        std::thread::sleep(floor + Duration::from_millis(50));
        let sent_at = Instant::now();
        tx.send(FetchRequest::default()).unwrap();
        drop(tx);
        let cycles = worker.join().unwrap();
        assert_eq!(cycles.len(), 2);
        assert!(cycles[1].0.duration_since(sent_at) < floor);
    });
}

#[test]
fn fetch_floor_has_no_mode_bypass() {
    let floor = Duration::from_millis(40);
    for request in [
        FetchRequest::default(),
        FetchRequest::fresh_panes(),
        FetchRequest::hard_refresh(),
    ] {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(FetchRequest::default()).unwrap();
        let mut sender = Some(tx);
        let mut returned_at = None;
        let mut cycles = Vec::new();
        drive(
            &rx,
            floor,
            || None,
            || true,
            || None,
            |cycle, _, _| {
                cycles.push((Instant::now(), cycle));
                if let Some(tx) = sender.take() {
                    tx.send(request).unwrap();
                    returned_at = Some(Instant::now());
                }
            },
        );
        assert_eq!(cycles.len(), 2);
        assert!(
            cycles[1].0.duration_since(returned_at.unwrap()) >= floor,
            "no bypass for {request:?}"
        );
        assert_eq!(cycles[1].1.mode, request.mode);
    }
}

#[test]
fn fetch_floor_finishes_the_batch_when_senders_disconnect_during_the_gap() {
    let floor = Duration::from_millis(150);
    let (tx, rx) = std::sync::mpsc::sync_channel(0);
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let mut cycles = Vec::new();
            drive(
                &rx,
                floor,
                || None,
                || true,
                || None,
                |request, _, _| {
                    cycles.push((Instant::now(), request));
                    if cycles.len() == 1 {
                        finished_tx.send(Instant::now()).unwrap();
                    }
                },
            );
            cycles
        });
        tx.send(FetchRequest::default()).unwrap();
        let returned_at = finished_rx.recv().unwrap();
        // The rendezvous proves the worker holds this batch before disconnect.
        tx.send(FetchRequest::hard_refresh()).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        drop(tx);
        let cycles = worker.join().unwrap();
        assert_eq!(
            cycles.len(),
            2,
            "disconnect must not discard the held batch"
        );
        assert!(cycles[1].0.duration_since(returned_at) >= floor);
        assert_eq!(cycles[1].1.mode, FetchMode::HardRefresh);
    });
}

#[test]
fn drive_backstop_runs_an_ordinary_cycle_after_an_idle_tick() {
    let tick = Duration::from_millis(30);
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(FetchRequest::default()).unwrap();
    let mut sender = Some(tx);
    let mut returned_at = None;
    let mut cycles = Vec::new();
    drive(
        &rx,
        Duration::ZERO,
        || Some(tick),
        || true,
        || None,
        |request, _, _| {
            cycles.push((Instant::now(), request));
            if cycles.len() == 1 {
                returned_at = Some(Instant::now());
            } else {
                drop(sender.take());
            }
        },
    );
    assert_eq!(cycles.len(), 2);
    assert_eq!(cycles[1].1.mode, FetchMode::Normal);
    assert!(cycles[1].0.duration_since(returned_at.unwrap()) >= tick);
}

#[test]
fn drive_backstop_waits_without_subscribers() {
    let tick = Duration::from_millis(30);
    let (tx, rx) = std::sync::mpsc::channel();
    let (started, first) = std::sync::mpsc::channel();
    tx.send(FetchRequest::default()).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            first.recv().unwrap();
            std::thread::sleep(tick * 3);
            drop(tx);
        });
        let mut cycles = 0;
        drive(
            &rx,
            Duration::ZERO,
            || None,
            || true,
            || None,
            |_, _, _| {
                cycles += 1;
                if cycles == 1 {
                    started.send(()).unwrap();
                }
            },
        );
        assert_eq!(cycles, 1);
    });
}

#[test]
fn drive_backstop_waits_on_an_unrepresentable_tick() {
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(FetchRequest::default()).unwrap();
    let mut sender = Some(tx);
    let mut cycles = 0;
    drive(
        &rx,
        Duration::ZERO,
        || Some(Duration::MAX),
        || true,
        || None,
        |_, _, _| {
            cycles += 1;
            drop(sender.take());
        },
    );
    assert_eq!(cycles, 1);
}

#[test]
fn drive_backstop_restarts_after_each_cycle() {
    let tick = Duration::from_millis(30);
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(FetchRequest::default()).unwrap();
    let sender = std::cell::RefCell::new(Some(tx));
    let completed = std::cell::Cell::new(0);
    let mut sent_during_idle = false;
    let mut returned_at = None;
    let mut cycles = Vec::new();
    drive(
        &rx,
        Duration::ZERO,
        || {
            if completed.get() == 1 && !sent_during_idle {
                // Queue inside the injected wait, avoiding a race with a sender thread's scheduler.
                std::thread::sleep(tick / 2);
                sender
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .send(FetchRequest::fresh_panes())
                    .unwrap();
                sent_during_idle = true;
            }
            Some(tick)
        },
        || true,
        || None,
        |request, _, _| {
            cycles.push((Instant::now(), request));
            completed.set(cycles.len());
            if cycles.len() == 2 {
                returned_at = Some(Instant::now());
            }
            if cycles.len() == 3 {
                drop(sender.borrow_mut().take());
            }
        },
    );
    assert_eq!(cycles.len(), 3);
    assert_eq!(cycles[1].1.mode, FetchMode::FreshPanes);
    assert_eq!(cycles[2].1.mode, FetchMode::Normal);
    assert!(cycles[2].0.duration_since(returned_at.unwrap()) >= tick);
}

#[test]
fn drive_backstop_rereads_membership_after_a_timeout() {
    let tick = Duration::from_millis(30);
    let (tx, rx) = std::sync::mpsc::channel();
    let (started, first) = std::sync::mpsc::channel();
    tx.send(FetchRequest::default()).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            first.recv().unwrap();
            std::thread::sleep(tick * 3);
            drop(tx);
        });
        let mut waits = 0;
        let mut cycles = 0;
        drive(
            &rx,
            Duration::ZERO,
            || {
                waits += 1;
                (waits == 1).then_some(tick)
            },
            || true,
            || None,
            |_, _, _| {
                cycles += 1;
                if cycles == 1 {
                    started.send(()).unwrap();
                }
            },
        );
        assert_eq!(cycles, 1, "a stale deadline must not fold an empty room");
        assert!(waits >= 2, "membership is read again at the timeout");
    });
}

#[test]
fn drive_rechecks_the_watched_verdict_at_the_old_timeout() {
    let tick = Duration::from_millis(30);
    let (tx, rx) = std::sync::mpsc::channel();
    let (timeout, reached) = std::sync::mpsc::channel();
    tx.send(FetchRequest::default()).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            reached.recv().unwrap();
            drop(tx);
        });
        let reads = std::cell::Cell::new(0);
        let mut cycles = 0;
        drive(
            &rx,
            Duration::ZERO,
            || {
                reads.set(reads.get() + 1);
                if reads.get() == 2 {
                    timeout.send(()).unwrap();
                }
                Some(tick)
            },
            || reads.get() < 2,
            || None,
            |_, _, _| cycles += 1,
        );
        assert!(reads.get() >= 2, "the wait reached its old deadline");
        assert_eq!(
            cycles, 1,
            "an unwatched room must wait again, not fold at the old tick"
        );
    });
}

#[test]
fn drive_runs_a_due_that_lands_mid_cycle_at_the_floor() {
    let tick = Duration::from_secs(5);
    let floor = Duration::from_millis(30);
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(FetchRequest::default()).unwrap();
    let mut sender = Some(tx);
    let due = std::cell::Cell::new(None);
    let mut returned_at = None;
    let mut cycles = Vec::new();
    drive(
        &rx,
        floor,
        || Some(tick),
        || true,
        || due.get(),
        |_, trigger, _| {
            cycles.push((Instant::now(), trigger));
            if cycles.len() == 1 {
                // The cycle has decided; its due lands before it returns.
                due.set(Some(Instant::now() + floor / 3));
                std::thread::sleep(floor);
                returned_at = Some(Instant::now());
            } else {
                due.set(None);
                drop(sender.take());
            }
        },
    );
    assert_eq!(cycles.len(), 2);
    assert_eq!(cycles[1].1, CycleTrigger::Deadline);
    let gap = cycles[1].0.duration_since(returned_at.unwrap());
    assert!(
        gap >= floor && gap < tick,
        "next cycle {gap:?} after return"
    );
}

#[test]
fn staggered_requests_behind_one_fold_cost_at_most_two_folds() {
    staggered_requests(false);
}

#[test]
fn staggered_idle_requests_behind_one_fold_cost_at_most_two_folds() {
    staggered_requests(true);
}

fn staggered_requests(idle: bool) {
    const PANES: usize = 8;
    let fixture = FetchFixture::new();
    let panes: Vec<String> = (1..=PANES).map(|id| format!("terminal_{id}")).collect();
    let frame = if idle {
        crate::testkit::fleet::seed_scale_room(
            &fixture.state,
            &fixture.runtime,
            crate::testkit::fleet::ScaleRoom {
                agents: PANES,
                panes: PANES,
                ended_sessions: 0,
                orphan_contexts: 0,
            },
        )
        .unwrap()
    } else {
        crate::sidebar::frame::assemble_frame(
            panes.iter().map(|id| pane(id, "tab_1")).collect(),
            crate::utils::time::unix_now_ms(),
            "rimz-test",
        )
    };
    let panes: Vec<_> = frame
        .to_pane_refs()
        .iter()
        .map(|pane| pane.pane_id.raw().to_owned())
        .collect();
    fixture.host_data.lock().unwrap().inputs = Some(HostInputs::from_frame(frame));
    let subscribers = Subscribers::default();
    let mut receivers = Vec::new();
    for (index, own) in panes.iter().enumerate() {
        let (subscriber, rx) = subscriber(
            &fixture,
            &(index + 1).to_string(),
            own,
            60,
            wake_channel().0,
        );
        subscribe(&subscribers, subscriber);
        receivers.push(rx);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(FetchRequest::default()).unwrap();
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = reads.clone();
    let receivers = Arc::new(receivers);
    let draining = receivers.clone();
    let first_publications = Arc::new(Mutex::new(Vec::new()));
    let captured = first_publications.clone();
    let sink = ResultSink::shared(subscribers, fixture.host_data.clone());
    let mut worker = fixture.worker();
    let mut sender = Some(tx);
    worker.on_read = Some(Box::new(move || {
        let read = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        match read {
            1 => {
                for _ in 0..PANES {
                    sender
                        .as_ref()
                        .unwrap()
                        .send(FetchRequest::default())
                        .unwrap();
                }
            }
            2 => {
                *captured.lock().unwrap() = draining
                    .iter()
                    .map(|rx| rx.first_unseen().unwrap())
                    .collect();
                sender = None;
            }
            _ => panic!("the staggered burst cost more than two folds"),
        }
    }));
    worker.run_resolving(rx, sink, |_| Ok(fixture.state.clone()));

    assert_eq!(
        reads.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "count only cycles crossing the store-reader boundary"
    );
    let first_publications = std::mem::take(&mut *first_publications.lock().unwrap());
    for ((own, rx), first) in panes.iter().zip(receivers.iter()).zip(first_publications) {
        let updates: Vec<_> = std::iter::once(first).chain(rx.take_unseen()).collect();
        assert_eq!(
            updates.len(),
            2,
            "every subscriber receives both real publications"
        );
        for (index, update) in updates.into_iter().enumerate() {
            if idle && index == 1 {
                assert!(
                    update.is_unchanged(),
                    "an unchanged idle fold delivers only clocks"
                );
                assert!(update.is_final());
                continue;
            }
            let mut expected = panes
                .iter()
                .filter(|pane| *pane != own)
                .cloned()
                .collect::<Vec<_>>();
            if idle {
                expected.reverse();
            }
            assert_eq!(shown_panes(&update), expected);
        }
    }
}

#[test]
fn completion_and_wakes_use_frozen_membership_but_content_is_room_shared() {
    let fixture = FetchFixture::new();
    let frame = crate::sidebar::frame::assemble_frame(
        ["terminal_7", "terminal_8", "terminal_9"]
            .iter()
            .map(|raw| pane(raw, "tab_1"))
            .collect(),
        crate::utils::time::unix_now_ms(),
        "rimz-test",
    );
    fixture.host_data.lock().unwrap().inputs = Some(HostInputs::from_frame(frame));
    let subscribers = Subscribers::default();
    let (elder_wake, elder_wakes) = wake_channel();
    let (eldest, eldest_rx) = subscriber(&fixture, "01", "terminal_7", 2, elder_wake);
    let (younger_wake, younger_wakes) = wake_channel();
    let (younger, younger_rx) = subscriber(&fixture, "02", "terminal_8", 2, younger_wake);
    subscribe(&subscribers, eldest);
    subscribe(&subscribers, younger);
    let mut worker = fixture.worker();
    let mut sink = ResultSink::shared(subscribers.clone(), fixture.host_data.clone());
    sink.begin_cycle();
    let inputs = fixture.host_data.lock().unwrap().inputs.clone().unwrap();
    let workspace = HostInputs::fold(
        Some(&inputs),
        &mut worker.cursor,
        &fixture.state,
        &fixture.runtime,
    )
    .unwrap();
    let frame = Some(inputs.frame);
    let folded = WorkspaceFold {
        sampled_at: Instant::now(),
        workspace,
        frame,
    };

    // The eldest leaves and a new pane arrives between fold and publication.
    unsubscribe(&subscribers, "01");
    let (new_wake, new_wakes) = wake_channel();
    let (newcomer, newcomer_rx) = subscriber(&fixture, "03", "terminal_9", 2, new_wake);
    subscribe(&subscribers, newcomer);
    sink.publish(Ok((
        Arc::new(folded),
        FetchPhase::Final,
        SnapshotSource::Cached,
    )));

    let younger: Vec<_> = younger_rx.take_unseen().into_iter().collect();
    assert_eq!(younger.len(), 1);
    assert_eq!(
        shown_panes(&younger[0]),
        ["terminal_7", "terminal_9"],
        "the younger pane gets its own view, not the departed eldest's"
    );
    let eldest: Vec<_> = eldest_rx.take_unseen().into_iter().collect();
    assert_eq!(shown_panes(&eldest[0]), ["terminal_8", "terminal_9"]);
    assert!(eldest_rx.completion.load(Ordering::Relaxed));
    assert!(younger_rx.completion.load(Ordering::Relaxed));
    assert!(!newcomer_rx.completion.load(Ordering::Relaxed));
    assert_eq!(elder_wakes.try_recv().unwrap(), Wakeup::Snapshot);
    assert_eq!(younger_wakes.try_recv().unwrap(), Wakeup::Snapshot);
    assert!(new_wakes.try_recv().is_err());
    assert_eq!(
        shown_panes(&newcomer_rx.wait_first_unseen().unwrap()),
        ["terminal_7", "terminal_8"]
    );
}

#[test]
fn the_room_tick_is_the_shortest_subscribed_tick() {
    let fixture = FetchFixture::new();
    let tick = |subscribers: &Subscribers| room_tick(subscribers.lock().unwrap().values());
    for (ticks, shortest) in [([60, 1], "02"), ([1, 60], "01")] {
        let subscribers = Subscribers::default();
        assert_eq!(tick(&subscribers), None, "no subscriber, no tick");
        let (eldest, _eldest_rx) =
            subscriber(&fixture, "01", "terminal_7", ticks[0], wake_channel().0);
        let (younger, _younger_rx) =
            subscriber(&fixture, "02", "terminal_8", ticks[1], wake_channel().0);
        subscribe(&subscribers, eldest);
        subscribe(&subscribers, younger);
        assert_eq!(
            tick(&subscribers),
            Some(Duration::from_secs(1)),
            "{ticks:?}"
        );
        unsubscribe(&subscribers, shortest);
        assert_eq!(
            tick(&subscribers),
            Some(Duration::from_secs(60)),
            "the remaining pane's tick takes over ({ticks:?})"
        );
    }
}

#[test]
fn production_starts_at_the_shortest_subscribed_tick_in_either_order() {
    for ticks in [[60, 1], [1, 60]] {
        let fixture = FetchFixture::new();
        let frame = crate::sidebar::frame::assemble_frame(
            vec![pane("terminal_7", "tab_1")],
            crate::utils::time::unix_now_ms() - 3_000,
            "rimz-test",
        );
        fixture.host_data.lock().unwrap().inputs = Some(HostInputs::from_frame(frame));
        let subscribers = Subscribers::default();
        let (eldest, _eldest_rx) =
            subscriber(&fixture, "01", "terminal_7", ticks[0], wake_channel().0);
        let (younger, _younger_rx) =
            subscriber(&fixture, "02", "terminal_8", ticks[1], wake_channel().0);
        subscribe(&subscribers, eldest);
        subscribe(&subscribers, younger);
        let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
        let mut worker = fixture.worker();
        worker.session_listed = |_, _| true;
        let last_attempt = Instant::now() - Duration::from_secs(2);
        worker.producer_cadence.last_attempt = Some(last_attempt);

        worker.run_cycle(
            &fixture.state,
            FetchRequest::default(),
            CycleTrigger::Backstop,
            true,
            &mut sink,
        );
        assert_ne!(
            worker.producer_cadence.last_attempt,
            Some(last_attempt),
            "a 3 s old frame is due at the room's 1 s tick (ticks {ticks:?})"
        );
    }
}

#[test]
fn the_worker_witness_is_its_eldest_renderers_pane() {
    let fixture = FetchFixture::new();
    let subscribers = Subscribers::default();
    let (eldest, _eldest_rx) = subscriber(&fixture, "01", "terminal_7", 2, wake_channel().0);
    let (younger, _younger_rx) = subscriber(&fixture, "02", "terminal_8", 2, wake_channel().0);
    subscribe(&subscribers, eldest);
    subscribe(&subscribers, younger);
    let mut sink = ResultSink::shared(subscribers.clone(), fixture.host_data.clone());

    assert_eq!(
        sink.witness(),
        Some(PaneId::from_parts(MuxName::Zellij, "terminal_7"))
    );
    unsubscribe(&subscribers, "01");
    sink.begin_cycle();
    assert_eq!(
        sink.witness(),
        Some(PaneId::from_parts(MuxName::Zellij, "terminal_8")),
        "the next eldest's pane takes over"
    );
}

#[test]
fn a_full_wake_channel_does_not_block_failure_publication_or_peer_completion() {
    let fixture = FetchFixture::new();
    let (full, _stalled) = std::sync::mpsc::sync_channel(1);
    full.send(Wakeup::Tick).unwrap();
    let subscribers = Subscribers::default();
    let (eldest, _eldest_rx) = subscriber(&fixture, "01", "terminal_7", 2, wake_channel().0);
    let (stalled, _stalled_rx) = subscriber(&fixture, "02", "terminal_8", 2, full);
    let (other, other_rx) = subscriber(&fixture, "03", "terminal_9", 2, wake_channel().0);
    for subscriber in [eldest, stalled, other] {
        subscribe(&subscribers, subscriber);
    }
    let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        sink.publish(Err("failed fold".into()));
        let _ = done_tx.send(());
    });

    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the publication returns with one inbox full");
    assert!(other_rx.completion.load(Ordering::Relaxed));
    assert!(matches!(
        other_rx.views.lock().latest.since(0).pop().unwrap(),
        FetchUpdate::Failed { .. }
    ));
}

fn heal_frame(sidebars: &[&str], observed_at_ms: u64) -> PaneFrame {
    let mut panes = vec![pane("terminal_1", "tab_1")];
    panes.extend(sidebars.iter().map(|raw| crate::pane::PaneRef {
        command: Some(crate::pane::SIDEBAR_CHROME_TITLE.to_owned()),
        ..pane(raw, "tab_1")
    }));
    let mut frame = crate::sidebar::frame::assemble_frame(panes, observed_at_ms, "rimz-test");
    frame.observed_at_ms = observed_at_ms;
    frame
}

#[test]
fn heal_waits_out_the_dwell_on_observation_stamps_then_rests() {
    let grace = crate::sidebar::FRESH_PANE_GRACE.as_millis() as u64;
    let now = Instant::now();
    let mut gate = heal::HealGate::default();

    assert!(gate.start_if_due(&heal_frame(&["s1"], 0), now).is_none());
    assert!(
        gate.start_if_due(&heal_frame(&["s1"], grace * 3), now)
            .is_none(),
        "one sidebar per view is no duplicate, however long it lasts",
    );
    let duplicate = |at| heal_frame(&["s1", "s2"], at);
    assert!(
        gate.start_if_due(&duplicate(1_000), now).is_none(),
        "seen once"
    );
    assert!(
        gate.start_if_due(&duplicate(1_000), now).is_none(),
        "a repeated observation is no dwell",
    );
    assert!(
        gate.start_if_due(&duplicate(1_000 + grace - 1), now)
            .is_none()
    );
    let done = gate
        .start_if_due(&duplicate(1_000 + grace), now)
        .expect("frames a grace apart start a pass");
    assert!(
        gate.start_if_due(&duplicate(1_000 + 3 * grace), now)
            .is_none(),
        "one pass in flight at a time",
    );

    drop(done);
    let finished = Instant::now();
    assert!(
        gate.start_if_due(&duplicate(1_000 + 4 * grace), finished)
            .is_none(),
        "the next pass rests a grace after the last one finished",
    );
    assert!(
        gate.start_if_due(
            &duplicate(1_000 + 4 * grace),
            finished + crate::sidebar::FRESH_PANE_GRACE,
        )
        .is_some()
    );
}

#[test]
fn heal_dwell_restarts_when_the_duplicate_disappears() {
    let grace = crate::sidebar::FRESH_PANE_GRACE.as_millis() as u64;
    let now = Instant::now();
    let mut gate = heal::HealGate::default();

    assert!(
        gate.start_if_due(&heal_frame(&["s1", "s2"], 0), now)
            .is_none()
    );
    assert!(
        gate.start_if_due(&heal_frame(&["s1"], grace / 2), now)
            .is_none()
    );
    assert!(
        gate.start_if_due(&heal_frame(&["s1", "s2"], grace), now)
            .is_none(),
        "a duplicate that left and returned starts its dwell again",
    );
    assert!(
        gate.start_if_due(&heal_frame(&["s1", "s2"], 2 * grace), now)
            .is_some()
    );
}

thread_local! {
    static HEAL_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn produced_frames_start_one_heal_pass_and_cached_folds_none() {
    let grace = crate::sidebar::FRESH_PANE_GRACE.as_millis() as u64;
    let fixture = FetchFixture::new();
    let subscribers = Subscribers::default();
    let mut worker = fixture.worker();
    worker.spawn_heal = |pass| {
        HEAL_PASSES.set(HEAL_PASSES.get() + 1);
        drop(pass);
    };
    let now = Instant::now();
    worker.heal_duplicate_sidebars(&heal_frame(&["s1", "s2"], 0), &subscribers, now);
    assert_eq!(HEAL_PASSES.get(), 0);
    worker.heal_duplicate_sidebars(&heal_frame(&["s1", "s2"], grace), &subscribers, now);
    assert_eq!(HEAL_PASSES.get(), 1);
    worker.heal_duplicate_sidebars(&heal_frame(&["s1", "s2"], 2 * grace), &subscribers, now);
    assert_eq!(HEAL_PASSES.get(), 1, "no second pass within a grace");

    // A dwell already met: only a produced frame may act on it.
    let mut worker = fixture.worker();
    worker.spawn_heal = |_| panic!("a cached fold must not heal");
    assert!(
        worker
            .heal
            .start_if_due(&heal_frame(&["s1", "s2"], 0), now)
            .is_none()
    );
    fixture.host_data.lock().unwrap().inputs =
        Some(HostInputs::from_frame(heal_frame(&["s1", "s2"], 3 * grace)));
    let outcomes = fixture.run_with(FetchRequest::default(), &mut worker);
    assert!(
        outcomes.iter().all(|update| !matches!(
            update,
            FetchUpdate::Snapshot {
                source: SnapshotSource::Produced,
                ..
            }
        )),
        "the cycle stayed cached",
    );
}

#[test]
fn focus_events_reach_the_work_pane_in_the_cycle_they_request() {
    use crate::wakeup::events::{SidebarEvent, SidebarEventEnvelope};
    let (s, a, b) = (
        pane("terminal_0", "tab_1").pane_id,
        pane("terminal_1", "tab_1").pane_id,
        pane("terminal_2", "tab_1").pane_id,
    );
    let focus = |sent: u64, focused: &PaneId, unfocused: &PaneId| {
        SidebarEventEnvelope::new(
            workspace(),
            None,
            sent,
            SidebarEvent::FocusChanged {
                focused: vec![focused.clone()],
                unfocused: vec![unfocused.clone()],
            },
        )
    };
    let walk = [focus(10, &b, &a), focus(11, &s, &b)];
    for events in [&walk[..], &walk[1..]] {
        let fixture = FetchFixture::new();
        let now = crate::utils::time::unix_now_ms();
        let mut sidebar = pane("terminal_0", "tab_1");
        sidebar.command = Some("rimz-sidebar".into());
        let frame = crate::sidebar::frame::assemble_frame(
            vec![
                sidebar,
                pane("terminal_1", "tab_1"),
                pane("terminal_2", "tab_1"),
            ],
            now.saturating_sub(1_000),
            "rimz-test",
        );
        write_zellij_focus_topology(
            &fixture.runtime,
            "rimz-test",
            now,
            0,
            vec![
                zellij_topology_pane(0, "rimz-sidebar", "/tmp/project"),
                zellij_topology_pane(1, "zsh", "/tmp/project"),
                zellij_topology_pane(2, "zsh", "/tmp/project"),
            ],
        );
        fixture.host_data.lock().unwrap().inputs = Some(HostInputs::from_frame(frame));
        let mut worker = fixture.worker();
        let views = fixture.host_data.lock().unwrap().views.clone();
        let (requests, requested) = std::sync::mpsc::channel();
        let ingress = super::super::plane::RoomEvents::new(
            &fixture.runtime,
            views.clone(),
            Arc::default(),
            Subscribers::default(),
            requests,
        );
        for event in events {
            ingress.dispatch(event.clone());
        }
        let request = requested
            .try_recv()
            .expect("a focus event requests a cycle");
        run_cycle_for_pane(
            &mut worker,
            &fixture.state,
            request,
            fixture.host_data.clone(),
            s.clone(),
        );

        let fold = views.lock().fold.clone().unwrap();
        let folded = fold.frame.as_ref().unwrap();
        assert_eq!(
            folded.work_panes().collect::<Vec<_>>(),
            [&b],
            "the fold's frame"
        );
        let published = crate::sidebar::cache::read_snapshot_cache(
            &fixture.runtime.pane_frame_path(),
            "rimz-test",
        )
        .expect("the focus event published the frame");
        assert_eq!(
            published.work_panes().collect::<Vec<_>>(),
            [&b],
            "the frame file"
        );
    }
}

fn zellij_topology_pane(
    id: u64,
    command: &str,
    cwd: &str,
) -> crate::mux::zellij::pane_topology::PaneTopologyPane {
    crate::mux::zellij::pane_topology::PaneTopologyPane {
        id,
        is_plugin: false,
        is_fullscreen: false,
        is_suppressed: false,
        is_floating: false,
        exited: false,
        is_held: false,
        tab_position: 0,
        tab_viewed: true,
        stable_tab_id: Some(0),
        tab_name: None,
        pane_x: Some(id * 40),
        pane_columns: Some(40),
        title: Some(format!("pane-{id}")),
        pane_command: Some(command.to_owned()),
        pane_cwd: Some(cwd.to_owned()),
        pane_pid: None,
        terminal_command: Some(command.to_owned()),
    }
}

fn write_zellij_focus_topology(
    runtime: &RuntimePaths,
    session: &str,
    produced_at_ms: u64,
    client_pane: u64,
    panes: Vec<crate::mux::zellij::pane_topology::PaneTopologyPane>,
) {
    use crate::mux::zellij::pane_topology::{
        PaneTopologyCache, TopologyClientView, TopologyClients, ZellijPaneId,
        pane_topology_cache_path,
    };
    let cache = PaneTopologyCache {
        session_name: session.to_owned(),
        produced_at_ms,
        writer: None,
        focused_pane: None,
        clients: Some(TopologyClients {
            human_clients: None,
            viewed_panes: None,
            views: vec![TopologyClientView {
                client_id: 1,
                pane_id: ZellijPaneId::Terminal(client_pane),
            }],
        }),
        clients_withheld: false,
        panes,
    };
    std::fs::write(
        pane_topology_cache_path(runtime),
        serde_json::to_vec(&cache).unwrap(),
    )
    .unwrap();
}

#[test]
fn focus_event_publishes_new_focus_register_within_event_ttl() {
    use crate::ids::MuxClientId;
    use crate::pane::ClientPaneView;
    use crate::sidebar::cache::{PresenceStamp, presence_stamp_path, read_snapshot_cache};
    use crate::wakeup::events::{SidebarEvent, SidebarEventEnvelope};

    let fixture = FetchFixture::new();
    let now = crate::utils::time::unix_now_ms();
    let prior_ms = now.saturating_sub(1_000);
    let session = "rimz-test";
    std::fs::write(
        presence_stamp_path(&fixture.runtime),
        serde_json::to_vec(&PresenceStamp {
            written_at_ms: now,
            mux: Some(MuxName::Zellij),
            session_name: Some(session.to_owned()),
        })
        .unwrap(),
    )
    .unwrap();

    let mut sidebar = pane("terminal_0", "tab_0");
    sidebar.command = Some("rimz-sidebar".into());
    let pane_a = pane("terminal_1", "tab_0");
    let pane_b = pane("terminal_2", "tab_0");
    let (s, a, b) = (
        sidebar.pane_id.clone(),
        pane_a.pane_id.clone(),
        pane_b.pane_id.clone(),
    );
    let c = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let client_1 = MuxClientId::Zellij(1);
    let mut prior =
        crate::sidebar::frame::assemble_frame(vec![sidebar, pane_a, pane_b], prior_ms, session);
    prior.focused_pane = Some(a.clone());
    prior.viewed_panes = vec![a.clone()];
    prior.client_views = vec![ClientPaneView {
        client_id: client_1.clone(),
        pane_id: a.clone(),
    }];
    prior.client_view_fresh = true;
    std::fs::write(
        fixture.runtime.pane_frame_path(),
        serde_json::to_vec(&prior).unwrap(),
    )
    .unwrap();
    fixture.host_data.lock().unwrap().inputs = Some(HostInputs::from_frame(prior));
    let mut worker = fixture.worker();

    // Mux topology now shows client 1 moved from terminal_1 to terminal_2,
    // stamped before the event so the second request's floor always exceeds
    // the frame this cycle retains.
    write_zellij_focus_topology(
        &fixture.runtime,
        session,
        now.saturating_sub(500),
        2,
        vec![
            zellij_topology_pane(0, "rimz-sidebar", "/tmp"),
            zellij_topology_pane(1, "zsh", "/tmp"),
            zellij_topology_pane(2, "zsh", "/tmp"),
        ],
    );

    let views = fixture.host_data.lock().unwrap().views.clone();
    let (requests, requested) = std::sync::mpsc::channel();
    let ingress = super::super::plane::RoomEvents::new(
        &fixture.runtime,
        views.clone(),
        Arc::default(),
        Subscribers::default(),
        requests,
    );
    ingress.dispatch(SidebarEventEnvelope::new(
        fixture.workspace_id.clone(),
        Some(session.to_owned()),
        now,
        SidebarEvent::FocusChanged {
            focused: vec![b.clone()],
            unfocused: vec![a.clone()],
        },
    ));
    let request = requested
        .try_recv()
        .expect("FocusChanged requests a fetch cycle");

    let forks_before = crate::proc::testkit::spawn_count();
    let updates = run_cycle_for_pane(
        &mut worker,
        &fixture.state,
        request,
        fixture.host_data.clone(),
        s.clone(),
    );
    assert_eq!(
        crate::proc::testkit::spawn_count() - forks_before,
        0,
        "forced focus production over fresh Zellij cache forks nothing"
    );
    assert!(
        updates.iter().all(FetchUpdate::is_success),
        "cycle must succeed without failing production"
    );

    let expected_views = vec![ClientPaneView {
        client_id: client_1.clone(),
        pane_id: b.clone(),
    }];
    let published = read_snapshot_cache(&fixture.runtime.pane_frame_path(), session)
        .expect("published pane frame");
    assert_eq!(published.focused_pane, Some(b.clone()));
    assert_eq!(published.viewed_panes, vec![b.clone()]);
    assert_eq!(published.client_views, expected_views);
    assert!(published.client_view_fresh);
    assert_eq!(published.work_panes().collect::<Vec<_>>(), [&b]);

    let fold = views.lock().fold.clone().unwrap();
    let folded = fold.frame.as_ref().unwrap();
    assert_eq!(folded.focused_pane, Some(b.clone()));
    assert_eq!(folded.work_panes().collect::<Vec<_>>(), [&b]);

    // A FocusChanged naming a pane the retained frame lacks still lands via
    // replay_pending_focus in the same cycle while updating the focus register.
    let later = crate::utils::time::unix_now_ms().saturating_add(1);
    write_zellij_focus_topology(
        &fixture.runtime,
        session,
        later,
        0,
        vec![
            zellij_topology_pane(0, "rimz-sidebar", "/tmp"),
            zellij_topology_pane(1, "zsh", "/tmp"),
            zellij_topology_pane(2, "zsh", "/tmp"),
            zellij_topology_pane(3, "zsh", "/tmp"),
        ],
    );
    ingress.dispatch(SidebarEventEnvelope::new(
        fixture.workspace_id.clone(),
        Some(session.to_owned()),
        later,
        SidebarEvent::FocusChanged {
            focused: vec![s.clone()],
            unfocused: vec![c.clone()],
        },
    ));
    let unheld_request = requested
        .try_recv()
        .expect("unheld FocusChanged requests a cycle");
    let updates = run_cycle_for_pane(
        &mut worker,
        &fixture.state,
        unheld_request,
        fixture.host_data.clone(),
        s.clone(),
    );
    assert!(updates.iter().all(FetchUpdate::is_success));
    let published = read_snapshot_cache(&fixture.runtime.pane_frame_path(), session)
        .expect("republished pane frame");
    assert_eq!(published.focused_pane, Some(s.clone()));
    assert_eq!(published.viewed_panes, vec![s.clone()]);
    assert_eq!(
        published.client_views,
        vec![ClientPaneView {
            client_id: client_1,
            pane_id: s,
        }]
    );
    assert_eq!(
        published.work_panes().collect::<Vec<_>>(),
        [&c],
        "unheld FocusChanged replays onto the newly produced frame"
    );
}

#[test]
fn focus_request_preserves_fresh_worktree_roots_while_merged_fresh_panes_floors_them() {
    use crate::ids::MuxClientId;
    use crate::pane::ClientPaneView;
    use crate::sidebar::cache::{PresenceStamp, presence_stamp_path, read_snapshot_cache};
    use crate::wakeup::events::{SidebarEvent, SidebarEventEnvelope};

    let repo_dir = tempfile::tempdir().unwrap();
    let repo = std::fs::canonicalize(repo_dir.path()).unwrap();
    let init = std::process::Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["init", "-q"])
        .status()
        .expect("run git init");
    assert!(init.success(), "git init must succeed");

    let fixture = FetchFixture::new();
    let session = "rimz-test";
    let record = crate::workspace::record::WorkspaceRecord {
        layout: 2,
        workspace_id: fixture.workspace_id.clone(),
        project_root: repo.clone(),
        worktree_root: None,
        session_name: session.to_owned(),
        root_class: crate::workspace::RootClass::Repo,
        rimz_bin: None,
        rimz_build: None,
        host_pid_ns: None,
        pins: Default::default(),
        remote_control_off: Default::default(),
        agent_shell: None,
        terminal_path: None,
        skipped: Vec::new(),
        updated_at: jiff::Timestamp::now(),
    };
    std::fs::write(
        &fixture.state.workspace_record,
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let now = crate::utils::time::unix_now_ms();
    let prior_ms = now.saturating_sub(1_000);
    std::fs::write(
        presence_stamp_path(&fixture.runtime),
        serde_json::to_vec(&PresenceStamp {
            written_at_ms: now,
            mux: Some(MuxName::Zellij),
            session_name: Some(session.to_owned()),
        })
        .unwrap(),
    )
    .unwrap();

    let sentinel_root = repo.join("cached-sentinel");
    std::fs::write(
        fixture.runtime.group_roots_path(),
        serde_json::to_vec(&serde_json::json!({
            "refreshed_at_ms": prior_ms,
            "roots": [sentinel_root],
            "marker_names": {}
        }))
        .unwrap(),
    )
    .unwrap();
    let roots_bytes_before = std::fs::read(fixture.runtime.group_roots_path()).unwrap();

    let repo_str = repo.to_string_lossy().into_owned();
    let mut sidebar = pane("terminal_0", "tab_0");
    sidebar.command = Some("rimz-sidebar".into());
    sidebar.cwd = Some(repo_str.clone());
    let mut pane_a = pane("terminal_1", "tab_0");
    pane_a.cwd = Some(repo_str.clone());
    let mut pane_b = pane("terminal_2", "tab_0");
    pane_b.cwd = Some(repo_str.clone());
    let (s, a, b) = (
        sidebar.pane_id.clone(),
        pane_a.pane_id.clone(),
        pane_b.pane_id.clone(),
    );
    let client_1 = MuxClientId::Zellij(1);
    let mut prior =
        crate::sidebar::frame::assemble_frame(vec![sidebar, pane_a, pane_b], prior_ms, session);
    prior.focused_pane = Some(a.clone());
    prior.viewed_panes = vec![a.clone()];
    prior.client_views = vec![ClientPaneView {
        client_id: client_1,
        pane_id: a.clone(),
    }];
    prior.client_view_fresh = true;
    std::fs::write(
        fixture.runtime.pane_frame_path(),
        serde_json::to_vec(&prior).unwrap(),
    )
    .unwrap();
    fixture.host_data.lock().unwrap().inputs = Some(HostInputs::from_frame(prior));
    let mut worker = fixture.worker();

    write_zellij_focus_topology(
        &fixture.runtime,
        session,
        now,
        2,
        vec![
            zellij_topology_pane(0, "rimz-sidebar", &repo_str),
            zellij_topology_pane(1, "zsh", &repo_str),
            zellij_topology_pane(2, "zsh", &repo_str),
        ],
    );

    let views = fixture.host_data.lock().unwrap().views.clone();
    let (requests, requested) = std::sync::mpsc::channel();
    let ingress = super::super::plane::RoomEvents::new(
        &fixture.runtime,
        views,
        Arc::default(),
        Subscribers::default(),
        requests,
    );
    ingress.dispatch(SidebarEventEnvelope::new(
        fixture.workspace_id.clone(),
        Some(session.to_owned()),
        now,
        SidebarEvent::FocusChanged {
            focused: vec![b.clone()],
            unfocused: vec![a.clone()],
        },
    ));
    let focus_request = requested.try_recv().expect("FocusChanged requests a cycle");

    let forks_before = crate::proc::testkit::spawn_count();
    let updates = run_cycle_for_pane(
        &mut worker,
        &fixture.state,
        focus_request,
        fixture.host_data.clone(),
        s.clone(),
    );
    assert!(updates.iter().all(FetchUpdate::is_success));
    let published = read_snapshot_cache(&fixture.runtime.pane_frame_path(), session)
        .expect("published pane frame");
    assert_eq!(
        published.focused_pane,
        Some(b.clone()),
        "focus cycle must run a topology production"
    );
    assert_eq!(
        crate::proc::testkit::spawn_count() - forks_before,
        0,
        "focus production must not fork git worktree list or mux commands"
    );
    assert_eq!(
        std::fs::read(fixture.runtime.group_roots_path()).unwrap(),
        roots_bytes_before,
        "focus production must leave fresh group-roots.json untouched"
    );

    // Merging a focus request with a fresh-panes request still floors the
    // worktree-roots lane and re-enumerates roots.
    ingress.dispatch(SidebarEventEnvelope::new(
        fixture.workspace_id.clone(),
        Some(session.to_owned()),
        now + 1,
        SidebarEvent::PanesChanged,
    ));
    let panes_request = requested
        .try_recv()
        .expect("PanesChanged requests fresh panes");
    let mut focus_then_panes = focus_request;
    focus_then_panes.merge(panes_request);

    let forks_before = crate::proc::testkit::spawn_count();
    let updates = run_cycle_for_pane(
        &mut worker,
        &fixture.state,
        focus_then_panes,
        fixture.host_data.clone(),
        s,
    );
    assert!(updates.iter().all(FetchUpdate::is_success));
    assert_eq!(
        crate::proc::testkit::spawn_count() - forks_before,
        1,
        "merged fresh-panes request must re-enumerate worktree roots via git"
    );
    let updated_roots: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture.runtime.group_roots_path()).unwrap())
            .unwrap();
    assert!(
        updated_roots["refreshed_at_ms"]
            .as_u64()
            .is_some_and(|at| at >= now)
    );
    assert_eq!(
        updated_roots["roots"],
        serde_json::json!([repo.to_string_lossy().into_owned()])
    );
}

#[test]
fn fetch_request_merge_keeps_strongest_mode_and_each_floor() {
    let normal = FetchRequest::default();
    let focus = FetchRequest {
        mode: FetchMode::FreshPanes,
        min_pane_cache_ms: Some(100),
        min_roots_cache_ms: None,
        min_topology_produced_at_ms: None,
    };
    let fresh_panes = FetchRequest {
        mode: FetchMode::FreshPanes,
        min_pane_cache_ms: Some(80),
        min_roots_cache_ms: Some(80),
        min_topology_produced_at_ms: None,
    };
    let hard = FetchRequest {
        mode: FetchMode::HardRefresh,
        min_pane_cache_ms: Some(90),
        min_roots_cache_ms: Some(90),
        min_topology_produced_at_ms: None,
    };
    let topology = FetchRequest::fresh_topology(120);
    let later_topology = FetchRequest::fresh_topology(150);

    assert_eq!(
        (
            topology.mode,
            topology.min_pane_cache_ms,
            topology.min_roots_cache_ms,
            topology.min_topology_produced_at_ms,
        ),
        (FetchMode::FreshPanes, None, None, Some(120))
    );

    let merge = |mut left: FetchRequest, right: FetchRequest| {
        left.merge(right);
        (
            left.mode,
            left.min_pane_cache_ms,
            left.min_roots_cache_ms,
            left.min_topology_produced_at_ms,
        )
    };
    assert_eq!(
        merge(focus, normal),
        (FetchMode::FreshPanes, Some(100), None, None)
    );
    assert_eq!(
        merge(normal, focus),
        (FetchMode::FreshPanes, Some(100), None, None)
    );
    assert_eq!(
        merge(focus, fresh_panes),
        (FetchMode::FreshPanes, Some(100), Some(80), None)
    );
    assert_eq!(
        merge(fresh_panes, focus),
        (FetchMode::FreshPanes, Some(100), Some(80), None)
    );
    assert_eq!(
        merge(focus, hard),
        (FetchMode::HardRefresh, Some(100), Some(90), None)
    );
    assert_eq!(
        merge(hard, focus),
        (FetchMode::HardRefresh, Some(100), Some(90), None)
    );
    assert_eq!(
        merge(topology, normal),
        (FetchMode::FreshPanes, None, None, Some(120))
    );
    assert_eq!(
        merge(normal, topology),
        (FetchMode::FreshPanes, None, None, Some(120))
    );
    assert_eq!(
        merge(topology, later_topology),
        (FetchMode::FreshPanes, None, None, Some(150))
    );
    assert_eq!(
        merge(later_topology, topology),
        (FetchMode::FreshPanes, None, None, Some(150))
    );
    assert_eq!(
        merge(topology, fresh_panes),
        (FetchMode::FreshPanes, Some(80), Some(80), Some(120))
    );
    assert_eq!(
        merge(hard, topology),
        (FetchMode::HardRefresh, Some(90), Some(90), Some(120))
    );
}

#[test]
fn fetch_fixture_refuses_producer_mux_subprocesses() {
    let fixture = FetchFixture::new();
    let mut worker = fixture.worker();
    let forks_before = crate::proc::testkit::spawn_count();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = fixture.run_with(FetchRequest::fresh_pane_frame(), &mut worker);
    }));
    assert_eq!(
        crate::proc::testkit::spawn_count() - forks_before,
        0,
        "fixture guard must panic before spawning any mux subprocess"
    );
    let payload = result.expect_err("forcing production without a topology cache must panic");
    let message = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("<non-string panic>");
    let program = message
        .strip_prefix(crate::mux::FORBIDDEN_MUX_COMMAND_PREFIX)
        .and_then(|rest| rest.strip_prefix(": "))
        .and_then(|command| command.split_whitespace().next())
        .map(std::path::Path::new)
        .and_then(std::path::Path::file_name);
    assert_eq!(
        program,
        Some(std::ffi::OsStr::new("zellij")),
        "unexpected panic message: {message}"
    );
}

fn auto_approve_test_snapshot(
    workspace_id: &WorkspaceId,
    pane_id: &PaneId,
    ask_hex: &str,
    since: jiff::Timestamp,
    now: jiff::Timestamp,
) -> SidebarSnapshot {
    let mut agent = crate::testkit::agent_state("claude", "sess-aa", since);
    agent.status = crate::agents::AgentStatus::Waiting;
    agent.waiting_since = Some(since);
    agent.mode = Some(crate::agents::PermissionMode::AutoApprove);
    agent.open_ask = Some(crate::agents::OpenAsk {
        id: crate::ids::AskId::parse(&format!("ask_{ask_hex}")).expect("ask id"),
        kind: crate::agents::AskKind::Permission,
        extra_questions: 0,
        detail: Some("Bash: ls".to_owned()),
        since,
        native_key: None,
        granted_mode: Some(crate::agents::PermissionMode::Auto),
        permission_tool: None,
        plan_excerpt: None,
    });
    let mut snapshot = SidebarSnapshot::build_with_agents(workspace_id.clone(), vec![agent], now);
    Arc::make_mut(&mut snapshot.agent_panes).push(crate::store::snapshot::PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: AgentKind::new_unchecked("claude"),
        kind_ordinal: None,
        name: None,
        name_explicit: false,
        profile: None,
        role: None,
        channel: None,
        agent_id: Some(AgentSessionId::from("sess-aa")),
        pane_id: pane_id.clone(),
        pane_pid: None,
        worktree_path: None,
        worktree_branch: None,
    });
    snapshot
}

#[test]
fn publish_fold_publishes_before_running_auto_approve() {
    let fixture = FetchFixture::new();
    let mut worker = fixture.worker();
    let since = jiff::Timestamp::from_second(1_700_000_000).expect("ts");
    let due = since + Duration::from_secs(5 * 60 + 5);
    let agent_pane = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let snapshot = auto_approve_test_snapshot(
        &fixture.workspace_id,
        &agent_pane,
        "00000000000000a1",
        since,
        due,
    );
    let views = fixture.host_data.lock().unwrap().views.clone();
    let observed_at_spawn = Arc::new(Mutex::new(Vec::new()));
    let probe = Arc::clone(&observed_at_spawn);
    worker.clock = super::super::clock::LoopClock::play(due);
    worker.auto_approve =
        crate::harness::auto_approve::AutoApprover::with_spawner(since, move |request| {
            let guard = views.lock();
            probe.lock().unwrap().push((
                request.ask_id.clone(),
                guard.revision,
                guard.fold.is_some(),
            ));
            true
        });
    let (wake, _events) = wake_channel();
    let (mut sink, _reader) = single_sink(fixture.host_data.clone(), wake);
    worker.publish_fold(
        &fixture.state,
        frameless(snapshot),
        FetchPhase::Final,
        SnapshotSource::Cached,
        &mut sink,
    );
    let seen = observed_at_spawn.lock().unwrap();
    assert_eq!(
        seen.as_slice(),
        [(
            crate::ids::AskId::parse("ask_00000000000000a1").unwrap(),
            1,
            true
        )],
        "auto-approve must run after sink.publish has published the fold"
    );
}

#[test]
fn approve_asks_ignores_carried_or_withheld_client_views() {
    let since = jiff::Timestamp::from_second(1_700_000_000).expect("ts");
    let young = since + Duration::from_secs(60);
    let young_ms = young.as_millisecond() as u64;
    let agent_pane = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let view = crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: agent_pane.clone(),
    };

    let before_ms = (since - Duration::from_secs(10)).as_millisecond() as u64;
    for (
        label,
        client_view_fresh,
        client_sample_withheld,
        client_view_at_ms,
        presence_views_at_ms,
    ) in [
        (
            "carried-over non-fresh frame views",
            false,
            false,
            None,
            None,
        ),
        (
            "withheld fresh frame views",
            true,
            true,
            Some(young_ms),
            None,
        ),
        ("withheld presence views", false, true, None, Some(young_ms)),
        (
            "cached presence stamped newer than source observation",
            false,
            false,
            None,
            Some(before_ms),
        ),
        (
            "fresh frame view observed before ask opened",
            true,
            false,
            Some(before_ms),
            None,
        ),
    ] {
        let fixture = FetchFixture::new();
        let snapshot = auto_approve_test_snapshot(
            &fixture.workspace_id,
            &agent_pane,
            "00000000000000a2",
            since,
            young,
        );
        let mut worker = fixture.worker();
        let spawned = Arc::new(Mutex::new(Vec::new()));
        let sink_log = Arc::clone(&spawned);
        worker.clock = super::super::clock::LoopClock::play(young);
        worker.auto_approve =
            crate::harness::auto_approve::AutoApprover::with_spawner(since, move |request| {
                sink_log.lock().unwrap().push(request.ask_id.clone());
                true
            });
        let mut frame = crate::sidebar::frame::assemble_frame(
            Vec::new(),
            young_ms,
            worker.config.session_name.clone(),
        );
        frame.viewed_panes = vec![agent_pane.clone()];
        frame.client_views = vec![view.clone()];
        frame.client_view_fresh = client_view_fresh;
        frame.client_sample_withheld = client_sample_withheld;
        frame.client_view_at_ms = client_view_at_ms;
        frame.presence_views_at_ms = presence_views_at_ms;
        if presence_views_at_ms.is_some() {
            frame.presence = Some(crate::store::snapshot::PresenceSample {
                human_clients: 1,
                last_input_ms: None,
                client_input_ms: Default::default(),
                client_views: vec![view.clone()],
                sampled_at_ms: young_ms,
            });
        }
        let fold = WorkspaceFold {
            sampled_at: Instant::now(),
            workspace: WorkspaceSnapshot(snapshot.clone()),
            frame: Some(Arc::new(frame)),
        };
        let (wake, _events) = wake_channel();
        let (mut sink, _reader) = single_sink(fixture.host_data.clone(), wake);
        worker.publish_fold(
            &fixture.state,
            fold,
            FetchPhase::Final,
            SnapshotSource::Cached,
            &mut sink,
        );
        assert!(
            spawned.lock().unwrap().is_empty(),
            "{label} must not spawn while the ask is young"
        );
        // Advancing to `since + 5m` (earlier than `young + 5m`) proves the
        // carried, withheld, or pre-ask view did not restart the clock.
        worker.clock.advance(Duration::from_secs(4 * 60));
        worker.publish_fold(
            &fixture.state,
            frameless(snapshot.clone()),
            FetchPhase::Final,
            SnapshotSource::Cached,
            &mut sink,
        );
        assert_eq!(
            *spawned.lock().unwrap(),
            [crate::ids::AskId::parse("ask_00000000000000a2").unwrap()],
            "{label} must not restart the default 5-minute clock past open + 5m"
        );
    }

    let other_pane = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    let other_view = crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: other_pane,
    };
    let make_framed = |session: &str,
                       snapshot: &SidebarSnapshot,
                       client_views: Vec<crate::pane::ClientPaneView>,
                       viewed_panes: Vec<PaneId>,
                       fresh: bool,
                       withheld: bool,
                       at_ms: Option<u64>,
                       presence_at_ms: Option<u64>| {
        let mut frame =
            crate::sidebar::frame::assemble_frame(Vec::new(), young_ms, session.to_owned());
        frame.client_views = client_views.clone();
        frame.viewed_panes = viewed_panes;
        frame.client_view_fresh = fresh;
        frame.client_sample_withheld = withheld;
        frame.client_view_at_ms = at_ms;
        frame.presence_views_at_ms = presence_at_ms;
        if let Some(sampled_at_ms) = presence_at_ms {
            frame.presence = Some(crate::store::snapshot::PresenceSample {
                human_clients: 1,
                last_input_ms: Some(sampled_at_ms),
                client_input_ms: [(view.client_id.clone(), sampled_at_ms)].into(),
                client_views: vec![view.clone()],
                sampled_at_ms,
            });
        }
        WorkspaceFold {
            sampled_at: Instant::now(),
            workspace: WorkspaceSnapshot(snapshot.clone()),
            frame: Some(Arc::new(frame)),
        }
    };
    let diff_results: Vec<(&str, bool)> = [
        (
            "carried new arrival neither restarts nor replaces baseline",
            vec![other_view.clone()],
            vec![view.clone()],
            Vec::new(),
            false,
            false,
            Some(young_ms),
            None,
        ),
        (
            "withheld new arrival neither restarts nor replaces baseline",
            vec![other_view.clone()],
            vec![view.clone()],
            Vec::new(),
            true,
            true,
            Some(young_ms),
            None,
        ),
        (
            "carried leave neither restarts nor replaces baseline",
            vec![view.clone()],
            Vec::new(),
            Vec::new(),
            false,
            false,
            Some(young_ms),
            None,
        ),
        (
            "withheld leave neither restarts nor replaces baseline",
            vec![view.clone()],
            Vec::new(),
            Vec::new(),
            true,
            true,
            Some(young_ms),
            None,
        ),
        (
            "presence views and clock without fresh frame view ignored",
            vec![other_view.clone()],
            vec![other_view.clone()],
            Vec::new(),
            false,
            false,
            None,
            Some(young_ms),
        ),
        (
            "viewed_panes without client_views ignored",
            vec![other_view.clone()],
            vec![other_view.clone()],
            vec![agent_pane.clone()],
            true,
            false,
            Some(young_ms),
            None,
        ),
    ]
    .into_iter()
    .map(
        |(label, baseline, mid, viewed, fresh, withheld, mid_at, presence_at)| {
            let fixture = FetchFixture::new();
            let snapshot = auto_approve_test_snapshot(
                &fixture.workspace_id,
                &agent_pane,
                "00000000000000a2",
                since,
                young,
            );
            let mut worker = fixture.worker();
            let spawned = Arc::new(Mutex::new(Vec::new()));
            let sink_log = Arc::clone(&spawned);
            worker.clock = super::super::clock::LoopClock::play(young);
            worker.auto_approve =
                crate::harness::auto_approve::AutoApprover::with_spawner(since, move |request| {
                    sink_log.lock().unwrap().push(request.ask_id.clone());
                    true
                });
            let (wake, _events) = wake_channel();
            let (mut sink, _reader) = single_sink(fixture.host_data.clone(), wake);
            let session = worker.config.session_name.clone();
            for fold in [
                make_framed(
                    &session,
                    &snapshot,
                    baseline.clone(),
                    Vec::new(),
                    true,
                    false,
                    Some(before_ms),
                    None,
                ),
                make_framed(
                    &session,
                    &snapshot,
                    mid,
                    viewed,
                    fresh,
                    withheld,
                    mid_at,
                    presence_at,
                ),
                make_framed(
                    &session,
                    &snapshot,
                    baseline,
                    Vec::new(),
                    true,
                    false,
                    Some(young_ms + 10_000),
                    None,
                ),
            ] {
                worker.publish_fold(
                    &fixture.state,
                    fold,
                    FetchPhase::Final,
                    SnapshotSource::Cached,
                    &mut sink,
                );
            }
            worker.clock.advance(Duration::from_secs(4 * 60));
            worker.publish_fold(
                &fixture.state,
                frameless(snapshot),
                FetchPhase::Final,
                SnapshotSource::Cached,
                &mut sink,
            );
            (label, spawned.lock().unwrap().len() == 1)
        },
    )
    .collect();
    let expected: Vec<(&str, bool)> = diff_results
        .iter()
        .map(|&(label, _)| (label, true))
        .collect();
    assert_eq!(diff_results, expected);
}

#[test]
fn approve_asks_restarts_only_on_client_view_arrival_or_leave() {
    let since = jiff::Timestamp::from_second(1_700_000_000).expect("ts");
    let before_ms = (since - Duration::from_secs(10)).as_millisecond() as u64;
    let young = since + Duration::from_secs(60);
    let young_ms = young.as_millisecond() as u64;
    let agent_pane = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let other_pane = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    let third_pane = PaneId::from_parts(MuxName::Zellij, "terminal_10");
    let c1_agent = crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: agent_pane.clone(),
    };
    let c2_agent = crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(2),
        pane_id: agent_pane.clone(),
    };
    let c1_other = crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: other_pane,
    };
    let c1_third = crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: third_pane,
    };

    let run_case = |reads: Vec<(u64, Vec<crate::pane::ClientPaneView>)>,
                    presence_only_after: bool|
     -> (bool, bool) {
        let fixture = FetchFixture::new();
        let snapshot = auto_approve_test_snapshot(
            &fixture.workspace_id,
            &agent_pane,
            "00000000000000a5",
            since,
            young,
        );
        let mut worker = fixture.worker();
        let spawned = Arc::new(Mutex::new(Vec::new()));
        let sink_log = Arc::clone(&spawned);
        worker.clock = super::super::clock::LoopClock::play(young);
        worker.auto_approve =
            crate::harness::auto_approve::AutoApprover::with_spawner(since, move |request| {
                sink_log.lock().unwrap().push(request.ask_id.clone());
                true
            });
        let (wake, _events) = wake_channel();
        let (mut sink, _reader) = single_sink(fixture.host_data.clone(), wake);
        let session = worker.config.session_name.clone();
        for (at_ms, views) in reads {
            let mut frame =
                crate::sidebar::frame::assemble_frame(Vec::new(), at_ms, session.clone());
            frame.client_views = views;
            frame.client_view_fresh = true;
            frame.client_view_at_ms = Some(at_ms);
            if presence_only_after && at_ms == young_ms {
                frame.presence_views_at_ms = Some(young_ms + 30_000);
                frame.presence = Some(crate::store::snapshot::PresenceSample {
                    human_clients: 1,
                    last_input_ms: Some(young_ms + 30_000),
                    client_input_ms: [(c1_agent.client_id.clone(), young_ms + 30_000)].into(),
                    client_views: vec![c2_agent.clone()],
                    sampled_at_ms: young_ms + 30_000,
                });
            }
            worker.publish_fold(
                &fixture.state,
                WorkspaceFold {
                    sampled_at: Instant::now(),
                    workspace: WorkspaceSnapshot(snapshot.clone()),
                    frame: Some(Arc::new(frame)),
                },
                FetchPhase::Final,
                SnapshotSource::Cached,
                &mut sink,
            );
        }
        worker.clock.advance(Duration::from_secs(4 * 60));
        worker.publish_fold(
            &fixture.state,
            frameless(snapshot.clone()),
            FetchPhase::Final,
            SnapshotSource::Cached,
            &mut sink,
        );
        let at_open_due = !spawned.lock().unwrap().is_empty();
        spawned.lock().unwrap().clear();
        worker.clock.advance(Duration::from_secs(60));
        worker.publish_fold(
            &fixture.state,
            frameless(snapshot),
            FetchPhase::Final,
            SnapshotSource::Cached,
            &mut sink,
        );
        let at_young_due = !spawned.lock().unwrap().is_empty();
        (at_open_due, at_young_due)
    };

    let cases = [
        (
            "staying client does not restart",
            run_case(
                vec![
                    (before_ms, vec![c1_agent.clone()]),
                    (young_ms, vec![c1_agent.clone()]),
                ],
                false,
            ),
            (true, true),
        ),
        (
            "first sighting restarts once and staying afterwards does not",
            run_case(
                vec![
                    (young_ms, vec![c1_agent.clone()]),
                    (young_ms + 30_000, vec![c1_agent.clone()]),
                ],
                false,
            ),
            (false, true),
        ),
        (
            "second client arrival restarts",
            run_case(
                vec![
                    (before_ms, vec![c1_agent.clone()]),
                    (young_ms, vec![c1_agent.clone(), c2_agent.clone()]),
                ],
                false,
            ),
            (false, true),
        ),
        (
            "one client leaving while another stays restarts",
            run_case(
                vec![
                    (before_ms, vec![c1_agent.clone(), c2_agent.clone()]),
                    (young_ms, vec![c1_agent.clone()]),
                ],
                false,
            ),
            (false, true),
        ),
        (
            "all clients detaching restarts",
            run_case(
                vec![(before_ms, vec![c1_agent.clone()]), (young_ms, Vec::new())],
                false,
            ),
            (false, true),
        ),
        (
            "move between other panes does not restart",
            run_case(
                vec![
                    (before_ms, vec![c1_other.clone()]),
                    (young_ms, vec![c1_third]),
                ],
                false,
            ),
            (true, true),
        ),
        (
            "same or older client_view_at_ms ignored",
            run_case(
                vec![
                    (before_ms, vec![c1_other.clone()]),
                    (before_ms, vec![c1_agent.clone()]),
                    (before_ms - 1, vec![c2_agent.clone()]),
                    (young_ms, vec![c1_other.clone()]),
                ],
                false,
            ),
            (true, true),
        ),
        (
            "presence change and input clock ignored by host",
            run_case(
                vec![
                    (before_ms, vec![c1_agent.clone()]),
                    (young_ms, vec![c1_agent.clone()]),
                ],
                true,
            ),
            (true, true),
        ),
    ];
    let actual: Vec<_> = cases.iter().map(|(label, got, _)| (*label, *got)).collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(label, _, want)| (*label, *want))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn approve_asks_keeps_arrival_during_transient_binding_gap() {
    let since = jiff::Timestamp::from_second(1_700_000_000).expect("ts");
    let before_ms = (since - Duration::from_secs(10)).as_millisecond() as u64;
    let young = since + Duration::from_secs(60);
    let young_ms = young.as_millisecond() as u64;
    let agent_pane = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let other_pane = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    let c1_other = crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: other_pane,
    };
    let c1_agent = crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: agent_pane.clone(),
    };

    let fixture = FetchFixture::new();
    let mut bound = auto_approve_test_snapshot(
        &fixture.workspace_id,
        &agent_pane,
        "00000000000000a6",
        since,
        young,
    );
    bound.panes_produced_at_ms = Some(before_ms);
    let unbound = SidebarSnapshot {
        panes_produced_at_ms: Some(young_ms),
        agent_panes: Arc::new(Vec::new()),
        ..bound.clone()
    };
    let rebound = SidebarSnapshot {
        panes_produced_at_ms: Some(young_ms + 30_000),
        ..bound.clone()
    };

    let mut worker = fixture.worker();
    let spawned = Arc::new(Mutex::new(Vec::new()));
    let sink_log = Arc::clone(&spawned);
    worker.clock = super::super::clock::LoopClock::play(young);
    worker.auto_approve =
        crate::harness::auto_approve::AutoApprover::with_spawner(since, move |request| {
            sink_log.lock().unwrap().push(request.ask_id.clone());
            true
        });
    let (wake, _events) = wake_channel();
    let (mut sink, _reader) = single_sink(fixture.host_data.clone(), wake);
    let session = worker.config.session_name.clone();
    let framed = |snapshot: SidebarSnapshot,
                  views: Vec<crate::pane::ClientPaneView>,
                  at_ms: u64| {
        let mut frame = crate::sidebar::frame::assemble_frame(Vec::new(), at_ms, session.clone());
        frame.client_views = views;
        frame.client_view_fresh = true;
        frame.client_view_at_ms = Some(at_ms);
        WorkspaceFold {
            sampled_at: Instant::now(),
            workspace: WorkspaceSnapshot(snapshot),
            frame: Some(Arc::new(frame)),
        }
    };

    for fold in [
        framed(bound, vec![c1_other], before_ms),
        framed(unbound, vec![c1_agent.clone()], young_ms),
        framed(rebound.clone(), vec![c1_agent], young_ms + 30_000),
    ] {
        worker.publish_fold(
            &fixture.state,
            fold,
            FetchPhase::Final,
            SnapshotSource::Cached,
            &mut sink,
        );
    }

    worker.clock.advance(Duration::from_secs(4 * 60));
    worker.publish_fold(
        &fixture.state,
        frameless(rebound.clone()),
        FetchPhase::Final,
        SnapshotSource::Cached,
        &mut sink,
    );
    assert!(
        spawned.lock().unwrap().is_empty(),
        "arrival during binding gap must delay past open + 5m"
    );

    worker.clock.advance(Duration::from_secs(60));
    worker.publish_fold(
        &fixture.state,
        frameless(rebound),
        FetchPhase::Final,
        SnapshotSource::Cached,
        &mut sink,
    );
    assert_eq!(
        *spawned.lock().unwrap(),
        [crate::ids::AskId::parse("ask_00000000000000a6").unwrap()],
        "rebound pane must dispatch once arrival + 5m elapses"
    );
}

#[test]
fn approve_asks_uses_worker_clock_not_wall_clock() {
    let fixture = FetchFixture::new();
    let mut worker = fixture.worker();
    // Synthetic timestamp years in the past so wall clock (`Timestamp::now()`)
    // would immediately treat the ask as due.
    let since = jiff::Timestamp::from_second(1_580_000_000).expect("ts");
    let young = since + Duration::from_secs(60);
    let agent_pane = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let snapshot = auto_approve_test_snapshot(
        &fixture.workspace_id,
        &agent_pane,
        "00000000000000a3",
        since,
        young,
    );
    let spawned = Arc::new(Mutex::new(Vec::new()));
    let sink_log = Arc::clone(&spawned);
    worker.clock = super::super::clock::LoopClock::play(young);
    worker.auto_approve =
        crate::harness::auto_approve::AutoApprover::with_spawner(since, move |request| {
            sink_log.lock().unwrap().push(request.ask_id.clone());
            true
        });
    let (wake, _events) = wake_channel();
    let (mut sink, _reader) = single_sink(fixture.host_data.clone(), wake);
    worker.publish_fold(
        &fixture.state,
        frameless(snapshot.clone()),
        FetchPhase::Final,
        SnapshotSource::Cached,
        &mut sink,
    );
    assert!(
        spawned.lock().unwrap().is_empty(),
        "ask is only 60s old on the worker clock and must not use wall clock"
    );

    worker.clock.advance(Duration::from_secs(4 * 60));
    worker.publish_fold(
        &fixture.state,
        frameless(snapshot),
        FetchPhase::Final,
        SnapshotSource::Cached,
        &mut sink,
    );
    assert_eq!(
        *spawned.lock().unwrap(),
        [crate::ids::AskId::parse("ask_00000000000000a3").unwrap()],
        "advancing the worker clock past the default 5-minute delay makes the ask due"
    );
}

#[test]
fn approve_asks_honors_configured_delay_and_skips_invalid_value() {
    let case = std::env::var("RIMZ_TEST_AUTO_APPROVE_DELAY_CASE").ok();
    let Some(case) = case.as_deref() else {
        for (case, toml) in [
            ("3m", "[agents]\nauto-approve-delay = \"3m\"\n"),
            ("2m", "[agents]\nauto-approve-delay = \"2m\"\n"),
            (
                "2m-focus-then-fix",
                "[agents]\nauto-approve-delay = \"2m\"\n",
            ),
            ("soon", "[agents]\nauto-approve-delay = \"soon\"\n"),
            ("non-string", "[agents]\nauto-approve-delay = 180\n"),
            (
                "malformed",
                "[agents]\nauto-approve-delay = \"2h\"\n[broken\n",
            ),
        ] {
            let home = tempfile::tempdir().unwrap();
            let rimz_home = home.path().join(".rimz");
            std::fs::create_dir_all(&rimz_home).unwrap();
            std::fs::write(rimz_home.join("config.toml"), toml).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "sidebar_pane::app::fetch::tests::approve_asks_honors_configured_delay_and_skips_invalid_value",
                    "--nocapture",
                ])
                .env("RIMZ_UNIT_TEST_RIMZ_HOME", &rimz_home)
                .env("RIMZ_TEST_AUTO_APPROVE_DELAY_CASE", case)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "case {case} failed:\nstdout:\n{stdout}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stderr),
            );
        }
        return;
    };

    fn capture_logs(run: impl FnOnce()) -> String {
        let logs = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(Arc::new(logs.reopen().unwrap()))
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        std::fs::read_to_string(logs.path()).unwrap()
    }

    let fixture = FetchFixture::new();
    let mut worker = fixture.worker();
    let since = jiff::Timestamp::from_second(1_700_000_000).expect("ts");
    let before_three = since + Duration::from_secs(3 * 60 - 1);
    let agent_pane = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let snapshot = auto_approve_test_snapshot(
        &fixture.workspace_id,
        &agent_pane,
        "00000000000000a4",
        since,
        before_three,
    );
    let empty_snapshot = SidebarSnapshot {
        agents: Arc::new(Vec::new()),
        ..snapshot.clone()
    };
    let spawned = Arc::new(Mutex::new(Vec::new()));
    let sink_log = Arc::clone(&spawned);
    worker.clock = super::super::clock::LoopClock::play(before_three);
    worker.auto_approve =
        crate::harness::auto_approve::AutoApprover::with_spawner(since, move |request| {
            sink_log.lock().unwrap().push(request.ask_id.clone());
            true
        });
    let (wake, _events) = wake_channel();
    let (mut sink, _reader) = single_sink(fixture.host_data.clone(), wake);
    let first_logs = capture_logs(|| {
        worker.publish_fold(
            &fixture.state,
            frameless(snapshot.clone()),
            FetchPhase::Final,
            SnapshotSource::Cached,
            &mut sink,
        );
    });
    assert!(
        spawned.lock().unwrap().is_empty(),
        "case {case}: must not spawn before 3m"
    );

    match case {
        "3m" => {
            worker.clock.advance(Duration::from_secs(1));
            worker.publish_fold(
                &fixture.state,
                frameless(snapshot),
                FetchPhase::Final,
                SnapshotSource::Cached,
                &mut sink,
            );
            assert_eq!(
                *spawned.lock().unwrap(),
                [crate::ids::AskId::parse("ask_00000000000000a4").unwrap()],
                "configured 3m delay must dispatch at 3m"
            );
        }
        "2m" | "soon" | "non-string" | "malformed" => {
            let config_path = crate::config::MachineConfig::config_path()
                .display()
                .to_string();
            let repeat_logs = capture_logs(|| {
                worker.clock.advance(Duration::from_secs(10 * 60));
                worker.publish_fold(
                    &fixture.state,
                    frameless(snapshot.clone()),
                    FetchPhase::Final,
                    SnapshotSource::Cached,
                    &mut sink,
                );
            });
            assert!(
                spawned.lock().unwrap().is_empty(),
                "invalid or unreadable auto-approve-delay `{case}` must fail closed without falling back to 5m"
            );
            if matches!(case, "non-string" | "malformed") {
                for part in [
                    "cannot auto-approve:",
                    config_path.as_str(),
                    "rimz config get",
                ] {
                    assert!(
                        first_logs.contains(part),
                        "case {case}: missing {part:?} in first warning log:\n{first_logs}"
                    );
                }
            } else {
                assert!(
                    first_logs.contains("agents.auto-approve-delay"),
                    "case {case}: missing key in first warning log:\n{first_logs}"
                );
            }
            assert!(
                !repeat_logs.contains("pressing no auto-approve prompt"),
                "case {case}: repeated eligible fold must deduplicate warning:\n{repeat_logs}"
            );

            let after_idle_logs = capture_logs(|| {
                worker.publish_fold(
                    &fixture.state,
                    frameless(empty_snapshot),
                    FetchPhase::Final,
                    SnapshotSource::Cached,
                    &mut sink,
                );
                worker.publish_fold(
                    &fixture.state,
                    frameless(snapshot),
                    FetchPhase::Final,
                    SnapshotSource::Cached,
                    &mut sink,
                );
            });
            assert!(
                after_idle_logs.contains("pressing no auto-approve prompt"),
                "case {case}: dedup must reset after an idle fold with no eligible asks:\n{after_idle_logs}"
            );
        }
        "2m-focus-then-fix" => {
            let since_ms = since.as_millisecond() as u64;
            let mut baseline_frame = crate::sidebar::frame::assemble_frame(
                Vec::new(),
                since_ms,
                worker.config.session_name.clone(),
            );
            baseline_frame.client_view_fresh = true;
            baseline_frame.client_view_at_ms = Some(since_ms);
            let visit = since + Duration::from_secs(2 * 60);
            let visit_ms = visit.as_millisecond() as u64;
            let mut visit_frame = crate::sidebar::frame::assemble_frame(
                Vec::new(),
                visit_ms,
                worker.config.session_name.clone(),
            );
            visit_frame.client_views = vec![crate::pane::ClientPaneView {
                client_id: crate::ids::MuxClientId::Zellij(1),
                pane_id: agent_pane.clone(),
            }];
            visit_frame.client_view_fresh = true;
            visit_frame.client_view_at_ms = Some(visit_ms);
            worker.clock = super::super::clock::LoopClock::play(visit);
            for frame in [baseline_frame, visit_frame] {
                worker.publish_fold(
                    &fixture.state,
                    WorkspaceFold {
                        sampled_at: Instant::now(),
                        workspace: WorkspaceSnapshot(snapshot.clone()),
                        frame: Some(Arc::new(frame)),
                    },
                    FetchPhase::Final,
                    SnapshotSource::Cached,
                    &mut sink,
                );
            }
            assert!(spawned.lock().unwrap().is_empty());

            crate::config::ConfigEditor::machine()
                .set("agents.auto-approve-delay", "3m")
                .unwrap();
            let unbound_snapshot = SidebarSnapshot {
                panes_produced_at_ms: Some(visit_ms + 10_000),
                agent_panes: Arc::new(Vec::new()),
                ..snapshot.clone()
            };
            worker.clock.advance(Duration::from_secs(10));
            worker.publish_fold(
                &fixture.state,
                frameless(unbound_snapshot),
                FetchPhase::Final,
                SnapshotSource::Cached,
                &mut sink,
            );
            assert!(spawned.lock().unwrap().is_empty());

            worker.clock =
                super::super::clock::LoopClock::play(since + Duration::from_secs(4 * 60));
            worker.publish_fold(
                &fixture.state,
                frameless(snapshot.clone()),
                FetchPhase::Final,
                SnapshotSource::Cached,
                &mut sink,
            );
            assert!(
                spawned.lock().unwrap().is_empty(),
                "arrival during invalid delay must survive pane unbind and hold until visit + 3m"
            );

            worker.clock =
                super::super::clock::LoopClock::play(since + Duration::from_secs(5 * 60));
            worker.publish_fold(
                &fixture.state,
                frameless(snapshot),
                FetchPhase::Final,
                SnapshotSource::Cached,
                &mut sink,
            );
            assert_eq!(
                *spawned.lock().unwrap(),
                [crate::ids::AskId::parse("ask_00000000000000a4").unwrap()],
                "fixed 3m delay must dispatch once visit + 3m elapses"
            );
        }
        other => panic!("unexpected case {other}"),
    }
}

fn three_tab_frame(
    mux: MuxName,
    extra_sibling_in_tab1: bool,
    omit_sibling_in_tab1: bool,
    omit_sidebar_1: bool,
) -> PaneFrame {
    let pane_for = |raw: &str, tab: &str| crate::pane::PaneRef {
        pane_id: PaneId::from_parts(mux, raw),
        ..pane(raw, tab)
    };
    let sidebar = |raw: &str, tab: &str| crate::pane::PaneRef {
        command: Some(crate::pane::SIDEBAR_CHROME_TITLE.to_owned()),
        ..pane_for(raw, tab)
    };
    let mut panes = vec![
        sidebar("sidebar_0", "tab_0"),
        pane_for("terminal_0", "tab_0"),
        sidebar("sidebar_2", "tab_2"),
        pane_for("terminal_2", "tab_2"),
    ];
    if !omit_sidebar_1 {
        panes.push(sidebar("sidebar_1", "tab_1"));
    }
    if !omit_sibling_in_tab1 {
        panes.push(pane_for("terminal_1", "tab_1"));
    }
    if extra_sibling_in_tab1 {
        panes.push(pane_for("terminal_1b", "tab_1"));
    }
    let mut frame = crate::sidebar::frame::assemble_frame(panes, 1_000, "rimz-test");
    frame.viewed_panes = vec![PaneId::from_parts(mux, "terminal_0")];
    frame
}

fn fold_with_frame(
    workspace_id: &crate::WorkspaceId,
    frame: Arc<PaneFrame>,
    viewed_panes: Vec<PaneId>,
) -> Arc<WorkspaceFold> {
    let mut snapshot = SidebarSnapshot::build(
        workspace_id.clone(),
        Vec::new(),
        jiff::Timestamp::UNIX_EPOCH,
    );
    snapshot.viewed_panes = viewed_panes;
    Arc::new(WorkspaceFold {
        sampled_at: Instant::now(),
        workspace: WorkspaceSnapshot(snapshot),
        frame: Some(frame),
    })
}

fn drain_wakes(rx: &std::sync::mpsc::Receiver<Wakeup>) -> Vec<Wakeup> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

#[test]
fn publish_skips_snapshot_wake_for_declared_hidden_member_on_unchanged_or_metrics_only_frame() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let fixture = FetchFixture::new();
        let (declared_tx, declared_rx) = wake_channel();
        let (undeclared_tx, undeclared_rx) = wake_channel();
        let (declared, _) = subscriber_for_mux(&fixture, mux, "1", "sidebar_1", 1, declared_tx);
        let (undeclared, _) = subscriber_for_mux(&fixture, mux, "2", "sidebar_2", 1, undeclared_tx);
        let declared_rev = declared.deferred_revision.clone();
        let declared_completion = declared.completion.clone();
        let subscribers = Subscribers::default();
        subscribe(&subscribers, declared);
        subscribe(&subscribers, undeclared);
        let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
        let views = fixture.host_data.lock().unwrap().views.clone();

        let base_frame = Arc::new(three_tab_frame(mux, false, false, false));
        let tab0_viewed = vec![PaneId::from_parts(mux, "terminal_0")];
        sink.publish(Ok((
            fold_with_frame(
                &fixture.workspace_id,
                Arc::clone(&base_frame),
                tab0_viewed.clone(),
            ),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(drain_wakes(&declared_rx), vec![Wakeup::Snapshot], "{mux:?}");
        assert_eq!(
            drain_wakes(&undeclared_rx),
            vec![Wakeup::Snapshot],
            "{mux:?}"
        );
        declared_completion.store(false, Ordering::SeqCst);
        let seed_revision = views.read().revision;
        declared_rev.store(seed_revision, Ordering::SeqCst);

        sink.publish(Ok((
            fold_with_frame(
                &fixture.workspace_id,
                Arc::clone(&base_frame),
                tab0_viewed.clone(),
            ),
            FetchPhase::Interim,
            SnapshotSource::Cached,
        )));
        assert_eq!(
            drain_wakes(&declared_rx),
            Vec::<Wakeup>::new(),
            "{mux:?}: interim same-frame"
        );
        assert_eq!(
            declared_rev.load(Ordering::SeqCst),
            seed_revision + 1,
            "{mux:?}: skip advances declaration"
        );
        assert!(!declared_completion.load(Ordering::Acquire), "{mux:?}");
        assert_eq!(
            drain_wakes(&undeclared_rx),
            vec![Wakeup::Snapshot],
            "{mux:?}"
        );

        sink.publish(Ok((
            fold_with_frame(
                &fixture.workspace_id,
                Arc::clone(&base_frame),
                tab0_viewed.clone(),
            ),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&declared_rx),
            Vec::<Wakeup>::new(),
            "{mux:?}: final same-frame"
        );
        assert_eq!(
            declared_rev.load(Ordering::SeqCst),
            seed_revision + 2,
            "{mux:?}: chained skip advances declaration"
        );
        assert!(
            declared_completion.swap(false, Ordering::Acquire),
            "{mux:?}"
        );
        assert_eq!(
            drain_wakes(&undeclared_rx),
            vec![Wakeup::Snapshot],
            "{mux:?}"
        );

        let mut metrics_frame = (*base_frame).clone();
        metrics_frame.tabs[0].panes[1].metrics.cpu_pct = Some(42);
        sink.publish(Ok((
            fold_with_frame(
                &fixture.workspace_id,
                Arc::new(metrics_frame),
                tab0_viewed.clone(),
            ),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&declared_rx),
            Vec::<Wakeup>::new(),
            "{mux:?}: metrics-only frame"
        );
        assert_eq!(
            declared_rev.load(Ordering::SeqCst),
            seed_revision + 3,
            "{mux:?}"
        );
        assert!(
            declared_completion.swap(false, Ordering::Acquire),
            "{mux:?}"
        );
        assert_eq!(
            drain_wakes(&undeclared_rx),
            vec![Wakeup::Snapshot],
            "{mux:?}"
        );

        let mut presence_frame = (*base_frame).clone();
        presence_frame.presence = Some(crate::store::snapshot::PresenceSample {
            human_clients: 1,
            last_input_ms: Some(2_000),
            client_input_ms: Default::default(),
            client_views: Vec::new(),
            sampled_at_ms: 2_000,
        });
        sink.publish(Ok((
            fold_with_frame(&fixture.workspace_id, Arc::new(presence_frame), tab0_viewed),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&declared_rx),
            Vec::<Wakeup>::new(),
            "{mux:?}: presence-only frame"
        );
        assert_eq!(
            declared_rev.load(Ordering::SeqCst),
            seed_revision + 4,
            "{mux:?}"
        );
        assert!(
            declared_completion.swap(false, Ordering::Acquire),
            "{mux:?}"
        );
        assert_eq!(
            drain_wakes(&undeclared_rx),
            vec![Wakeup::Snapshot],
            "{mux:?}"
        );

        let tab2_viewed = vec![PaneId::from_parts(mux, "terminal_2")];
        sink.publish(Ok((
            fold_with_frame(&fixture.workspace_id, Arc::clone(&base_frame), tab2_viewed),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&declared_rx),
            Vec::<Wakeup>::new(),
            "{mux:?}: unrelated tab viewed"
        );
        assert_eq!(
            declared_rev.load(Ordering::SeqCst),
            seed_revision + 5,
            "{mux:?}"
        );
        assert!(
            declared_completion.swap(false, Ordering::Acquire),
            "{mux:?}"
        );
        assert_eq!(
            drain_wakes(&undeclared_rx),
            vec![Wakeup::Snapshot],
            "{mux:?}"
        );

        sink.notify(
            &fixture.workspace_id,
            "rimz-test",
            SidebarEvent::Notify {
                title: "done".into(),
                body: "ready".into(),
                panes: vec![PaneId::from_parts(mux, "terminal_1")],
                recheck_unread: false,
                notification_kind: None,
            },
        );
        let wakes = drain_wakes(&declared_rx);
        assert_eq!(wakes.len(), 1, "{mux:?}: expected notify wake: {wakes:?}");
        assert!(matches!(wakes[0], Wakeup::Event(_)), "{mux:?}: {wakes:?}");
    }
}

#[test]
fn publish_wakes_declared_hidden_member_on_failure_own_view_change_reveal_or_binding() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        for case in [
            "failure",
            "sibling_added",
            "sibling_removed",
            "own_pane_unlisted",
            "viewed_own_working",
            "viewed_own_sidebar",
            "mapped",
            "resolved",
        ] {
            let fixture = FetchFixture::new();
            let (declared_tx, declared_rx) = wake_channel();
            let (declared, _) = subscriber_for_mux(&fixture, mux, "1", "sidebar_1", 1, declared_tx);
            let declared_rev = declared.deferred_revision.clone();
            let own_pane = declared.own_pane.clone();
            let subscribers = Subscribers::default();
            subscribe(&subscribers, declared);
            let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
            let views = fixture.host_data.lock().unwrap().views.clone();

            let base_frame = Arc::new(three_tab_frame(mux, false, false, false));
            let tab0_viewed = vec![PaneId::from_parts(mux, "terminal_0")];
            sink.publish(Ok((
                fold_with_frame(
                    &fixture.workspace_id,
                    Arc::clone(&base_frame),
                    tab0_viewed.clone(),
                ),
                FetchPhase::Final,
                SnapshotSource::Produced,
            )));
            assert_eq!(
                drain_wakes(&declared_rx),
                vec![Wakeup::Snapshot],
                "{mux:?}, {case}"
            );
            declared_rev.store(views.read().revision, Ordering::SeqCst);

            match case {
                "failure" => {
                    sink.publish(Err("offline".into()));
                }
                "sibling_added" => {
                    sink.publish(Ok((
                        fold_with_frame(
                            &fixture.workspace_id,
                            Arc::new(three_tab_frame(mux, true, false, false)),
                            tab0_viewed,
                        ),
                        FetchPhase::Final,
                        SnapshotSource::Produced,
                    )));
                }
                "sibling_removed" => {
                    sink.publish(Ok((
                        fold_with_frame(
                            &fixture.workspace_id,
                            Arc::new(three_tab_frame(mux, false, true, false)),
                            tab0_viewed,
                        ),
                        FetchPhase::Final,
                        SnapshotSource::Produced,
                    )));
                }
                "own_pane_unlisted" => {
                    sink.publish(Ok((
                        fold_with_frame(
                            &fixture.workspace_id,
                            Arc::new(three_tab_frame(mux, false, false, true)),
                            tab0_viewed,
                        ),
                        FetchPhase::Final,
                        SnapshotSource::Produced,
                    )));
                }
                "viewed_own_working" => {
                    sink.publish(Ok((
                        fold_with_frame(
                            &fixture.workspace_id,
                            Arc::clone(&base_frame),
                            vec![PaneId::from_parts(mux, "terminal_1")],
                        ),
                        FetchPhase::Final,
                        SnapshotSource::Produced,
                    )));
                }
                "viewed_own_sidebar" => {
                    sink.publish(Ok((
                        fold_with_frame(
                            &fixture.workspace_id,
                            Arc::clone(&base_frame),
                            vec![own_pane.clone()],
                        ),
                        FetchPhase::Final,
                        SnapshotSource::Produced,
                    )));
                }
                "mapped" => {
                    views.lock().presentation(&own_pane, Instant::now(), true);
                    sink.publish(Ok((
                        fold_with_frame(
                            &fixture.workspace_id,
                            Arc::clone(&base_frame),
                            tab0_viewed,
                        ),
                        FetchPhase::Final,
                        SnapshotSource::Produced,
                    )));
                }
                "resolved" => {
                    let mut resolved_frame = (*base_frame).clone();
                    resolved_frame.client_view_fresh = true;
                    resolved_frame.client_views = vec![crate::pane::ClientPaneView {
                        client_id: match mux {
                            MuxName::Zellij => crate::ids::MuxClientId::Zellij(7),
                            MuxName::Tmux => crate::ids::MuxClientId::Tmux("client-7".into()),
                        },
                        pane_id: own_pane.clone(),
                    }];
                    sink.publish(Ok((
                        fold_with_frame(
                            &fixture.workspace_id,
                            Arc::new(resolved_frame),
                            tab0_viewed,
                        ),
                        FetchPhase::Final,
                        SnapshotSource::Produced,
                    )));
                }
                _ => unreachable!(),
            }
            assert_eq!(
                drain_wakes(&declared_rx),
                vec![Wakeup::Snapshot],
                "{mux:?}, {case}: declared member must wake"
            );
        }
    }
}

#[test]
fn publish_wakes_mid_cycle_declared_subscriber_after_missed_own_view_change_on_same_frame() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let fixture = FetchFixture::new();
        let (existing_tx, existing_rx) = wake_channel();
        let (existing, _) = subscriber_for_mux(&fixture, mux, "2", "sidebar_2", 1, existing_tx);
        let subscribers = Subscribers::default();
        subscribe(&subscribers, existing);
        let mut sink = ResultSink::shared(subscribers.clone(), fixture.host_data.clone());
        let views = fixture.host_data.lock().unwrap().views.clone();

        let base_frame = Arc::new(three_tab_frame(mux, false, false, false));
        let tab0_viewed = vec![PaneId::from_parts(mux, "terminal_0")];
        sink.publish(Ok((
            fold_with_frame(&fixture.workspace_id, base_frame, tab0_viewed.clone()),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(drain_wakes(&existing_rx), vec![Wakeup::Snapshot], "{mux:?}");
        let seed_revision = views.read().revision;

        sink.begin_cycle();
        let (newcomer_tx, newcomer_rx) = wake_channel();
        let (newcomer, _) = subscriber_for_mux(&fixture, mux, "1", "sidebar_1", 1, newcomer_tx);
        let newcomer_rev = newcomer.deferred_revision.clone();
        subscribe(&subscribers, newcomer);
        newcomer_rev.store(seed_revision, Ordering::SeqCst);

        let dropped_frame = Arc::new(three_tab_frame(mux, false, true, false));
        sink.publish(Ok((
            fold_with_frame(
                &fixture.workspace_id,
                Arc::clone(&dropped_frame),
                tab0_viewed.clone(),
            ),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&newcomer_rx),
            Vec::<Wakeup>::new(),
            "{mux:?}: mid-cycle arrival gets no wake from in-flight cycle"
        );

        sink.begin_cycle();
        sink.publish(Ok((
            fold_with_frame(&fixture.workspace_id, dropped_frame, tab0_viewed),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&newcomer_rx),
            vec![Wakeup::Snapshot],
            "{mux:?}: newcomer must wake on next cycle same-frame publish"
        );
    }
}

#[test]
fn publish_wakes_mid_cycle_declared_subscriber_after_missed_own_view_change_on_replaced_frame() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let fixture = FetchFixture::new();
        let (existing_tx, existing_rx) = wake_channel();
        let (existing, _) = subscriber_for_mux(&fixture, mux, "2", "sidebar_2", 1, existing_tx);
        let subscribers = Subscribers::default();
        subscribe(&subscribers, existing);
        let mut sink = ResultSink::shared(subscribers.clone(), fixture.host_data.clone());
        let views = fixture.host_data.lock().unwrap().views.clone();

        let base_frame = Arc::new(three_tab_frame(mux, false, false, false));
        let tab0_viewed = vec![PaneId::from_parts(mux, "terminal_0")];
        sink.publish(Ok((
            fold_with_frame(&fixture.workspace_id, base_frame, tab0_viewed.clone()),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(drain_wakes(&existing_rx), vec![Wakeup::Snapshot], "{mux:?}");
        let seed_revision = views.read().revision;

        sink.begin_cycle();
        let (newcomer_tx, newcomer_rx) = wake_channel();
        let (newcomer, _) = subscriber_for_mux(&fixture, mux, "1", "sidebar_1", 1, newcomer_tx);
        let newcomer_rev = newcomer.deferred_revision.clone();
        subscribe(&subscribers, newcomer);
        newcomer_rev.store(seed_revision, Ordering::SeqCst);

        let dropped_frame = Arc::new(three_tab_frame(mux, false, true, false));
        sink.publish(Ok((
            fold_with_frame(
                &fixture.workspace_id,
                Arc::clone(&dropped_frame),
                tab0_viewed.clone(),
            ),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&newcomer_rx),
            Vec::<Wakeup>::new(),
            "{mux:?}: mid-cycle arrival gets no wake from in-flight cycle"
        );

        sink.begin_cycle();
        let mut replaced_frame = (*dropped_frame).clone();
        replaced_frame.tabs[0].panes[1].metrics.cpu_pct = Some(42);
        sink.publish(Ok((
            fold_with_frame(&fixture.workspace_id, Arc::new(replaced_frame), tab0_viewed),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&newcomer_rx),
            vec![Wakeup::Snapshot],
            "{mux:?}: newcomer must wake on next cycle replaced-frame publish"
        );
    }
}

#[test]
fn publish_wakes_declared_member_after_views_restore_republish() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let fixture = FetchFixture::new();
        let (declared_tx, declared_rx) = wake_channel();
        let (declared, _) = subscriber_for_mux(&fixture, mux, "1", "sidebar_1", 1, declared_tx);
        let declared_rev = declared.deferred_revision.clone();
        let subscribers = Subscribers::default();
        subscribe(&subscribers, declared);
        let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
        let views = fixture.host_data.lock().unwrap().views.clone();

        let base_frame = Arc::new(three_tab_frame(mux, false, false, false));
        let tab0_viewed = vec![PaneId::from_parts(mux, "terminal_0")];
        let terminal_1 = PaneId::from_parts(mux, "terminal_1");
        let fold_with_row = || {
            let row_pane = crate::pane::PaneRef {
                pane_id: terminal_1.clone(),
                ..pane("terminal_1", "tab_1")
            };
            let mut snapshot = crate::sidebar_pane::app::fixtures::snapshot_with_panes(
                &fixture.workspace_id,
                vec![row_pane],
            );
            snapshot.viewed_panes = tab0_viewed.clone();
            Arc::new(WorkspaceFold {
                sampled_at: Instant::now(),
                workspace: WorkspaceSnapshot(snapshot),
                frame: Some(Arc::clone(&base_frame)),
            })
        };

        sink.publish(Ok((
            fold_with_row(),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(drain_wakes(&declared_rx), vec![Wakeup::Snapshot], "{mux:?}");

        assert!(
            views
                .lock()
                .depart(std::slice::from_ref(&terminal_1), Instant::now()),
            "{mux:?}"
        );
        assert!(
            views
                .read()
                .fold
                .as_ref()
                .unwrap()
                .workspace
                .snapshot()
                .row_owning_pane(&terminal_1)
                .is_none(),
            "{mux:?}"
        );
        let departed_revision = views.read().revision;
        declared_rev.store(departed_revision, Ordering::SeqCst);

        assert!(views.lock().restore(&terminal_1), "{mux:?}");
        assert!(
            views
                .read()
                .fold
                .as_ref()
                .unwrap()
                .workspace
                .snapshot()
                .row_owning_pane(&terminal_1)
                .is_some(),
            "{mux:?}"
        );

        sink.publish(Ok((
            fold_with_row(),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&declared_rx),
            vec![Wakeup::Snapshot],
            "{mux:?}: declared member must wake after Views::restore republish"
        );
    }
}

#[test]
fn set_deferred_revision_does_not_regress_publisher_advance() {
    let shared = Arc::new(AtomicU64::new(0));
    let handle = FetchHandle::new(std::sync::mpsc::channel().0, Arc::default())
        .with_deferred_revision(shared.clone());

    handle.set_deferred_revision(Some(4));
    assert_eq!(handle.deferred_revision(), Some(4));

    assert_eq!(
        shared.compare_exchange(4, 5, Ordering::SeqCst, Ordering::SeqCst),
        Ok(4)
    );
    handle.set_deferred_revision(Some(4));
    assert_eq!(handle.deferred_revision(), Some(5));

    handle.set_deferred_revision(None);
    assert_eq!(handle.deferred_revision(), None);
}

#[test]
fn publish_skips_when_pane_already_declared_published_revision_but_wakes_on_reveal() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let fixture = FetchFixture::new();
        let (rx_tx, rx) = wake_channel();
        let (declared, _) = subscriber_for_mux(&fixture, mux, "1", "sidebar_1", 1, rx_tx);
        let pane = declared.own_pane.clone();
        let declared_rev = declared.deferred_revision.clone();
        let subscribers = Subscribers::default();
        subscribe(&subscribers, declared);
        let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
        let views = fixture.host_data.lock().unwrap().views.clone();

        let base_frame = Arc::new(three_tab_frame(mux, false, false, false));
        let tab0_viewed = vec![PaneId::from_parts(mux, "terminal_0")];

        sink.begin_cycle();
        sink.publish(Ok((
            fold_with_frame(
                &fixture.workspace_id,
                Arc::clone(&base_frame),
                tab0_viewed.clone(),
            ),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(drain_wakes(&rx), vec![Wakeup::Snapshot], "{mux:?}");
        let rev1 = views.read().revision;

        declared_rev.store(rev1 + 1, Ordering::SeqCst);
        let mut metrics_frame = three_tab_frame(mux, false, false, false);
        metrics_frame.tabs[0].panes[1].metrics.cpu_pct = Some(25);
        sink.publish(Ok((
            fold_with_frame(
                &fixture.workspace_id,
                Arc::new(metrics_frame),
                tab0_viewed.clone(),
            ),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&rx),
            Vec::<Wakeup>::new(),
            "{mux:?}: pane that already deferred the published revision on a concurrent pass skips wake"
        );
        let rev2 = views.read().revision;
        assert_eq!(rev2, rev1 + 1, "{mux:?}");
        assert_eq!(declared_rev.load(Ordering::SeqCst), rev2, "{mux:?}");

        declared_rev.store(rev2 + 1, Ordering::SeqCst);
        let mut reveal_frame = three_tab_frame(mux, false, false, false);
        reveal_frame.viewed_panes = vec![pane.clone()];
        sink.publish(Ok((
            fold_with_frame(
                &fixture.workspace_id,
                Arc::new(reveal_frame),
                vec![pane.clone()],
            ),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&rx),
            vec![Wakeup::Snapshot],
            "{mux:?}: reveal still wakes even if declaration already reached published revision"
        );
    }
}

#[test]
fn publish_wakes_member_when_stale_memo_matches_current_view_after_viewed_change() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let fixture = FetchFixture::new();
        let (tx, rx) = wake_channel();
        let (member, _) = subscriber_for_mux(&fixture, mux, "1", "sidebar_1", 1, tx);
        let member_rev = member.deferred_revision.clone();
        let subscribers = Subscribers::default();
        subscribe(&subscribers, member);
        let mut sink = ResultSink::shared(subscribers, fixture.host_data.clone());
        let views = fixture.host_data.lock().unwrap().views.clone();

        let tab0_viewed = vec![PaneId::from_parts(mux, "terminal_0")];
        let tab1_viewed = vec![PaneId::from_parts(mux, "terminal_1")];

        let seed_frame = Arc::new(three_tab_frame(mux, false, false, false));
        sink.publish(Ok((
            fold_with_frame(&fixture.workspace_id, seed_frame, tab0_viewed.clone()),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(drain_wakes(&rx), vec![Wakeup::Snapshot], "{mux:?}: seed");
        let seed_rev = views.read().revision;
        member_rev.store(seed_rev, Ordering::SeqCst);

        let mut frame_a = three_tab_frame(mux, false, false, false);
        frame_a.tabs[0].panes[1].metrics.cpu_pct = Some(11);
        let frame_a = Arc::new(frame_a);
        sink.publish(Ok((
            fold_with_frame(
                &fixture.workspace_id,
                Arc::clone(&frame_a),
                tab0_viewed.clone(),
            ),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&rx),
            Vec::<Wakeup>::new(),
            "{mux:?}: frame A leaves member hidden with view X"
        );

        let mut frame_b = three_tab_frame(mux, true, false, false);
        frame_b.viewed_panes = tab1_viewed.clone();
        let frame_b = Arc::new(frame_b);
        sink.publish(Ok((
            fold_with_frame(&fixture.workspace_id, frame_b, tab1_viewed),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&rx),
            vec![Wakeup::Snapshot],
            "{mux:?}: frame B wakes member while tab is viewed with view Y"
        );
        let rev_b = views.read().revision;
        member_rev.store(rev_b, Ordering::SeqCst);

        let frame_c = Arc::new(three_tab_frame(mux, false, false, false));
        sink.publish(Ok((
            fold_with_frame(&fixture.workspace_id, frame_c, tab0_viewed),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&rx),
            vec![Wakeup::Snapshot],
            "{mux:?}: frame C must wake member when hidden view returns from Y to stale memo X"
        );
        assert_eq!(
            member_rev.load(Ordering::SeqCst),
            rev_b,
            "{mux:?}: woken frame C must not advance declaration"
        );
    }
}

#[test]
fn publish_skips_member_across_three_replaced_frames_with_equal_own_view() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let fixture = FetchFixture::new();
        let (tx, rx) = wake_channel();
        let (member, _) = subscriber_for_mux(&fixture, mux, "1", "sidebar_1", 1, tx);
        let member_id = member.instance_id.clone();
        let member_rev = member.deferred_revision.clone();
        let subscribers = Subscribers::default();
        subscribe(&subscribers, member);
        let mut sink = ResultSink::shared(subscribers.clone(), fixture.host_data.clone());
        let views = fixture.host_data.lock().unwrap().views.clone();

        let tab0_viewed = vec![PaneId::from_parts(mux, "terminal_0")];
        let seed_frame = Arc::new(three_tab_frame(mux, false, false, false));
        sink.publish(Ok((
            fold_with_frame(
                &fixture.workspace_id,
                Arc::clone(&seed_frame),
                tab0_viewed.clone(),
            ),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(drain_wakes(&rx), vec![Wakeup::Snapshot], "{mux:?}: seed");
        let seed_rev = views.read().revision;
        member_rev.store(seed_rev, Ordering::SeqCst);

        sink.begin_cycle();
        sink.publish(Ok((
            fold_with_frame(&fixture.workspace_id, seed_frame, tab0_viewed.clone()),
            FetchPhase::Final,
            SnapshotSource::Produced,
        )));
        assert_eq!(
            drain_wakes(&rx),
            Vec::<Wakeup>::new(),
            "{mux:?}: same-frame publication skips"
        );
        let base_rev = views.read().revision;
        assert_eq!(member_rev.load(Ordering::SeqCst), base_rev, "{mux:?}");

        for step in 1..=3_u64 {
            let mut frame = three_tab_frame(mux, false, false, false);
            frame.tabs[0].panes[1].metrics.cpu_pct = Some(step as u16 * 10);
            let frame = Arc::new(frame);
            sink.begin_cycle();
            sink.publish(Ok((
                fold_with_frame(
                    &fixture.workspace_id,
                    Arc::clone(&frame),
                    tab0_viewed.clone(),
                ),
                FetchPhase::Final,
                SnapshotSource::Produced,
            )));
            assert_eq!(
                drain_wakes(&rx),
                Vec::<Wakeup>::new(),
                "{mux:?}: replaced frame {step} skips"
            );
            assert_eq!(
                member_rev.load(Ordering::SeqCst),
                base_rev + step,
                "{mux:?}: replaced frame {step} advances declaration"
            );
        }

        subscribers.lock().unwrap().remove(member_id.as_str());
        sink.begin_cycle();
        assert!(
            !sink.own_views.contains_key(&member_id),
            "{mux:?}: begin_cycle drops memo for departed subscriber"
        );
    }
}
