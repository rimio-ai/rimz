use super::*;
use crate::ids::{MuxName, SidebarInstanceId, WorkspaceId};
use jiff::Timestamp;
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

fn runtime() -> (TempDir, RuntimePaths) {
    let dir = TempDir::new().expect("tempdir");
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).expect("runtime");
    (dir, runtime)
}

fn anchor(stamp_ms: u64) -> FocusAnchor {
    FocusAnchor {
        nonce: FocusNonce::new(),
        session_name: "rimz-test".to_owned(),
        pane_id: PaneId::from_parts(MuxName::Tmux, "%1"),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: None,
        issued_at_ms: stamp_ms,
        applied_at_ms: Some(stamp_ms),
        state: FocusIntentState::Applied,
        pre_action: Vec::new(),
        source_pane: None,
        placement: None,
        order: None,
    }
}

fn view(client_id: u32, pane_id: &PaneId) -> ClientPaneView {
    ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(client_id),
        pane_id: pane_id.clone(),
    }
}

fn observed_snapshot(
    session_name: &str,
    live_panes: &[PaneId],
    client_views: Vec<ClientPaneView>,
) -> crate::store::snapshot::SidebarSnapshot {
    let workspace = WorkspaceId::parse("ws_0123456789abcdef01234567").expect("workspace");
    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        workspace,
        Vec::new(),
        Timestamp::now(),
    );
    let rows = live_panes
        .iter()
        .map(|pane_id| {
            let mut pane = crate::sidebar::test_support::pane("terminal_1", "zsh", "/tmp");
            pane.pane_id = pane_id.clone();
            pane.session_name = session_name.to_owned();
            let mut row = crate::sidebar::test_support::activity_row(
                false,
                None,
                Timestamp::now(),
                Path::new("/tmp"),
            );
            row.pane = Some(pane);
            row
        })
        .collect();
    snapshot.worktree_groups = vec![crate::sidebar::test_support::worktree_group(
        Path::new("/tmp"),
        rows,
    )]
    .into();
    snapshot.pane_session_name = Some(session_name.to_owned());
    snapshot.presence = Some(if client_views.is_empty() {
        crate::store::snapshot::SidebarPresence::Detached
    } else {
        crate::store::snapshot::SidebarPresence::Active
    });
    snapshot.client_views = client_views;
    snapshot
}

#[test]
fn v4_round_trip_preserves_optional_placement_without_offset() {
    let (_dir, runtime) = runtime();
    for placement in [
        serde_json::Value::Null,
        serde_json::json!({
            "row_id": "row-2", "viewport_row": -2,
        }),
    ] {
        let mut value = serde_json::to_value(anchor(1_000)).unwrap();
        value["placement"] = placement.clone();
        let anchor: FocusAnchor = serde_json::from_value(value).unwrap();
        store(&runtime, &anchor).unwrap();
        let file: serde_json::Value =
            serde_json::from_slice(&fs::read(runtime.focus_anchor_path()).unwrap()).unwrap();
        assert_eq!(file["v"], "rimz.focus-anchor.v4");
        assert!(file.get("offset").is_none());
        assert_eq!(file["placement"], placement);
        assert_eq!(load(&runtime), Some(anchor));
    }
}

#[test]
fn v4_round_trip_preserves_optional_input_stamp() {
    let (_dir, runtime) = runtime();
    for input_at_ms in [None, Some(900_u64)] {
        let mut value = serde_json::to_value(anchor(1_000)).unwrap();
        if let Some(stamp) = input_at_ms {
            value["input_at_ms"] = stamp.into();
        }
        let anchor: FocusAnchor = serde_json::from_value(value.clone()).unwrap();
        store(&runtime, &anchor).unwrap();
        let file: serde_json::Value =
            serde_json::from_slice(&fs::read(runtime.focus_anchor_path()).unwrap()).unwrap();
        assert_eq!(file["v"], "rimz.focus-anchor.v4");
        assert_eq!(file.get("input_at_ms"), value.get("input_at_ms"));
        assert_eq!(load(&runtime), Some(anchor));
    }
}

#[test]
fn v4_placement_without_held_loads_with_an_empty_opening_set() {
    let (_dir, runtime) = runtime();
    let mut file = serde_json::to_value(anchor(1_000)).unwrap();
    file["v"] = FOCUS_ANCHOR_VERSION.into();
    file["placement"] = serde_json::json!({"row_id": "row-2", "viewport_row": 3});
    atomic::write_temp_then_rename_cache(&runtime.focus_anchor_path(), &file).unwrap();

    let loaded = load(&runtime).expect("v4 anchor without held");
    assert_eq!(
        serde_json::to_value(loaded).unwrap()["placement"],
        file["placement"]
    );
}

#[test]
fn v4_placement_round_trip_preserves_the_opening_set() {
    let (_dir, runtime) = runtime();
    let mut value = serde_json::to_value(anchor(1_000)).unwrap();
    value["placement"] = serde_json::json!({
        "row_id": "row-2", "viewport_row": 3, "held": ["row-0", "row-1"],
    });
    let anchor: FocusAnchor = serde_json::from_value(value.clone()).unwrap();
    store(&runtime, &anchor).unwrap();

    let loaded = load(&runtime).expect("v4 anchor with held");
    assert_eq!(
        serde_json::to_value(loaded).unwrap()["placement"],
        value["placement"]
    );
}

#[test]
fn v3_offset_loads_without_placement() {
    let (_dir, runtime) = runtime();
    let mut value = serde_json::to_value(anchor(1_000)).unwrap();
    value["v"] = "rimz.focus-anchor.v3".into();
    value["offset"] = 7.into();
    value["placement"] = serde_json::json!({"row_id": "ignored", "viewport_row": 3});
    atomic::write_temp_then_rename_cache(&runtime.focus_anchor_path(), &value).unwrap();
    let loaded = serde_json::to_value(load(&runtime).expect("v3 anchor")).unwrap();
    assert!(loaded.get("offset").is_none());
    assert!(loaded.get("placement").is_none());
}

#[test]
fn stores_and_loads_anchor() {
    let (_dir, runtime) = runtime();
    let mut anchor = anchor(1_000);
    anchor.order = Some(FrozenOrder {
        groups: vec!["main".to_owned()],
        rows: vec![
            FrozenRow {
                id: "row-1".to_owned(),
                pane: Some("tmux:%1".to_owned()),
            },
            FrozenRow {
                id: "row-2".to_owned(),
                pane: Some("tmux:%2".to_owned()),
            },
        ],
        visible: HashSet::from(["row-2".to_owned()]),
    });

    store(&runtime, &anchor).expect("store anchor");

    assert_eq!(load(&runtime), Some(anchor));
}

#[test]
fn missing_order_loads_scroll_only_anchor() {
    let (_dir, runtime) = runtime();
    let anchor = anchor(1_000);
    let mut file = serde_json::to_value(FocusAnchorFile {
        v: FOCUS_ANCHOR_VERSION.to_owned(),
        anchor: anchor.clone(),
    })
    .expect("anchor json");
    file.as_object_mut().expect("file object").remove("order");
    atomic::write_temp_then_rename_cache(&runtime.focus_anchor_path(), &file)
        .expect("write anchor");

    assert_eq!(load(&runtime), Some(anchor));
}

#[test]
fn missing_anchor_loads_none() {
    let (_dir, runtime) = runtime();

    assert_eq!(load(&runtime), None);
}

#[test]
fn wrong_version_loads_none() {
    let (_dir, runtime) = runtime();
    let file = FocusAnchorFile {
        v: "rimz.focus-anchor.v0".to_owned(),
        anchor: anchor(1_000),
    };
    atomic::write_temp_then_rename_cache(&runtime.focus_anchor_path(), &file)
        .expect("write anchor");

    assert_eq!(load(&runtime), None);
}

#[test]
fn freshness_includes_ttl_boundary() {
    let ttl_ms = FOCUS_ANCHOR_FRESH.as_millis() as u64;

    assert!(is_fresh(1_000, 1_000 + ttl_ms));
    assert!(!is_fresh(1_000, 1_000 + ttl_ms + 1));
}

#[test]
fn request_broadcasts_focus_intent_before_dispatch() {
    let (_dir, runtime) = runtime();
    runtime.ensure_dirs().expect("runtime dirs");
    let instance = SidebarInstanceId::new();
    let socket_path = runtime.sock_dir.join("focus-intent-test.sock");
    let socket = UnixDatagram::bind(&socket_path).expect("bind wakeup socket");
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .expect("set socket timeout");
    crate::wakeup::heartbeat::write_heartbeat(
        &runtime,
        runtime.workspace_id.clone(),
        &instance,
        MuxName::Tmux,
        "rimz-test",
        &socket_path,
        None,
        None,
    )
    .expect("write heartbeat");
    let pane_id = PaneId::from_parts(MuxName::Tmux, "%1");

    let nonce = request_action_with_client_sample(
        &runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id: pane_id.clone(),
            source_pane: None,
            origin: FocusOrigin::User,
            input_at_ms: None,
            repair_generation: None,
            expected_pre_action: None,
            placement: None,
            order: None,
        },
        || Ok(Vec::new()),
        crate::utils::time::unix_now_ms,
    )
    .expect("request focus");

    let mut payload = [0_u8; 1024];
    let received = socket.recv(&mut payload).expect("receive focus intent");
    let envelope: crate::wakeup::events::SidebarEventEnvelope =
        serde_json::from_slice(&payload[..received]).expect("decode focus intent");
    assert_eq!(
        envelope.event,
        crate::wakeup::events::SidebarEvent::FocusIntent { pane_id, nonce }
    );
    assert_eq!(
        load(&runtime).expect("stored anchor").state,
        FocusIntentState::Requested
    );
}

#[test]
fn repair_fence_returns_the_observed_sample_without_replacing_an_intent() {
    let (_dir, runtime) = runtime();
    let prior = anchor(1_000);
    store(&runtime, &prior).expect("prior intent");
    let stranded = PaneId::from_parts(MuxName::Zellij, "terminal_0");
    let moved = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let expected = vec![view(1, &stranded)];
    let observed = vec![view(1, &moved)];
    let result = request_action_with_client_sample(
        &runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_2"),
            source_pane: None,
            origin: FocusOrigin::AutomaticRepair,
            input_at_ms: None,
            repair_generation: Some(3),
            expected_pre_action: Some(&expected),
            placement: None,
            order: None,
        },
        || Ok(observed.clone()),
        crate::utils::time::unix_now_ms,
    );
    assert!(
        matches!(result, Err(FocusActionError::PreObservationChanged { observed: sample }) if sample == observed)
    );
    assert_eq!(load(&runtime), Some(prior));
}

#[test]
fn request_action_samples_outside_focus_anchor_lock_and_fences_prior_change() {
    let (_dir, runtime) = runtime();
    let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let stranded = PaneId::from_parts(MuxName::Zellij, "terminal_0");
    let expected = vec![view(1, &stranded)];
    let prior = anchor(1_000);
    store(&runtime, &prior).expect("prior intent");

    let lock_free_during_sample = std::cell::Cell::new(false);
    let nonce = request_action_with_client_sample(
        &runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id: pane_id.clone(),
            source_pane: None,
            origin: FocusOrigin::User,
            input_at_ms: None,
            repair_generation: None,
            expected_pre_action: None,
            placement: None,
            order: None,
        },
        || {
            lock_free_during_sample.set(
                crate::disk::lock::WorkspaceLock::acquire_with_timeout(
                    &runtime.focus_anchor_lock(),
                    Duration::from_millis(50),
                )
                .is_ok(),
            );
            Ok(expected.clone())
        },
        || 2_000,
    )
    .expect("user request succeeds");
    assert!(
        lock_free_during_sample.get(),
        "request_action must not hold focus-anchor.lock while sampling clients"
    );
    assert_eq!(load(&runtime).expect("stored anchor").nonce, nonce);

    // When `expected_pre_action` is set, replacing the prior anchor during `sample()`
    // must fence the repair without clobbering the newer intent.
    let newer = anchor(3_000);
    let result = request_action_with_client_sample(
        &runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id,
            source_pane: None,
            origin: FocusOrigin::AutomaticRepair,
            input_at_ms: None,
            repair_generation: Some(4),
            expected_pre_action: Some(&expected),
            placement: None,
            order: None,
        },
        || {
            let _guard = crate::disk::lock::WorkspaceLock::acquire_with_timeout(
                &runtime.focus_anchor_lock(),
                Duration::from_millis(50),
            )
            .expect("focus-anchor.lock must be free during repair sample");
            store(&runtime, &newer).expect("concurrent intent");
            Ok(expected.clone())
        },
        || 3_500,
    );
    assert!(
        matches!(result, Err(FocusActionError::PreObservationChanged { ref observed }) if *observed == expected),
        "concurrent anchor change during repair sample must fence: {result:?}"
    );
    assert_eq!(load(&runtime), Some(newer));
}

#[test]
fn dispatch_action_releases_focus_anchor_lock_during_mux_call_and_serializes_dispatches() {
    let (_dir, runtime) = runtime();
    let mut first = anchor(1_000);
    first.state = FocusIntentState::Requested;
    first.applied_at_ms = None;
    store(&runtime, &first).expect("store first");

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let second = anchor(2_000);

    let (lock_acquired, cleared_while_in_flight, dispatch_result) = std::thread::scope(|scope| {
        let runtime_ref = &runtime;
        let handle = scope.spawn(move || {
            dispatch_action_with_focus(
                runtime_ref,
                first.nonce,
                FocusDispatchRetries::default(),
                || true,
                || {
                    entered_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    Ok(())
                },
            )
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let lock_acquired = crate::disk::lock::WorkspaceLock::acquire_with_timeout(
            &runtime.focus_anchor_lock(),
            Duration::from_millis(50),
        )
        .is_ok();
        let cleared_while_in_flight = if lock_acquired {
            let cleared = clear_matching(&runtime, first.nonce);
            store(&runtime, &second).expect("newer anchor");
            cleared
        } else {
            false
        };
        let _ = release_tx.send(());
        let result = handle.join().unwrap();
        (lock_acquired, cleared_while_in_flight, result)
    });
    assert!(
        lock_acquired,
        "dispatch_action_if_current must not hold focus-anchor.lock across focus_pane"
    );
    assert!(
        cleared_while_in_flight,
        "clear_matching must succeed while focus_pane is in flight"
    );
    assert!(
        matches!(dispatch_result, Ok(false)),
        "superseded dispatch must not overwrite the newer anchor: {dispatch_result:?}"
    );
    assert_eq!(load(&runtime), Some(second.clone()));

    // A failing superseded dispatch must not remove the newer anchor either.
    let mut failing = anchor(3_000);
    failing.state = FocusIntentState::Requested;
    failing.applied_at_ms = None;
    store(&runtime, &failing).expect("store failing");
    let replacement = anchor(4_000);
    let fail_result = dispatch_action_with_focus(
        &runtime,
        failing.nonce,
        FocusDispatchRetries::default(),
        || true,
        || {
            store(&runtime, &replacement).expect("replace during failing dispatch");
            Err(crate::mux::MuxErr::PaneNotInRoom {
                pane: failing.pane_id.clone(),
                session: failing.session_name.clone(),
            })
        },
    );
    assert!(
        matches!(fail_result, Err(FocusActionError::Dispatch(_))),
        "expected dispatch error: {fail_result:?}"
    );
    assert_eq!(
        load(&runtime),
        Some(replacement),
        "a failing dispatch must not delete a newer click's anchor"
    );

    // Concurrent dispatches must serialize their mux focus_pane calls.
    let mut a = anchor(5_000);
    a.state = FocusIntentState::Requested;
    a.applied_at_ms = None;
    let mut b = anchor(6_000);
    b.state = FocusIntentState::Requested;
    b.applied_at_ms = None;
    store(&runtime, &a).expect("store a");

    let active = AtomicUsize::new(0);
    let max_active = AtomicUsize::new(0);
    let (a_entered_tx, a_entered_rx) = std::sync::mpsc::channel();
    let (a_release_tx, a_release_rx) = std::sync::mpsc::channel();

    std::thread::scope(|scope| {
        let rt = &runtime;
        let active_ref = &active;
        let max_ref = &max_active;
        let t1 = scope.spawn(move || {
            dispatch_action_with_focus(
                rt,
                a.nonce,
                FocusDispatchRetries::default(),
                || true,
                || {
                    let cur = active_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    max_ref.fetch_max(cur, Ordering::SeqCst);
                    a_entered_tx.send(()).unwrap();
                    a_release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    active_ref.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                },
            )
        });
        a_entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // Replace anchor with `b` while `a` is inside `focus_pane` and launch `b`'s dispatch.
        store(&runtime, &b).expect("store b");
        let t2 = scope.spawn(move || {
            dispatch_action_with_focus(
                rt,
                b.nonce,
                FocusDispatchRetries::default(),
                || true,
                || {
                    let cur = active_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    max_ref.fetch_max(cur, Ordering::SeqCst);
                    active_ref.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                },
            )
        });
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(
            active.load(Ordering::SeqCst),
            1,
            "second dispatch must wait on focus-dispatch.lock until first focus_pane returns"
        );
        let _ = a_release_tx.send(());
        assert!(matches!(t1.join().unwrap(), Ok(false)));
        assert!(matches!(t2.join().unwrap(), Ok(true)));
    });
    assert_eq!(max_active.load(Ordering::SeqCst), 1);
    let applied_b = load(&runtime).expect("b applied");
    assert_eq!(applied_b.nonce, b.nonce);
    assert_eq!(applied_b.state, FocusIntentState::Applied);
}

#[test]
fn action_intent_observations_confirm_supersede_and_fence() {
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let prior = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let other = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let mut intent = anchor(1_000);
    intent.pane_id = target.clone();
    intent.pre_action = vec![view(7, &prior)];
    let ttl_ms = FOCUS_ANCHOR_FRESH.as_millis() as u64;

    let unchanged = observed_snapshot(
        "rimz-test",
        &[prior.clone(), target.clone(), other.clone()],
        vec![view(7, &prior)],
    );
    assert_eq!(
        observation_outcome(&intent, &unchanged, 1_000 + ttl_ms),
        FocusObservationOutcome::Present,
    );
    assert_eq!(
        observation_outcome(&intent, &unchanged, 1_000 + ttl_ms + 1),
        FocusObservationOutcome::Fence,
    );

    let confirmed = observed_snapshot(
        "rimz-test",
        &[prior.clone(), target.clone()],
        vec![view(7, &target)],
    );
    assert_eq!(
        observation_outcome(&intent, &confirmed, 1_001),
        FocusObservationOutcome::Confirmed,
    );

    let superseded = observed_snapshot(
        "rimz-test",
        &[prior, target.clone(), other.clone()],
        vec![view(7, &other)],
    );
    assert_eq!(
        observation_outcome(&intent, &superseded, 1_001),
        FocusObservationOutcome::Superseded,
    );

    intent.state = FocusIntentState::Requested;
    intent.applied_at_ms = None;
    assert_eq!(
        observation_outcome(&intent, &confirmed, 1_001),
        FocusObservationOutcome::Present,
    );
    assert_eq!(
        observation_outcome(&intent, &confirmed, 1_000 + ttl_ms + 1),
        FocusObservationOutcome::Invalidated,
    );
}

#[test]
fn action_intent_invalidates_on_scope_or_liveness_change() {
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let prior = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let mut intent = anchor(1_000);
    intent.pane_id = target.clone();
    intent.pre_action = vec![view(7, &prior)];

    for snapshot in [
        observed_snapshot(
            "replacement",
            std::slice::from_ref(&target),
            vec![view(7, &target)],
        ),
        observed_snapshot(
            "rimz-test",
            std::slice::from_ref(&prior),
            vec![view(7, &prior)],
        ),
        observed_snapshot("rimz-test", &[prior.clone(), target.clone()], Vec::new()),
        observed_snapshot(
            "rimz-test",
            &[prior, target.clone()],
            vec![view(8, &target)],
        ),
    ] {
        assert_eq!(
            observation_outcome(&intent, &snapshot, 1_001),
            FocusObservationOutcome::Invalidated,
        );
    }
}

#[test]
fn requested_child_intent_survives_until_its_binding_closes() {
    let parent = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let child = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let mut snapshot = observed_snapshot(
        "rimz-test",
        std::slice::from_ref(&parent),
        vec![view(7, &parent)],
    );
    let row = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0];
    row.card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::default());
    row.as_agent_mut().unwrap().sub_agents.push(
        serde_json::from_value(serde_json::json!({
            "id": "child", "kind": "claude", "name": "explorer", "status": "running",
            "last_activity": snapshot.now, "pane": child,
        }))
        .unwrap(),
    );
    let mut intent = anchor(1_000);
    intent.pane_id = child;
    intent.state = FocusIntentState::Requested;
    intent.applied_at_ms = None;
    intent.pre_action = vec![view(7, &parent)];
    assert_eq!(
        observation_outcome(&intent, &snapshot, 1_001),
        FocusObservationOutcome::Present
    );
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap()
    .sub_agents[0]
        .pane = None;
    assert_eq!(
        observation_outcome(&intent, &snapshot, 1_001),
        FocusObservationOutcome::Invalidated
    );
}

#[test]
fn sidebar_and_non_row_working_panes_stay_present_until_confirmed() {
    let agent = PaneId::from_parts(MuxName::Tmux, "%6");
    let sidebar = PaneId::from_parts(MuxName::Tmux, "%7");
    let daemon = PaneId::from_parts(MuxName::Tmux, "%4");
    let mut snapshot = observed_snapshot(
        "rimz-test",
        std::slice::from_ref(&agent),
        vec![view(7, &agent)],
    );
    snapshot.own_view = Some(crate::store::snapshot::SidebarOwnView {
        sibling_count: 2,
        working_pane_ids: vec![agent.clone(), daemon.clone()],
        own_view_is_daemon: false,
    });
    let observed = FocusObservation::from_snapshot(&snapshot, Some(&sidebar));

    for target in [&sidebar, &daemon] {
        let mut requested = anchor(1_000);
        requested.pane_id = target.clone();
        requested.state = FocusIntentState::Requested;
        requested.applied_at_ms = None;
        requested.pre_action = vec![view(7, &agent)];
        assert_eq!(
            observation_outcome_from(&requested, &observed, false, 1_010),
            FocusObservationOutcome::Present,
            "requested focus to {target} must stay Present"
        );

        let mut applied = requested.clone();
        applied.state = FocusIntentState::Applied;
        applied.applied_at_ms = Some(1_005);
        assert_eq!(
            observation_outcome_from(&applied, &observed, false, 1_010),
            FocusObservationOutcome::Present,
            "applied focus to {target} must stay Present before client view catches up"
        );

        let mut confirmed_obs = observed.clone();
        confirmed_obs.client_views = vec![view(7, target)];
        assert_eq!(
            observation_outcome_from(&applied, &confirmed_obs, false, 1_010),
            FocusObservationOutcome::Confirmed,
            "applied focus to {target} must confirm once client view lands"
        );
    }

    // Before the first mux frame is observed (`pane_session_name: None`), a fresh
    // `Requested` anchor must stay `Present` rather than falsely invalidating.
    let unseeded = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        WorkspaceId::parse("ws_0123456789abcdef01234567").expect("workspace"),
        Vec::new(),
        Timestamp::now(),
    );
    let unseeded_obs = FocusObservation::from_snapshot(&unseeded, Some(&sidebar));
    let mut requested = anchor(1_000);
    requested.pane_id = sidebar;
    requested.state = FocusIntentState::Requested;
    requested.applied_at_ms = None;
    assert_eq!(
        observation_outcome_from(&requested, &unseeded_obs, false, 1_010),
        FocusObservationOutcome::Present,
    );
    assert_eq!(
        observation_outcome_from(
            &requested,
            &unseeded_obs,
            false,
            1_000 + FOCUS_ANCHOR_FRESH.as_millis() as u64 + 1,
        ),
        FocusObservationOutcome::Invalidated,
    );
}

#[test]
fn completed_dispatch_succeeds_when_anchor_cleared_without_replacement() {
    let (_dir, runtime) = runtime();
    let mut current = anchor(1_000);
    current.state = FocusIntentState::Requested;
    current.applied_at_ms = None;
    store(&runtime, &current).expect("store current");

    let cleared_result = dispatch_action_with_focus(
        &runtime,
        current.nonce,
        FocusDispatchRetries::default(),
        || true,
        || {
            assert!(clear_matching(&runtime, current.nonce));
            Ok(())
        },
    );
    assert!(
        matches!(cleared_result, Ok(true)),
        "completed focus cleared without a newer replacement must succeed: {cleared_result:?}"
    );
    assert_eq!(
        load(&runtime),
        None,
        "completed focus must not resurrect a retired anchor"
    );

    store(&runtime, &current).expect("store current again");
    let lease_lost = dispatch_action_with_focus(
        &runtime,
        current.nonce,
        FocusDispatchRetries::default(),
        {
            let calls = AtomicUsize::new(0);
            move || calls.fetch_add(1, Ordering::SeqCst) == 0
        },
        || {
            assert!(clear_matching(&runtime, current.nonce));
            Ok(())
        },
    );
    assert!(
        matches!(lease_lost, Ok(false)),
        "completed focus whose in-process lease was superseded must return Ok(false): {lease_lost:?}"
    );
}

#[test]
fn repair_request_waits_for_in_flight_dispatch_and_sees_moved_focus() {
    let (_dir, runtime) = runtime();
    let stranded = PaneId::from_parts(MuxName::Zellij, "terminal_0");
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let sibling = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let expected = vec![view(1, &stranded)];

    let mut user_anchor = anchor(1_000);
    user_anchor.pane_id = target.clone();
    user_anchor.state = FocusIntentState::Requested;
    user_anchor.applied_at_ms = None;
    user_anchor.pre_action = expected.clone();
    store(&runtime, &user_anchor).expect("store user anchor");

    let live_pane = std::sync::Mutex::new(stranded.clone());
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (repair_started_tx, repair_started_rx) = std::sync::mpsc::channel();

    let (dispatch_result, repair_result) = std::thread::scope(|scope| {
        let rt = &runtime;
        let live_ref = &live_pane;
        let target_ref = &target;
        let dispatch_handle = scope.spawn(move || {
            dispatch_action_with_focus(
                rt,
                user_anchor.nonce,
                FocusDispatchRetries::default(),
                || true,
                || {
                    entered_tx.send(()).unwrap();
                    repair_started_rx
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                    // Give the repair thread time to attempt its sample if unserialized.
                    std::thread::sleep(Duration::from_millis(50));
                    *live_ref.lock().unwrap() = target_ref.clone();
                    Ok(())
                },
            )
        });

        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let expected_ref = &expected;
        let repair_handle = scope.spawn(move || {
            repair_started_tx.send(()).unwrap();
            request_action_with_client_sample(
                rt,
                "rimz-test",
                FocusActionRequest {
                    pane_id: sibling,
                    source_pane: None,
                    origin: FocusOrigin::AutomaticRepair,
                    input_at_ms: None,
                    repair_generation: Some(1),
                    expected_pre_action: Some(expected_ref),
                    placement: None,
                    order: None,
                },
                || Ok(vec![view(1, &live_ref.lock().unwrap())]),
                || 1_500,
            )
        });

        (
            dispatch_handle.join().unwrap(),
            repair_handle.join().unwrap(),
        )
    });

    assert!(
        matches!(dispatch_result, Ok(true)),
        "user dispatch must not be superseded by a repair sampling during focus(): {dispatch_result:?}"
    );
    assert!(
        matches!(
            repair_result,
            Err(FocusActionError::PreObservationChanged { ref observed })
                if observed == &vec![view(1, &target)]
        ),
        "repair sample must wait for in-flight focus() and observe the moved client: {repair_result:?}"
    );
    let stored = load(&runtime).expect("user anchor remains applied");
    assert_eq!(stored.nonce, user_anchor.nonce);
    assert_eq!(stored.state, FocusIntentState::Applied);
}

#[test]
fn slower_request_cannot_overwrite_newer_focus_request_and_superseded_landed_dispatch_persists_applied()
 {
    let (_dir, runtime) = runtime();
    let pane_a = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let pane_b = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let (a_in_sample_tx, a_in_sample_rx) = std::sync::mpsc::channel();
    let (b_started_tx, b_started_rx) = std::sync::mpsc::channel();

    let (nonce_a, nonce_b) = std::thread::scope(|scope| {
        let rt = &runtime;
        let pane_a_clone = pane_a.clone();
        let t_a = scope.spawn(move || {
            request_action_with_client_sample(
                rt,
                "rimz-test",
                FocusActionRequest {
                    pane_id: pane_a_clone,
                    source_pane: None,
                    origin: FocusOrigin::User,
                    input_at_ms: None,
                    repair_generation: None,
                    expected_pre_action: None,
                    placement: None,
                    order: None,
                },
                || {
                    a_in_sample_tx.send(()).unwrap();
                    b_started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    std::thread::sleep(Duration::from_millis(50));
                    Ok(Vec::new())
                },
                || 1_000,
            )
            .expect("request A")
        });

        a_in_sample_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let pane_b_clone = pane_b.clone();
        let t_b = scope.spawn(move || {
            b_started_tx.send(()).unwrap();
            request_action_with_client_sample(
                rt,
                "rimz-test",
                FocusActionRequest {
                    pane_id: pane_b_clone,
                    source_pane: None,
                    origin: FocusOrigin::User,
                    input_at_ms: None,
                    repair_generation: None,
                    expected_pre_action: None,
                    placement: None,
                    order: None,
                },
                || Ok(Vec::new()),
                || 2_000,
            )
            .expect("request B")
        });

        (t_a.join().unwrap(), t_b.join().unwrap())
    });

    let winner = load(&runtime).expect("stored anchor");
    assert_ne!(nonce_a, nonce_b);
    assert_eq!(
        winner.nonce, nonce_b,
        "older stalled request A must not overwrite newer request B"
    );
    assert_eq!(winner.pane_id, pane_b);

    // A9: if focus() already landed in the mux and no newer anchor replaced `nonce`,
    // losing the in-process lease before returning must still persist `Applied` on disk.
    let mut landed = anchor(3_000);
    landed.state = FocusIntentState::Requested;
    landed.applied_at_ms = None;
    store(&runtime, &landed).expect("store landed");
    let calls = AtomicUsize::new(0);
    let result = dispatch_action_with_focus(
        &runtime,
        landed.nonce,
        FocusDispatchRetries::default(),
        || calls.fetch_add(1, Ordering::SeqCst) == 0,
        || Ok(()),
    );
    assert!(
        matches!(result, Ok(false)),
        "superseded lease still returns Ok(false): {result:?}"
    );
    let persisted = load(&runtime).expect("landed anchor remains on disk");
    assert_eq!(persisted.nonce, landed.nonce);
    assert_eq!(
        persisted.state,
        FocusIntentState::Applied,
        "landed mux focus must not stay Requested on disk"
    );
    assert!(persisted.applied_at_ms.is_some());
}

#[test]
fn v4_round_trip_preserves_source_pane_and_defaults_none_when_absent() {
    let (_dir, runtime) = runtime();
    let mut unrouted = anchor(1_000);
    unrouted.source_pane = None;
    store(&runtime, &unrouted).expect("store unrouted");
    let raw: serde_json::Value =
        serde_json::from_slice(&fs::read(runtime.focus_anchor_path()).unwrap()).unwrap();
    assert!(
        raw.get("source_pane").is_none(),
        "absent source_pane must be omitted on disk: {raw}"
    );
    assert_eq!(load(&runtime), Some(unrouted.clone()));

    let mut source_routed = anchor(1_000);
    source_routed.source_pane = Some(PaneId::from_parts(MuxName::Zellij, "terminal_0"));
    store(&runtime, &source_routed).expect("store source_routed");
    assert_eq!(load(&runtime), Some(source_routed));

    // Legacy v4 files without `source_pane` load as None.
    let mut legacy = serde_json::to_value(FocusAnchorFile {
        v: FOCUS_ANCHOR_VERSION.to_owned(),
        anchor: unrouted,
    })
    .unwrap();
    legacy.as_object_mut().unwrap().remove("source_pane");
    atomic::write_temp_then_rename_cache(&runtime.focus_anchor_path(), &legacy).unwrap();
    let loaded = load(&runtime).expect("legacy v4 loads");
    assert!(loaded.source_pane.is_none());
}

#[test]
fn request_action_records_source_pane_only_on_zellij_plugin_route() {
    let (_dir, runtime) = runtime();
    let sidebar = PaneId::from_parts(MuxName::Zellij, "terminal_0");
    let work = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let clients = vec![view(3, &work), view(2, &work)];

    // Plugin route (Zellij + source_pane): records source_pane even when cached pre_action
    // has no client on the sidebar yet.
    request_action_with_client_sample(
        &runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id: target.clone(),
            source_pane: Some(&sidebar),
            origin: FocusOrigin::User,
            input_at_ms: None,
            repair_generation: None,
            expected_pre_action: None,
            placement: None,
            order: None,
        },
        || Ok(clients.clone()),
        || 1_000,
    )
    .expect("zellij plugin request");
    assert_eq!(load(&runtime).unwrap().source_pane, Some(sidebar));

    // CLI route (Zellij + source_pane: None): leaves source_pane None.
    request_action_with_client_sample(
        &runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id: target,
            source_pane: None,
            origin: FocusOrigin::User,
            input_at_ms: None,
            repair_generation: None,
            expected_pre_action: None,
            placement: None,
            order: None,
        },
        || Ok(clients),
        || 2_000,
    )
    .expect("zellij cli request");
    assert!(load(&runtime).unwrap().source_pane.is_none());

    // Tmux with source_pane: leaves source_pane None (tmux has no source-routed plugin route).
    let tmux_sidebar = PaneId::from_parts(MuxName::Tmux, "%0");
    let tmux_target = PaneId::from_parts(MuxName::Tmux, "%2");
    let tmux_clients = vec![ClientPaneView {
        client_id: crate::ids::MuxClientId::Tmux("client-a".into()),
        pane_id: tmux_sidebar.clone(),
    }];
    request_action_with_client_sample(
        &runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id: tmux_target,
            source_pane: Some(&tmux_sidebar),
            origin: FocusOrigin::User,
            input_at_ms: None,
            repair_generation: None,
            expected_pre_action: None,
            placement: None,
            order: None,
        },
        || Ok(tmux_clients),
        || 3_000,
    )
    .expect("tmux request");
    assert!(load(&runtime).unwrap().source_pane.is_none());
}

#[test]
fn source_routed_anchor_judges_relative_to_source_and_target() {
    let sidebar = PaneId::from_parts(MuxName::Zellij, "terminal_0");
    let work = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let other = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let live = [sidebar.clone(), work.clone(), target.clone(), other.clone()];
    let ttl_ms = FOCUS_ANCHOR_FRESH.as_millis() as u64;

    let mut intent = anchor(1_000);
    intent.pane_id = target.clone();
    intent.applied_at_ms = Some(1_100);
    intent.pre_action = vec![view(1, &sidebar), view(2, &work)];
    intent.source_pane = Some(sidebar.clone());

    let snap = |views: Vec<ClientPaneView>, obs_ms: Option<u64>| {
        let mut s = observed_snapshot("rimz-test", &live, views);
        s.panes_observed_at_ms = obs_ms;
        s
    };

    // Two-client room where only the clicker moves confirms once post-dispatch arrives.
    assert_eq!(
        observation_outcome(
            &intent,
            &snap(vec![view(1, &target), view(2, &work)], Some(1_100)),
            1_150,
        ),
        FocusObservationOutcome::Confirmed,
    );

    // Unrelated client joining or leaving neither invalidates nor blocks confirmation.
    assert_eq!(
        observation_outcome(
            &intent,
            &snap(
                vec![view(1, &sidebar), view(2, &work), view(3, &other)],
                Some(1_200),
            ),
            1_250,
        ),
        FocusObservationOutcome::Present,
    );
    assert_eq!(
        observation_outcome(
            &intent,
            &snap(
                vec![view(1, &target), view(2, &work), view(3, &other)],
                Some(1_200),
            ),
            1_250,
        ),
        FocusObservationOutcome::Confirmed,
    );
    assert_eq!(
        observation_outcome(&intent, &snap(vec![view(1, &sidebar)], Some(1_200)), 1_250),
        FocusObservationOutcome::Present,
    );
    assert_eq!(
        observation_outcome(&intent, &snap(vec![view(1, &target)], Some(1_200)), 1_250),
        FocusObservationOutcome::Confirmed,
    );

    // Bystander moving while clicker stays on source does not supersede; clicker moving elsewhere
    // does.
    assert_eq!(
        observation_outcome(
            &intent,
            &snap(vec![view(1, &sidebar), view(2, &other)], Some(1_200)),
            1_250,
        ),
        FocusObservationOutcome::Present,
    );
    assert_eq!(
        observation_outcome(
            &intent,
            &snap(vec![view(1, &other), view(2, &work)], Some(1_200)),
            1_250,
        ),
        FocusObservationOutcome::Superseded,
    );

    // Clicker detaching (while nobody is on source or target) invalidates.
    assert_eq!(
        observation_outcome(&intent, &snap(vec![view(2, &work)], Some(1_200)), 1_250),
        FocusObservationOutcome::Invalidated,
    );

    // Pre-dispatch observation (older than applied_at_ms) never falsely supersedes or confirms.
    assert_eq!(
        observation_outcome(
            &intent,
            &snap(vec![view(1, &other), view(2, &work)], Some(999)),
            1_250,
        ),
        FocusObservationOutcome::Present,
    );
    assert_eq!(
        observation_outcome(
            &intent,
            &snap(vec![view(1, &target), view(2, &work)], Some(1_050)),
            1_250,
        ),
        FocusObservationOutcome::Present,
    );

    // At the bound: post-dispatch off-target fails with OffTarget.
    let at_bound = 1_100 + ttl_ms + 1;
    assert_eq!(
        observation_outcome(
            &intent,
            &snap(vec![view(1, &sidebar), view(2, &work)], Some(1_100)),
            at_bound,
        ),
        FocusObservationOutcome::Failed(FocusFailureReason::OffTarget),
    );

    // At the bound on the plugin route: unknown presence, pre-request, or pre-dispatch-only
    // observations fail with NoObservation.
    let mut unknown = snap(Vec::new(), Some(1_500));
    unknown.presence = None;
    assert_eq!(
        observation_outcome(&intent, &unknown, at_bound),
        FocusObservationOutcome::Failed(FocusFailureReason::NoObservation),
    );
    assert_eq!(
        observation_outcome(
            &intent,
            &snap(vec![view(1, &sidebar), view(2, &work)], Some(999)),
            at_bound,
        ),
        FocusObservationOutcome::Failed(FocusFailureReason::NoObservation),
    );
    assert_eq!(
        observation_outcome(
            &intent,
            &snap(vec![view(1, &sidebar), view(2, &work)], Some(1_050)),
            at_bound,
        ),
        FocusObservationOutcome::Failed(FocusFailureReason::NoObservation),
    );
}

#[test]
fn sourceless_anchor_fails_on_post_dispatch_off_target_and_fences_without_observation() {
    let prior = PaneId::from_parts(MuxName::Tmux, "%1");
    let target = PaneId::from_parts(MuxName::Tmux, "%2");
    let other = PaneId::from_parts(MuxName::Tmux, "%3");
    let live = [prior.clone(), target.clone(), other.clone()];
    let c1 = |pane: &PaneId| ClientPaneView {
        client_id: crate::ids::MuxClientId::Tmux("c1".into()),
        pane_id: pane.clone(),
    };
    let c2 = |pane: &PaneId| ClientPaneView {
        client_id: crate::ids::MuxClientId::Tmux("c2".into()),
        pane_id: pane.clone(),
    };
    let ttl_ms = FOCUS_ANCHOR_FRESH.as_millis() as u64;

    let mut intent = anchor(1_000);
    intent.pane_id = target.clone();
    intent.applied_at_ms = Some(1_100);
    intent.pre_action = vec![c1(&prior)];
    let at_bound = 1_100 + ttl_ms + 1;

    // Post-dispatch observation still off target fails at the bound.
    let mut post_off_target = observed_snapshot("rimz-test", &live, vec![c1(&prior)]);
    post_off_target.panes_observed_at_ms = Some(1_100);
    assert_eq!(
        observation_outcome(&intent, &post_off_target, 1_100 + ttl_ms),
        FocusObservationOutcome::Present,
    );
    assert_eq!(
        observation_outcome(&intent, &post_off_target, at_bound),
        FocusObservationOutcome::Failed(FocusFailureReason::OffTarget),
    );

    // Unknown presence keeps Fence.
    let mut unknown = observed_snapshot("rimz-test", &live, Vec::new());
    unknown.presence = None;
    unknown.panes_observed_at_ms = Some(1_500);
    assert_eq!(
        observation_outcome(&intent, &unknown, at_bound),
        FocusObservationOutcome::Fence,
    );

    // Pre-dispatch observation keeps Fence (does not false-fail before a post-dispatch sample).
    let mut pre_dispatch = observed_snapshot("rimz-test", &live, vec![c1(&prior)]);
    pre_dispatch.panes_observed_at_ms = Some(1_050);
    assert_eq!(
        observation_outcome(&intent, &pre_dispatch, at_bound),
        FocusObservationOutcome::Fence,
    );

    // Unrelated client joining still invalidates when source_pane is absent (all-clients rule).
    let mut joined = observed_snapshot("rimz-test", &live, vec![c1(&prior), c2(&other)]);
    joined.panes_observed_at_ms = Some(1_200);
    assert_eq!(
        observation_outcome(&intent, &joined, 1_250),
        FocusObservationOutcome::Invalidated,
    );
}

#[test]
fn plugin_route_with_lagged_work_pane_cache_confirms_fails_and_supersedes() {
    let (_dir, runtime) = runtime();
    let sidebar = PaneId::from_parts(MuxName::Zellij, "terminal_0");
    let work = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let other = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let bystander_pane = PaneId::from_parts(MuxName::Zellij, "terminal_4");
    let live = [
        sidebar.clone(),
        work.clone(),
        target.clone(),
        other.clone(),
        bystander_pane.clone(),
    ];
    let ttl_ms = FOCUS_ANCHOR_FRESH.as_millis() as u64;

    let make_applied = |target_pane: &PaneId, pre: Vec<ClientPaneView>| {
        request_action_with_client_sample(
            &runtime,
            "rimz-test",
            FocusActionRequest {
                pane_id: target_pane.clone(),
                source_pane: Some(&sidebar),
                origin: FocusOrigin::User,
                input_at_ms: Some(1_000),
                repair_generation: None,
                expected_pre_action: None,
                placement: None,
                order: None,
            },
            || Ok(pre),
            || 1_000,
        )
        .expect("plugin request");
        let mut stored = load(&runtime).expect("stored anchor");
        stored.state = FocusIntentState::Applied;
        stored.applied_at_ms = Some(1_100);
        stored
    };

    let snap = |views: Vec<ClientPaneView>, obs_ms: Option<u64>| {
        let mut s = observed_snapshot("rimz-test", &live, views);
        s.panes_observed_at_ms = obs_ms;
        s
    };
    let at_bound = 1_100 + ttl_ms + 1;

    // 1a/1b/1c/1f: fresh cache still shows clicker (client 1) on work pane W.
    let single = make_applied(&target, vec![view(1, &work)]);

    // 1a: plugin hit lands client 1 on T -> Confirmed.
    assert_eq!(
        observation_outcome(&single, &snap(vec![view(1, &target)], Some(1_150)), 1_200),
        FocusObservationOutcome::Confirmed,
        "1a: plugin hit from lagged work-pane cache must confirm"
    );

    // 1b: plugin miss leaves client 1 on source sidebar S -> Present before bound,
    // Failed(OffTarget) at bound, never Superseded.
    assert_eq!(
        observation_outcome(&single, &snap(vec![view(1, &sidebar)], Some(1_150)), 1_200),
        FocusObservationOutcome::Present,
        "1b: click landing on source sidebar must stay Present before bound"
    );
    assert_eq!(
        observation_outcome(
            &single,
            &snap(vec![view(1, &sidebar)], Some(1_150)),
            at_bound
        ),
        FocusObservationOutcome::Failed(FocusFailureReason::OffTarget),
        "1b: missed plugin click leaving client on source sidebar must fail OffTarget at bound"
    );

    // 1c: dead/absent plugin with no post-dispatch sample -> Failed(NoObservation) at bound.
    let mut dead = snap(Vec::new(), Some(1_500));
    dead.presence = None;
    assert_eq!(
        observation_outcome(&single, &dead, at_bound),
        FocusObservationOutcome::Failed(FocusFailureReason::NoObservation),
        "1c: unknown presence on plugin route must fail NoObservation at bound"
    );
    assert_eq!(
        observation_outcome(&single, &snap(vec![view(1, &work)], Some(1_050)), at_bound),
        FocusObservationOutcome::Failed(FocusFailureReason::NoObservation),
        "1c: pre-dispatch-only sample on plugin route must fail NoObservation at bound"
    );

    // 1f: clicker moves to a third pane X != S, T within the bound -> Superseded.
    assert_eq!(
        observation_outcome(&single, &snap(vec![view(1, &other)], Some(1_150)), 1_200),
        FocusObservationOutcome::Superseded,
        "1f: move to pane other than source and target must supersede"
    );

    // 1d: two clients on different panes in lagged cache; clicker lands on T while bystander stays.
    let two_clients = make_applied(&target, vec![view(1, &work), view(2, &bystander_pane)]);
    assert_eq!(
        observation_outcome(
            &two_clients,
            &snap(
                vec![view(1, &target), view(2, &bystander_pane)],
                Some(1_150)
            ),
            1_200,
        ),
        FocusObservationOutcome::Confirmed,
        "1d: two-client clicker landing on target must confirm regardless of bystander"
    );

    // 1e: click on card of pane clicker last worked in (T == W), single and two-client ->
    // Confirmed.
    let self_single = make_applied(&work, vec![view(1, &work)]);
    assert_eq!(
        observation_outcome(
            &self_single,
            &snap(vec![view(1, &work)], Some(1_150)),
            1_200
        ),
        FocusObservationOutcome::Confirmed,
        "1e: clicking card for work pane clicker already came from must confirm (single client)"
    );
    let self_two = make_applied(&work, vec![view(1, &work), view(2, &bystander_pane)]);
    assert_eq!(
        observation_outcome(
            &self_two,
            &snap(vec![view(1, &work), view(2, &bystander_pane)], Some(1_150)),
            1_200,
        ),
        FocusObservationOutcome::Confirmed,
        "1e: clicking card for work pane clicker already came from must confirm (two clients)"
    );
}

#[test]
fn dispatch_action_stamps_applied_at_dispatch_start_for_in_flight_publish() {
    let (_dir, runtime) = runtime();
    let sidebar = PaneId::from_parts(MuxName::Zellij, "terminal_0");
    let work = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let live = [sidebar.clone(), work.clone(), target.clone()];
    let ttl_ms = FOCUS_ANCHOR_FRESH.as_millis() as u64;

    let nonce = request_action_with_client_sample(
        &runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id: target.clone(),
            source_pane: Some(&sidebar),
            origin: FocusOrigin::User,
            input_at_ms: Some(crate::utils::time::unix_now_ms()),
            repair_generation: None,
            expected_pre_action: None,
            placement: None,
            order: None,
        },
        || Ok(vec![view(1, &work)]),
        crate::utils::time::unix_now_ms,
    )
    .expect("request");

    let mut published_at_ms = 0u64;
    let dispatched = dispatch_action_with_focus(
        &runtime,
        nonce,
        FocusDispatchRetries::default(),
        || true,
        || {
            std::thread::sleep(Duration::from_millis(5));
            published_at_ms = crate::utils::time::unix_now_ms();
            std::thread::sleep(Duration::from_millis(5));
            Ok(())
        },
    )
    .expect("dispatch");
    assert!(dispatched);

    let stored = load(&runtime).expect("applied anchor");
    let applied_at_ms = stored.applied_at_ms.expect("applied_at_ms");
    assert!(
        applied_at_ms <= published_at_ms,
        "applied_at_ms ({applied_at_ms}) must be stamped at dispatch start, at or before in-flight publish ({published_at_ms})"
    );

    let mut hit = observed_snapshot("rimz-test", &live, vec![view(1, &target)]);
    hit.panes_observed_at_ms = Some(published_at_ms);
    assert_eq!(
        observation_outcome(&stored, &hit, published_at_ms + 10),
        FocusObservationOutcome::Confirmed,
        "in-flight post-focus sample on target must confirm"
    );

    let mut miss = observed_snapshot("rimz-test", &live, vec![view(1, &sidebar)]);
    miss.panes_observed_at_ms = Some(published_at_ms);
    assert_eq!(
        observation_outcome(&stored, &miss, applied_at_ms + ttl_ms + 1),
        FocusObservationOutcome::Failed(FocusFailureReason::OffTarget),
        "in-flight post-focus miss sample must fail OffTarget, not NoObservation"
    );
}

#[test]
fn zellij_source_routed_repair_fences_only_on_source_pane_clients() {
    let (_dir, runtime) = runtime();
    let sidebar = PaneId::from_parts(MuxName::Zellij, "terminal_0");
    let sibling = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let bystander_before = PaneId::from_parts(MuxName::Zellij, "terminal_8");
    let bystander_after = PaneId::from_parts(MuxName::Zellij, "terminal_9");

    // Bystander (client 2) moved to another pane while stranded client 1 stayed on sidebar:
    // source-routed repair must proceed without PreObservationChanged.
    let expected = vec![view(1, &sidebar)];
    let nonce = request_action_with_client_sample(
        &runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id: sibling.clone(),
            source_pane: Some(&sidebar),
            origin: FocusOrigin::AutomaticRepair,
            input_at_ms: None,
            repair_generation: Some(1),
            expected_pre_action: Some(&expected),
            placement: None,
            order: None,
        },
        || Ok(vec![view(1, &sidebar), view(2, &bystander_after)]),
        || 1_000,
    )
    .expect("bystander move must not fail source-pane fence");
    let stored = load(&runtime).expect("repair anchor stored");
    assert_eq!(stored.nonce, nonce);
    assert_eq!(
        stored.pre_action,
        vec![view(1, &sidebar), view(2, &bystander_after)],
        "anchor still records the full session pre_action snapshot"
    );

    // Stranded client 1 left sidebar: source-pane fence must refuse.
    let refused = request_action_with_client_sample(
        &runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id: sibling,
            source_pane: Some(&sidebar),
            origin: FocusOrigin::AutomaticRepair,
            input_at_ms: None,
            repair_generation: Some(2),
            expected_pre_action: Some(&expected),
            placement: None,
            order: None,
        },
        || Ok(vec![view(1, &bystander_before), view(2, &bystander_after)]),
        || 2_000,
    );
    assert!(
        matches!(refused, Err(FocusActionError::PreObservationChanged { .. })),
        "stranded client leaving source sidebar must fail the source-pane fence: {refused:?}"
    );
}
