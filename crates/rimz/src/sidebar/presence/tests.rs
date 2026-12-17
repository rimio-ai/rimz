use super::*;
use crate::ids::MuxName;

fn writer(plugin_id: u32, loaded_at_ms: u64) -> TopologyWriter {
    TopologyWriter {
        plugin_id,
        client_id: None,
        loaded_at_ms,
        build: None,
        config: None,
    }
}

fn identified_writer(
    plugin_id: u32,
    loaded_at_ms: u64,
    build: &str,
    config: &str,
) -> TopologyWriter {
    TopologyWriter {
        plugin_id,
        client_id: None,
        loaded_at_ms,
        build: Some(build.to_owned()),
        config: Some(config.to_owned()),
    }
}

fn desired() -> PresenceDesired {
    PresenceDesired {
        build: "desired-build".to_owned(),
        config: "desired-config".to_owned(),
        recorded_at_ms: 1,
    }
}

fn topology(produced_at_ms: u64, writer: Option<TopologyWriter>) -> PaneTopologyCache {
    PaneTopologyCache {
        session_name: "rimz-test".to_owned(),
        produced_at_ms,
        writer,
        focused_pane: None,
        clients_withheld: false,
        clients: None,
        panes: Vec::new(),
    }
}

fn topology_pane(
    id: u64,
    tab_position: u64,
    title: &str,
) -> crate::mux::zellij::pane_topology::PaneTopologyPane {
    crate::mux::zellij::pane_topology::PaneTopologyPane {
        id,
        is_plugin: false,
        is_fullscreen: false,
        is_held: false,
        exited: false,
        is_suppressed: false,
        is_floating: false,
        tab_position,
        tab_viewed: false,
        stable_tab_id: None,
        tab_name: None,
        pane_columns: None,
        pane_x: None,
        title: Some(title.to_owned()),
        pane_command: None,
        pane_cwd: None,
        pane_pid: None,
        terminal_command: None,
    }
}

fn with_geometry(
    mut pane: crate::mux::zellij::pane_topology::PaneTopologyPane,
    x: u64,
    cols: u64,
) -> crate::mux::zellij::pane_topology::PaneTopologyPane {
    pane.pane_x = Some(x);
    pane.pane_columns = Some(cols);
    pane
}

fn wake(reason: ZellijWakeReason) -> ZellijWake {
    ZellijWake {
        reason,
        session_name: Some("rimz-test".to_owned()),
        pane_id: None,
        active_tab: None,
        focus_generation: None,
        focus_clients: Vec::new(),
        topology: None,
        telemetry: None,
    }
}

fn observed_at_ms(wake: &ZellijWake) -> Option<u64> {
    wake.topology.as_ref().map(|cache| cache.produced_at_ms)
}

fn zellij_pane(raw: &str) -> PaneId {
    PaneId::from_parts(MuxName::Zellij, raw)
}

fn paths() -> (tempfile::TempDir, StatePaths, RuntimePaths) {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = crate::WorkspaceId::from_project_root(dir.path());
    let state = StatePaths::under(workspace.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace, dir.path()).expect("runtime paths");
    state.ensure_dirs().expect("state dirs");
    runtime.ensure_dirs().expect("runtime dirs");
    (dir, state, runtime)
}

#[test]
fn input_wakes_ignore_topology_authority_and_keep_the_newest_clock() {
    let (_dir, state, runtime) = paths();
    let _held = crate::disk::lock::WorkspaceLock::acquire(&runtime.topology_writer_lock()).unwrap();
    let mut observations = Vec::new();
    for stamp in [1_000, 900, 1_100] {
        let mut incoming = wake(ZellijWakeReason::Input {
            client_id: 7,
            last_input_ms: stamp,
        });
        incoming.topology = Some(topology(unix_now_ms(), Some(writer(2, 200))));
        let result = ingest_zellij_wake(&state, &runtime, &incoming);
        let stamp = std::fs::read(runtime.zellij_client_input_paths("rimz-test", 7).0)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|record| record["last_input_ms"].as_u64());
        observations.push((matches!(result, Ok(ZellijWakeOutcome::Accepted { ref events, panes_observed_at_ms: None }) if events.is_empty()), stamp));
    }
    assert_eq!(
        observations,
        [
            (true, Some(1_000)),
            (true, Some(1_000)),
            (true, Some(1_100))
        ]
    );
    assert!(!crate::sidebar::cache::presence_stamp_path(&runtime).exists());
    assert!(read_pane_topology_cache(&runtime, "rimz-test").is_none());
}

#[test]
fn mode_wakes_ignore_topology_and_emit_no_sidebar_event() {
    let (_dir, state, runtime) = paths();
    let _held = crate::disk::lock::WorkspaceLock::acquire(&runtime.topology_writer_lock()).unwrap();
    let incoming = wake(ZellijWakeReason::Mode {
        client_id: 7,
        mode: "tmux".into(),
        at_ms: 1234,
    });
    let result = ingest_zellij_wake(&state, &runtime, &incoming);
    let bytes =
        std::fs::read(runtime.zellij_client_mode_paths("rimz-test", 7).0).unwrap_or_default();
    let record: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    assert_eq!(record["mode"], "tmux");
    assert!(
        matches!(result, Ok(ZellijWakeOutcome::Accepted { ref events, panes_observed_at_ms: None }) if events.is_empty())
    );
}

fn boundary_topology(produced_at_ms: u64) -> PaneTopologyCache {
    let mut cache = topology(produced_at_ms, Some(writer(1, 100)));
    cache.panes = vec![
        with_geometry(topology_pane(1, 1, SIDEBAR_CHROME_TITLE), 0, 55),
        with_geometry(topology_pane(2, 1, "architect"), 55, 79),
        with_geometry(topology_pane(3, 1, "work"), 134, 79),
    ];
    cache
}

fn focus_topology() -> PaneTopologyCache {
    let mut cache = topology(unix_now_ms(), Some(writer(1, 100)));
    cache.panes = vec![topology_pane(1, 1, "work"), topology_pane(2, 1, "work")];
    cache.clients = Some(crate::mux::zellij::pane_topology::TopologyClients {
        human_clients: None,
        viewed_panes: None,
        views: vec![crate::mux::zellij::pane_topology::TopologyClientView {
            client_id: 1,
            pane_id: ZellijPaneId::Terminal(1),
        }],
    });
    cache
}

fn clientless_roster_wake(state: &StatePaths, runtime: &RuntimePaths) -> ZellijWake {
    let mut announced = wake(ZellijWakeReason::Announced);
    announced.topology = Some(focus_topology());
    ingest_zellij_wake(state, runtime, &announced).unwrap();
    let cache = announced.topology.as_mut().unwrap();
    cache.produced_at_ms += 1;
    cache.clients = None;
    cache.panes.push(topology_pane(3, 2, "work"));
    announced
}

#[test]
fn clientless_roster_wake_emits_no_focus_transition_or_cached_sample() {
    let (_dir, state, runtime) = paths();
    let announced = clientless_roster_wake(&state, &runtime);

    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &announced).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: vec![SidebarEvent::PaneOpened {
                pane_id: zellij_pane("terminal_3"),
                command: None,
            }],
            panes_observed_at_ms: observed_at_ms(&announced),
        },
    );
    let cached = read_pane_topology_cache(&runtime, "rimz-test").unwrap();
    assert_eq!(cached.clients, None);
    assert_eq!(cached.focused_pane, None);
    assert_eq!(cached.projected_session_focus(), None);
}

#[test]
fn observed_same_focus_after_clientless_roster_emits_no_focus_transition() {
    let (_dir, state, runtime) = paths();
    let mut announced = clientless_roster_wake(&state, &runtime);
    assert!(!focus_observation_path(&runtime).exists());
    ingest_zellij_wake(&state, &runtime, &announced).unwrap();
    let saved = std::fs::read(focus_observation_path(&runtime)).unwrap();
    ingest_zellij_wake(&state, &runtime, &announced).unwrap();
    assert_eq!(
        std::fs::read(focus_observation_path(&runtime)).unwrap(),
        saved
    );
    announced.topology.as_mut().unwrap().clients = focus_topology().clients;
    announced.topology.as_mut().unwrap().produced_at_ms += 1;

    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &announced).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: vec![SidebarEvent::PanesChanged],
            panes_observed_at_ms: observed_at_ms(&announced),
        },
    );
    assert_eq!(
        std::fs::read(focus_observation_path(&runtime)).unwrap(),
        saved
    );
}

#[test]
fn clientless_first_wakes_and_writer_change_do_not_restore_foreign_focus() {
    let (_dir, state, runtime) = paths();
    let mut announced = wake(ZellijWakeReason::Announced);
    let mut cache = focus_topology();
    cache.clients = None;
    announced.topology = Some(cache);
    for _ in 0..2 {
        assert_eq!(
            ingest_zellij_wake(&state, &runtime, &announced).unwrap(),
            ZellijWakeOutcome::Accepted {
                events: vec![SidebarEvent::PanesChanged],
                panes_observed_at_ms: observed_at_ms(&announced),
            },
        );
    }
    let mut announced = clientless_roster_wake(&state, &runtime);
    ingest_zellij_wake(&state, &runtime, &announced).unwrap();
    announced.topology.as_mut().unwrap().writer = Some(writer(2, 200));
    ingest_zellij_wake(&state, &runtime, &announced).unwrap();
    announced.topology.as_mut().unwrap().clients = focus_topology().clients;
    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &announced).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: vec![SidebarEvent::FocusChanged {
                focused: vec![zellij_pane("terminal_1")],
                unfocused: Vec::new(),
            }],
            panes_observed_at_ms: observed_at_ms(&announced),
        },
    );
}

#[test]
fn observed_changed_focus_after_clientless_roster_names_last_observed_prior() {
    let (_dir, state, runtime) = paths();
    let mut announced = clientless_roster_wake(&state, &runtime);
    ingest_zellij_wake(&state, &runtime, &announced).unwrap();
    let mut clients = focus_topology().clients.unwrap();
    clients.views[0].pane_id = ZellijPaneId::Terminal(2);
    announced.topology.as_mut().unwrap().clients = Some(clients);

    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &announced).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: vec![SidebarEvent::FocusChanged {
                focused: vec![zellij_pane("terminal_2")],
                unfocused: vec![zellij_pane("terminal_1")],
            }],
            panes_observed_at_ms: observed_at_ms(&announced),
        },
    );
}

#[test]
fn observed_empty_sample_after_clientless_roster_still_unfocuses() {
    for viewed in [None, Some(ZellijPaneId::Terminal(99))] {
        let (_dir, state, runtime) = paths();
        let mut announced = clientless_roster_wake(&state, &runtime);
        ingest_zellij_wake(&state, &runtime, &announced).unwrap();
        let mut clients = focus_topology().clients.unwrap();
        clients.views = viewed
            .map(
                |pane_id| crate::mux::zellij::pane_topology::TopologyClientView {
                    client_id: 1,
                    pane_id,
                },
            )
            .into_iter()
            .collect();
        announced.topology.as_mut().unwrap().clients = Some(clients);

        assert_eq!(
            ingest_zellij_wake(&state, &runtime, &announced).unwrap(),
            ZellijWakeOutcome::Accepted {
                events: vec![SidebarEvent::FocusChanged {
                    focused: Vec::new(),
                    unfocused: vec![zellij_pane("terminal_1")],
                }],
                panes_observed_at_ms: observed_at_ms(&announced),
            },
        );
    }
}

#[test]
fn zellij_boundary_move_is_emitted_only_for_stable_work_topology() {
    let (_dir, state, runtime) = paths();
    let existing = boundary_topology(unix_now_ms());
    write_pane_topology_cache(&runtime, &existing).expect("seed topology");
    let mut incoming = existing.clone();
    incoming.produced_at_ms += 1;
    incoming.panes[1].pane_columns = Some(47);
    incoming.panes[2].pane_x = Some(102);
    incoming.panes[2].pane_columns = Some(111);
    let mut announced = wake(ZellijWakeReason::Alive);
    announced.topology = Some(incoming.clone());
    let log_path = DiagSink::under(
        state.root.clone(),
        state.workspace_id.clone(),
        "rimz-test",
        None,
    )
    .log_path()
    .expect("diagnostic path");

    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &announced).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: Vec::new(),
            panes_observed_at_ms: Some(incoming.produced_at_ms),
        },
    );
    let records = std::fs::read_to_string(log_path).expect("boundary diagnostic");
    let envelope: crate::diag::record::DiagEnvelope =
        serde_json::from_str(records.lines().next().expect("diagnostic record"))
            .expect("decode diagnostic");
    assert_eq!(
        envelope.event,
        DiagEvent::WorkPaneBoundaryMoved {
            view_id: crate::ids::ViewId::new_unchecked("1"),
            view_cols: 213,
            moves: vec![
                WorkPaneBoundaryMove {
                    pane: zellij_pane("terminal_2"),
                    from_x: 55,
                    from_cols: 79,
                    to_x: 55,
                    to_cols: 47,
                },
                WorkPaneBoundaryMove {
                    pane: zellij_pane("terminal_3"),
                    from_x: 134,
                    from_cols: 79,
                    to_x: 102,
                    to_cols: 111,
                },
            ],
        },
    );

    let mut reflow = incoming.clone();
    reflow.panes[2].pane_columns = Some(112);
    assert!(derive_work_boundary_moves(&incoming, &reflow).is_empty());

    let mut pane_closed = incoming.clone();
    pane_closed.panes.pop();
    assert!(derive_work_boundary_moves(&incoming, &pane_closed).is_empty());

    let mut sidebar_resized = incoming.clone();
    sidebar_resized.panes[0].pane_columns = Some(56);
    sidebar_resized.panes[1].pane_x = Some(56);
    sidebar_resized.panes[1].pane_columns = Some(46);
    assert!(derive_work_boundary_moves(&incoming, &sidebar_resized).is_empty());

    let mut sidebar_moved = incoming.clone();
    sidebar_moved.panes[0].pane_x = Some(1);
    assert!(derive_work_boundary_moves(&incoming, &sidebar_moved).is_empty());
}

#[test]
fn detached_seed_width_topologies_do_not_emit_work_boundary_moves() {
    let mut existing = topology(unix_now_ms(), Some(writer(1, 100)));
    existing.panes = vec![
        with_geometry(topology_pane(1, 1, SIDEBAR_CHROME_TITLE), 0, 10),
        with_geometry(topology_pane(2, 1, "architect"), 10, 20),
        with_geometry(topology_pane(3, 1, "work"), 30, 20),
    ];
    let mut incoming = existing.clone();
    incoming.produced_at_ms += 1;
    incoming.panes[1].pane_columns = Some(15);
    incoming.panes[2].pane_x = Some(25);
    incoming.panes[2].pane_columns = Some(25);

    assert!(derive_work_boundary_moves(&existing, &incoming).is_empty());
}

#[test]
fn generation_classification_fences_only_fresh_older_writers() {
    let now_ms = crate::mux::PRESENCE_STAMP_FRESH.as_millis() as u64 + 100_000;
    let fresh = topology(now_ms, Some(writer(2, 200)));
    let stale = topology(0, Some(writer(2, 200)));
    let older = topology(now_ms, Some(writer(1, 100)));
    let newer = topology(now_ms, Some(writer(3, 300)));

    assert_eq!(
        topology_decision(None, &older, None, now_ms),
        TopologyDecision::Accept
    );
    assert_eq!(
        topology_decision(Some(&fresh), &older, None, now_ms),
        TopologyDecision::Reject,
    );
    assert_eq!(
        topology_decision(Some(&fresh), &newer, None, now_ms),
        TopologyDecision::Accept,
    );
    assert_eq!(
        topology_decision(Some(&stale), &older, None, now_ms),
        TopologyDecision::Accept,
    );
    let legacy = topology(now_ms, None);
    assert_eq!(
        topology_decision(Some(&legacy), &legacy, None, now_ms),
        TopologyDecision::Accept,
    );
}

#[test]
fn same_writer_topologies_are_ordered_by_observation_time() {
    let now_ms = 100_000;
    let existing = topology(now_ms, Some(writer(2, 200)));
    let mut incoming = existing.clone();
    incoming.produced_at_ms -= 1;
    assert_eq!(
        topology_decision(Some(&existing), &incoming, None, now_ms),
        TopologyDecision::Stale,
    );
    for produced_at_ms in [now_ms, now_ms + 1] {
        incoming.produced_at_ms = produced_at_ms;
        assert_eq!(
            topology_decision(Some(&existing), &incoming, None, now_ms),
            TopologyDecision::Accept,
        );
    }
    incoming.produced_at_ms = 0;
    assert_eq!(
        topology_decision(Some(&incoming), &incoming, None, now_ms),
        TopologyDecision::Accept,
        "expired topology does not fence the next observation",
    );
    let future = topology(now_ms + 5_000, Some(writer(2, 200)));
    incoming.produced_at_ms = now_ms;
    assert_eq!(
        topology_decision(Some(&future), &incoming, None, now_ms),
        TopologyDecision::Accept,
        "a cache stamped ahead of a stepped-back clock does not fence",
    );
}

fn client_roster(ids: &[u32]) -> crate::mux::zellij::pane_topology::TopologyClients {
    crate::mux::zellij::pane_topology::TopologyClients {
        human_clients: Some(ids.len() as u32),
        viewed_panes: None,
        views: ids
            .iter()
            .map(|id| crate::mux::zellij::pane_topology::TopologyClientView {
                client_id: *id,
                pane_id: ZellijPaneId::Terminal(7),
            })
            .collect(),
    }
}

fn client_writer(client_id: u16, loaded_at_ms: u64) -> TopologyWriter {
    TopologyWriter {
        client_id: Some(client_id),
        ..identified_writer(9, loaded_at_ms, "desired-build", "desired-config")
    }
}

#[test]
fn older_attached_writer_beats_newer_detached_writer() {
    let mut existing = topology(100_000, Some(client_writer(2, 200)));
    existing.clients = Some(client_roster(&[1]));
    let incoming = topology(100_000, Some(client_writer(1, 100)));
    assert_eq!(
        topology_decision(Some(&existing), &incoming, Some(&desired()), 100_000),
        TopologyDecision::Accept
    );
}

#[test]
fn attached_non_desired_writer_beats_detached_desired_writer() {
    let mut existing = topology(100_000, Some(client_writer(2, 200)));
    existing.clients = Some(client_roster(&[1]));
    let incoming = topology(
        100_000,
        Some(TopologyWriter {
            client_id: Some(1),
            ..identified_writer(9, 100, "old-build", "old-config")
        }),
    );
    assert_eq!(
        topology_decision(Some(&existing), &incoming, Some(&desired()), 100_000),
        TopologyDecision::Accept
    );
}

#[test]
fn withheld_challenger_uses_the_incumbents_attached_client_roster() {
    let mut existing = topology(100_000, Some(client_writer(2, 200)));
    existing.clients = Some(client_roster(&[1]));
    let mut incoming = topology(100_001, Some(client_writer(1, 100)));
    incoming.clients_withheld = true;
    incoming.clients = Some(client_roster(&[2]));
    assert_eq!(
        topology_decision(Some(&existing), &incoming, Some(&desired()), 100_001),
        TopologyDecision::Accept
    );
}

#[test]
fn newer_or_tied_challenger_roster_can_prove_the_incumbent_attached() {
    let mut existing = topology(100_000, Some(client_writer(1, 100)));
    existing.clients = Some(client_roster(&[2]));
    for stamp in [100_000, 100_001] {
        let mut incoming = topology(stamp, Some(client_writer(2, 200)));
        incoming.clients = Some(client_roster(&[1]));
        assert_eq!(
            topology_decision(Some(&existing), &incoming, Some(&desired()), stamp),
            TopologyDecision::Reject
        );
    }
}

#[test]
fn self_update_accepts_detachment_but_not_an_older_observation() {
    let mut existing = topology(100_000, Some(client_writer(1, 100)));
    existing.clients = Some(client_roster(&[1]));
    let mut incoming = existing.clone();
    incoming.clients = Some(client_roster(&[2]));
    for stamp in [100_000, 100_001] {
        incoming.produced_at_ms = stamp;
        assert_eq!(
            topology_decision(Some(&existing), &incoming, Some(&desired()), stamp),
            TopologyDecision::Accept
        );
    }
    incoming.produced_at_ms = 99_999;
    assert_eq!(
        topology_decision(Some(&existing), &incoming, Some(&desired()), 100_000),
        TopologyDecision::Stale
    );
}

#[test]
fn unusable_rosters_preserve_generation_ranking() {
    for (clients, withheld) in [
        (None, false),
        (Some(client_roster(&[])), false),
        (Some(client_roster(&[1])), true),
    ] {
        let mut existing = topology(100_000, Some(client_writer(2, 200)));
        existing.clients = clients.clone();
        existing.clients_withheld = withheld;
        let mut incoming = topology(100_000, Some(client_writer(1, 100)));
        incoming.clients = clients;
        incoming.clients_withheld = withheld;
        assert_eq!(
            topology_decision(Some(&existing), &incoming, Some(&desired()), 100_000),
            TopologyDecision::Reject
        );
    }
}

#[test]
fn legacy_writer_defaults_to_unknown_and_loses_to_an_attached_writer() {
    let legacy: TopologyWriter = serde_json::from_value(serde_json::json!({
        "plugin_id": 9, "loaded_at_ms": 200,
        "build": "desired-build", "config": "desired-config"
    }))
    .unwrap();
    assert_eq!(legacy.client_id, None);
    let existing = topology(100_000, Some(legacy));
    let mut incoming = topology(100_000, Some(client_writer(1, 100)));
    incoming.clients = Some(client_roster(&[1]));
    assert_eq!(
        topology_decision(Some(&existing), &incoming, Some(&desired()), 100_000),
        TopologyDecision::Accept
    );
}

#[test]
fn stale_same_writer_wake_keeps_cache_and_still_reports_its_settled_strand() {
    let (_dir, state, runtime) = paths();
    let mut existing = focus_topology();
    existing.panes[0].title = Some(SIDEBAR_CHROME_TITLE.to_owned());
    write_pane_topology_cache(&runtime, &existing).unwrap();
    let mut incoming = wake(ZellijWakeReason::SwitchSettled);
    incoming.active_tab = Some(1);
    incoming.focus_generation = Some(8);
    incoming.focus_clients = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: zellij_pane("terminal_1"),
    }];
    let mut stale = existing.clone();
    stale.produced_at_ms -= 1;
    stale.panes.push(topology_pane(3, 1, "work"));
    incoming.topology = Some(stale);

    assert!(matches!(
        ingest_zellij_wake(&state, &runtime, &incoming).unwrap(),
        ZellijWakeOutcome::Accepted { events, panes_observed_at_ms: None } if !events.is_empty()
    ));
    assert_eq!(
        read_pane_topology_cache(&runtime, "rimz-test"),
        Some(existing.clone()),
    );
    assert!(read_topology_writer_conflict(&runtime).is_none());
    for produced_at_ms in [existing.produced_at_ms, existing.produced_at_ms + 1] {
        incoming.topology.as_mut().unwrap().produced_at_ms = produced_at_ms;
        assert!(matches!(
            ingest_zellij_wake(&state, &runtime, &incoming).unwrap(),
            ZellijWakeOutcome::Accepted { events, panes_observed_at_ms: Some(stamp) }
                if !events.is_empty() && stamp == produced_at_ms
        ));
        assert_eq!(
            read_pane_topology_cache(&runtime, "rimz-test")
                .unwrap()
                .produced_at_ms,
            produced_at_ms,
        );
    }
}

#[test]
fn desired_identity_outranks_later_nonmatching_writers() {
    let now_ms = 100_000;
    let desired = desired();
    let accepted = topology(
        now_ms,
        Some(identified_writer(1, 100, &desired.build, &desired.config)),
    );
    let later_other = topology(
        now_ms,
        Some(identified_writer(2, 200, "other-build", "other-config")),
    );

    assert_eq!(
        topology_decision(Some(&accepted), &later_other, Some(&desired), now_ms),
        TopologyDecision::Reject,
    );
    assert_eq!(
        topology_decision(Some(&later_other), &later_other, Some(&desired), now_ms),
        TopologyDecision::Accept,
        "a sole nonmatching writer keeps refreshing its cache",
    );
    assert_eq!(
        topology_decision(Some(&later_other), &accepted, Some(&desired), now_ms),
        TopologyDecision::Accept,
    );
}

#[test]
fn desired_record_fences_a_later_nonmatching_wake() {
    let (_dir, state, runtime) = paths();
    let desired = desired();
    crate::mux::zellij::pane_topology::write_presence_desired(&runtime, &desired).unwrap();
    let produced_at_ms = unix_now_ms();
    let accepted = topology(
        produced_at_ms,
        Some(identified_writer(1, 100, &desired.build, &desired.config)),
    );
    write_pane_topology_cache(&runtime, &accepted).unwrap();
    let mut incoming = wake(ZellijWakeReason::Alive);
    incoming.topology = Some(topology(
        produced_at_ms,
        Some(identified_writer(2, 200, "other-build", "other-config")),
    ));

    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &incoming).unwrap(),
        ZellijWakeOutcome::RejectedStaleWriter,
    );
    assert_eq!(
        read_pane_topology_cache(&runtime, "rimz-test"),
        Some(accepted),
    );
}

#[test]
fn writer_conflict_count_restarts_when_the_incident_changes() {
    let (_dir, state, runtime) = paths();
    write_topology_writer_conflict(
        &runtime,
        &TopologyWriterConflict {
            stale_writer: Some(writer(1, 100)),
            accepted_writer: Some(writer(2, 200)),
            rejected_count: 7,
            last_ms: 800,
            last_diag_ms: 500,
        },
    )
    .expect("seed writer conflict");
    let incoming = topology(900, Some(writer(3, 300)));
    let existing = topology(900, Some(writer(4, 400)));

    record_topology_write_rejected(&state, &runtime, &incoming, &existing, 1_000).unwrap();
    let conflict = read_topology_writer_conflict(&runtime).expect("updated conflict");
    assert_eq!(conflict.rejected_count, 1);
    assert_eq!(
        conflict.last_diag_ms, 500,
        "diagnostic throttle spans incidents"
    );

    record_topology_write_rejected(&state, &runtime, &incoming, &existing, 1_001).unwrap();
    assert_eq!(
        read_topology_writer_conflict(&runtime)
            .expect("updated conflict")
            .rejected_count,
        2,
    );
}

#[test]
fn newer_accepted_writer_clears_a_superseded_conflict() {
    let (_dir, state, runtime) = paths();
    let produced_at_ms = unix_now_ms();
    let existing = topology(produced_at_ms, Some(writer(2, 200)));
    write_pane_topology_cache(&runtime, &existing).expect("seed topology cache");
    write_topology_writer_conflict(
        &runtime,
        &TopologyWriterConflict {
            stale_writer: Some(writer(1, 100)),
            accepted_writer: existing.writer,
            rejected_count: 3,
            last_ms: produced_at_ms,
            last_diag_ms: produced_at_ms,
        },
    )
    .expect("seed writer conflict");
    let mut accepted = wake(ZellijWakeReason::Alive);
    accepted.topology = Some(topology(produced_at_ms, Some(writer(3, 300))));

    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &accepted).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: Vec::new(),
            panes_observed_at_ms: Some(produced_at_ms),
        },
    );
    assert!(read_topology_writer_conflict(&runtime).is_none());
}

#[test]
fn only_the_same_accepted_writer_keeps_the_conflict_sidecar() {
    let (_dir, _state, runtime) = paths();
    let conflict = TopologyWriterConflict {
        stale_writer: Some(writer(1, 100)),
        accepted_writer: Some(writer(2, 200)),
        rejected_count: 3,
        last_ms: 300,
        last_diag_ms: 300,
    };
    write_topology_writer_conflict(&runtime, &conflict).expect("seed writer conflict");

    clear_superseded_conflict(&runtime, Some(&writer(2, 200))).unwrap();
    assert!(read_topology_writer_conflict(&runtime).is_some());
    clear_superseded_conflict(&runtime, Some(&writer(9, 100))).unwrap();
    assert!(read_topology_writer_conflict(&runtime).is_none());
}

#[test]
fn desired_writer_clears_a_newer_nonmatching_conflict() {
    let (_dir, _state, runtime) = paths();
    let desired = desired();
    write_topology_writer_conflict(
        &runtime,
        &TopologyWriterConflict {
            stale_writer: None,
            accepted_writer: Some(identified_writer(2, 200, "other-build", "other-config")),
            rejected_count: 3,
            last_ms: 300,
            last_diag_ms: 300,
        },
    )
    .expect("seed writer conflict");
    let matching = identified_writer(1, 100, &desired.build, &desired.config);

    clear_superseded_conflict(&runtime, Some(&matching)).unwrap();

    assert!(read_topology_writer_conflict(&runtime).is_none());
}

#[test]
fn sparse_requests_keep_their_fallbacks() {
    let (_dir, state, runtime) = paths();
    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &wake(ZellijWakeReason::Announced)).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: vec![SidebarEvent::PanesChanged],
            panes_observed_at_ms: None,
        },
    );
    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &wake(ZellijWakeReason::Alive)).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: Vec::new(),
            panes_observed_at_ms: None,
        },
    );

    let mut stranded = wake(ZellijWakeReason::FocusStranded);
    stranded.pane_id = Some(zellij_pane("terminal_7"));
    stranded.focus_generation = Some(8);
    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &stranded).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: vec![SidebarEvent::FocusStranded {
                pane_id: zellij_pane("terminal_7"),
                generation: 8,
                clients: Vec::new(),
            }],
            panes_observed_at_ms: None,
        },
    );
}

#[test]
fn wake_reports_only_the_topology_it_accepted() {
    let (_dir, state, runtime) = paths();
    let observed_at_ms = unix_now_ms();
    let mut announced = wake(ZellijWakeReason::Announced);
    announced.topology = Some(topology(observed_at_ms, Some(writer(1, 100))));
    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &announced).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: vec![SidebarEvent::PanesChanged],
            panes_observed_at_ms: Some(observed_at_ms),
        },
    );

    announced.topology.as_mut().unwrap().produced_at_ms -= 1;
    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &announced).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: Vec::new(),
            panes_observed_at_ms: None,
        },
    );

    announced.topology = None;
    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &announced).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: vec![SidebarEvent::PanesChanged],
            panes_observed_at_ms: None,
        },
    );
}

#[test]
fn settled_switch_classifies_against_the_accepted_topology() {
    let (_dir, state, runtime) = paths();
    let mut incoming = wake(ZellijWakeReason::SwitchSettled);
    incoming.active_tab = Some(1);
    incoming.focus_generation = Some(8);
    incoming.focus_clients = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: zellij_pane("terminal_10"),
    }];
    let mut accepted = topology(unix_now_ms(), Some(writer(2, 200)));
    accepted.panes = vec![
        topology_pane(10, 1, crate::pane::SIDEBAR_CHROME_TITLE),
        topology_pane(11, 1, "work"),
    ];
    incoming.topology = Some(accepted);

    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &incoming).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: vec![SidebarEvent::FocusStranded {
                pane_id: zellij_pane("terminal_10"),
                generation: 8,
                clients: incoming.focus_clients,
            }],
            panes_observed_at_ms: incoming.topology.as_ref().map(|cache| cache.produced_at_ms),
        },
    );
}

#[test]
fn settled_switch_reports_strand_with_other_clients_on_distinct_panes() {
    let (_dir, state, runtime) = paths();
    let mut accepted = topology(unix_now_ms(), Some(writer(2, 200)));
    accepted.panes = vec![
        topology_pane(1, 0, "work-0"),
        topology_pane(10, 1, crate::pane::SIDEBAR_CHROME_TITLE),
        topology_pane(11, 1, "work-1"),
    ];
    write_pane_topology_cache(&runtime, &accepted).unwrap();

    // Without a switching client (no topology in the wake), a multi-client wake
    // abstains so a bystander intentionally sitting on active_tab's sidebar is
    // not pulled off it.
    let mut no_topology_multi_client = wake(ZellijWakeReason::SwitchSettled);
    no_topology_multi_client.active_tab = Some(1);
    no_topology_multi_client.focus_generation = Some(9);
    no_topology_multi_client.focus_clients = vec![
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: zellij_pane("terminal_1"),
        },
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: zellij_pane("terminal_10"),
        },
    ];
    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &no_topology_multi_client).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: Vec::new(),
            panes_observed_at_ms: None,
        },
    );

    // A single-client wake without topology still reports a strand against the
    // cached topology when that lone client sits on active_tab's sidebar.
    let mut single_client_no_topology = wake(ZellijWakeReason::SwitchSettled);
    single_client_no_topology.active_tab = Some(1);
    single_client_no_topology.focus_generation = Some(10);
    single_client_no_topology.focus_clients = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(2),
        pane_id: zellij_pane("terminal_10"),
    }];
    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &single_client_no_topology).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: vec![SidebarEvent::FocusStranded {
                pane_id: zellij_pane("terminal_10"),
                generation: 10,
                clients: single_client_no_topology.focus_clients,
            }],
            panes_observed_at_ms: None,
        },
    );

    // Neither client is on active_tab's sidebar: healthy, no strand emitted.
    let mut healthy = wake(ZellijWakeReason::SwitchSettled);
    healthy.active_tab = Some(1);
    healthy.focus_generation = Some(10);
    healthy.focus_clients = vec![
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: zellij_pane("terminal_1"),
        },
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: zellij_pane("terminal_11"),
        },
    ];
    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &healthy).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: Vec::new(),
            panes_observed_at_ms: None,
        },
    );

    // When the switching client (writer.client_id = 2) lands on a working pane
    // while another client intentionally sits on active_tab's sidebar, no strand
    // is emitted so the bystander is not yanked off its sidebar.
    let mut writer_topology = accepted.clone();
    writer_topology.produced_at_ms += 1;
    writer_topology.writer.as_mut().unwrap().client_id = Some(2);
    let mut bystander_on_sidebar = wake(ZellijWakeReason::SwitchSettled);
    bystander_on_sidebar.active_tab = Some(1);
    bystander_on_sidebar.focus_generation = Some(11);
    bystander_on_sidebar.topology = Some(writer_topology.clone());
    bystander_on_sidebar.focus_clients = vec![
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: zellij_pane("terminal_10"),
        },
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: zellij_pane("terminal_11"),
        },
    ];
    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &bystander_on_sidebar).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: Vec::new(),
            panes_observed_at_ms: Some(writer_topology.produced_at_ms),
        },
    );

    // When that same switching client (writer.client_id = 2) itself lands on
    // active_tab's sidebar while client 1 sits on another tab, a strand IS emitted.
    writer_topology.produced_at_ms += 1;
    let mut switcher_stranded = wake(ZellijWakeReason::SwitchSettled);
    switcher_stranded.active_tab = Some(1);
    switcher_stranded.focus_generation = Some(12);
    switcher_stranded.topology = Some(writer_topology.clone());
    switcher_stranded.focus_clients = vec![
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: zellij_pane("terminal_1"),
        },
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: zellij_pane("terminal_10"),
        },
    ];
    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &switcher_stranded).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: vec![SidebarEvent::FocusStranded {
                pane_id: zellij_pane("terminal_10"),
                generation: 12,
                clients: switcher_stranded.focus_clients,
            }],
            panes_observed_at_ms: Some(writer_topology.produced_at_ms),
        },
    );
}

#[test]
fn one_snapshot_can_open_multiple_card_panes() {
    let current_writer = writer(1, 100);
    let mut existing = topology(1, Some(current_writer.clone()));
    existing.panes = vec![topology_pane(1, 1, "work")];
    let mut working = topology_pane(2, 1, "work");
    working.pane_command = Some("codex --search".to_owned());
    let mut launch = topology_pane(3, 1, "work");
    launch.terminal_command = Some("rimz agents claude,codex".to_owned());
    let mut incoming = topology(2, Some(current_writer));
    incoming.panes = vec![existing.panes[0].clone(), working, launch];

    assert_eq!(
        project_presence(derive_zellij_transitions(
            Some(&existing),
            &incoming,
            Some(&existing),
            true,
        )),
        vec![
            SidebarEvent::PaneOpened {
                pane_id: zellij_pane("terminal_2"),
                command: Some("codex --search".to_owned()),
            },
            SidebarEvent::PaneOpened {
                pane_id: zellij_pane("terminal_3"),
                command: None,
            },
        ],
    );
    let sidebar_events = zellij_event_eligibility(PresencePaneRole::Sidebar);
    assert!(
        !sidebar_events.open
            && sidebar_events.close
            && sidebar_events.command
            && sidebar_events.direct_focus
    );
}

#[test]
fn announced_snapshot_is_sanitized_before_diff_and_persist() {
    let (_dir, state, runtime) = paths();
    let current_writer = writer(2, 200);
    let mut existing = topology(unix_now_ms(), Some(current_writer.clone()));
    existing
        .panes
        .push(crate::mux::zellij::pane_topology::PaneTopologyPane {
            id: 7,
            is_plugin: false,
            is_fullscreen: false,
            is_held: false,
            exited: false,
            is_suppressed: false,
            is_floating: false,
            tab_position: 1,
            tab_viewed: false,
            stable_tab_id: None,
            tab_name: None,
            pane_columns: None,
            pane_x: None,
            title: Some("work".to_owned()),
            pane_command: Some("cargo build".to_owned()),
            pane_cwd: None,
            pane_pid: None,
            terminal_command: None,
        });
    write_pane_topology_cache(&runtime, &existing).unwrap();
    let mut incoming = existing.clone();
    incoming.produced_at_ms += 1;
    incoming.panes[0].pane_command =
        Some("rimz agents claude,codex --worktree=quality-pass".to_owned());
    let mut announced = wake(ZellijWakeReason::Announced);
    announced.topology = Some(incoming);

    assert_eq!(
        ingest_zellij_wake(&state, &runtime, &announced).unwrap(),
        ZellijWakeOutcome::Accepted {
            events: vec![SidebarEvent::PanesChanged],
            panes_observed_at_ms: observed_at_ms(&announced),
        },
    );
    assert_eq!(
        read_pane_topology_cache(&runtime, "rimz-test")
            .unwrap()
            .panes[0]
            .pane_command,
        None,
    );

    let mut incoming = existing;
    incoming.produced_at_ms += 2;
    incoming.panes[0].pane_command = Some("rimz agents logs -f @coder".to_owned());
    announced.topology = Some(incoming);
    ingest_zellij_wake(&state, &runtime, &announced).unwrap();
    assert_eq!(
        read_pane_topology_cache(&runtime, "rimz-test")
            .unwrap()
            .panes[0]
            .pane_command
            .as_deref(),
        Some("rimz agents logs -f @coder")
    );
}

#[test]
fn topology_write_failure_returns_error_before_accepted_side_effects() {
    let (_dir, state, runtime) = paths();
    std::fs::create_dir_all(crate::mux::zellij::pane_topology::pane_topology_cache_path(
        &runtime,
    ))
    .unwrap();
    let mut incoming = wake(ZellijWakeReason::Alive);
    incoming.topology = Some(topology(unix_now_ms(), Some(writer(2, 200))));
    incoming.telemetry = Some(ZellijPluginTelemetry {
        plugin_id: Some(2),
        build: Some("wasm-build".to_owned()),
        loaded_at_ms: 200,
        pages: 1,
        uptime_ms: 1,
        commands: 1,
        commands_succeeded: Some(1),
        stale_writer_rejections: Some(0),
        topology_failures: Some(0),
        other_failures: Some(0),
        zellij_version: Some("0.44.3".to_owned()),
        last_failure: None,
    });

    assert!(matches!(
        ingest_zellij_wake(&state, &runtime, &incoming),
        Err(ZellijWakeError::TopologyWrite(_))
    ));
    assert!(!crate::sidebar::cache::presence_stamp_path(&runtime).exists());
    assert!(crate::diag::plugin_presence::history_paths(&state.root).is_empty());
}

#[test]
fn topology_writer_lock_contention_returns_typed_timeout() {
    let (_dir, state, runtime) = paths();
    let _held = crate::disk::lock::WorkspaceLock::acquire(&runtime.topology_writer_lock()).unwrap();
    let mut incoming = wake(ZellijWakeReason::Alive);
    incoming.topology = Some(topology(unix_now_ms(), Some(writer(2, 200))));

    assert!(matches!(
        ingest_zellij_wake(&state, &runtime, &incoming),
        Err(ZellijWakeError::TopologyLock(
            crate::disk::lock::LockErr::Timeout { .. }
        ))
    ));
}

#[test]
fn concurrent_topology_writers_finish_on_newest_generation() {
    for round in 0..16 {
        let (_dir, state, runtime) = paths();
        let at_ms = unix_now_ms();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let run = |plugin_id, loaded_at_ms| {
            let state = state.clone();
            let runtime = runtime.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let mut incoming = wake(ZellijWakeReason::Alive);
                incoming.topology = Some(topology(
                    at_ms,
                    Some(writer(plugin_id, loaded_at_ms + round)),
                ));
                barrier.wait();
                ingest_zellij_wake(&state, &runtime, &incoming)
            })
        };
        let older = run(1, 100);
        let newer = run(2, 200);
        barrier.wait();
        older.join().unwrap().unwrap();
        newer.join().unwrap().unwrap();

        assert_eq!(
            read_pane_topology_cache(&runtime, "rimz-test")
                .unwrap()
                .writer,
            Some(writer(2, 200 + round))
        );
    }
}

#[test]
fn zellij_wake_promotes_sent_keys_on_matching_config_handles_echo_before_sent_and_skips_redundant_writes()
 {
    use std::os::unix::fs::MetadataExt;

    let (_dir, state, runtime) = paths();
    let cfg_rimz = crate::config::MachineConfig::parse_text(
        std::path::Path::new("config.toml"),
        "[room]\nstyle = 'rimz'\n",
        std::path::Path::new("missing"),
    )
    .unwrap();
    let cfg_tmux = crate::config::MachineConfig::parse_text(
        std::path::Path::new("config.toml"),
        "[room]\nstyle = 'rimz'\n[keys]\nkeymap = 'tmux'\n",
        std::path::Path::new("missing"),
    )
    .unwrap();
    let rimz_map = cfg_rimz.room_keymap();
    let tmux_map = cfg_tmux.room_keymap();

    let pin =
        |ms: i64| crate::utils::time::pin_clock(jiff::Timestamp::from_millisecond(ms).unwrap());

    let mut early = wake(ZellijWakeReason::Alive);
    early.topology = Some(topology(
        10_000,
        Some(identified_writer(1, 100, "build-1", "cfg-1")),
    ));
    {
        let _clock = pin(10_000);
        ingest_zellij_wake(&state, &runtime, &early).unwrap();
    }
    assert_eq!(
        crate::mux::room_settings::applied_keys(&runtime, MuxName::Zellij),
        None,
        "echo before sent leaves no applied record"
    );

    crate::mux::room_settings::record_zellij_keys_sent(&runtime, &rimz_map, "cfg-1").unwrap();

    let mut wrong_cfg = wake(ZellijWakeReason::Alive);
    wrong_cfg.topology = Some(topology(
        10_100,
        Some(identified_writer(1, 100, "build-1", "cfg-other")),
    ));
    {
        let _clock = pin(10_100);
        ingest_zellij_wake(&state, &runtime, &wrong_cfg).unwrap();
    }
    assert_eq!(
        crate::mux::room_settings::applied_keys(&runtime, MuxName::Zellij),
        None,
        "mismatched writer config does not promote sent"
    );

    let mut matching = wake(ZellijWakeReason::Alive);
    matching.topology = Some(topology(
        10_200,
        Some(identified_writer(1, 100, "build-1", "cfg-1")),
    ));
    {
        let _clock = pin(10_200);
        ingest_zellij_wake(&state, &runtime, &matching).unwrap();
    }
    let promoted = crate::mux::room_settings::applied_keys(&runtime, MuxName::Zellij)
        .expect("next accepted wake with matching config promotes sent to applied");
    assert_eq!(promoted.applied.fingerprint, rimz_map.fingerprint());
    assert_eq!(promoted.applied.keymap_name.as_deref(), Some("rimz"));
    assert_eq!(promoted.applied.room_style, crate::config::RoomStyle::Rimz);
    assert_eq!(promoted.applied.applied_at_ms, 10_200);
    assert_eq!(promoted.sent_fingerprint, Some(rimz_map.fingerprint()));

    let keys_path = runtime.lane_path("applied-keys.json");
    let held_open = std::fs::File::open(&keys_path).unwrap();
    let before_meta = held_open.metadata().unwrap();

    let mut repeat = wake(ZellijWakeReason::Alive);
    repeat.topology = Some(topology(
        10_500,
        Some(identified_writer(1, 100, "build-1", "cfg-1")),
    ));
    {
        let _clock = pin(10_500);
        ingest_zellij_wake(&state, &runtime, &repeat).unwrap();
    }
    let after_meta = std::fs::metadata(&keys_path).unwrap();
    assert_eq!(
        (before_meta.dev(), before_meta.ino()),
        (after_meta.dev(), after_meta.ino()),
        "already-applied wake must not rewrite applied-keys.json"
    );
    assert_eq!(
        crate::mux::room_settings::applied_keys(&runtime, MuxName::Zellij)
            .unwrap()
            .applied
            .applied_at_ms,
        10_200
    );
    drop(held_open);

    crate::mux::room_settings::record_zellij_keys_sent(&runtime, &tmux_map, "cfg-2").unwrap();
    let mut old_writer = wake(ZellijWakeReason::Alive);
    old_writer.topology = Some(topology(
        10_600,
        Some(identified_writer(1, 100, "build-1", "cfg-1")),
    ));
    {
        let _clock = pin(10_600);
        ingest_zellij_wake(&state, &runtime, &old_writer).unwrap();
    }
    let still_old = crate::mux::room_settings::applied_keys(&runtime, MuxName::Zellij).unwrap();
    assert_eq!(still_old.applied.fingerprint, rimz_map.fingerprint());
    assert_eq!(still_old.sent_fingerprint, Some(tmux_map.fingerprint()));

    let mut new_writer = wake(ZellijWakeReason::Alive);
    new_writer.topology = Some(topology(
        10_700,
        Some(identified_writer(2, 200, "build-1", "cfg-2")),
    ));
    {
        let _clock = pin(10_700);
        ingest_zellij_wake(&state, &runtime, &new_writer).unwrap();
    }
    let updated = crate::mux::room_settings::applied_keys(&runtime, MuxName::Zellij).unwrap();
    assert_eq!(updated.applied.fingerprint, tmux_map.fingerprint());
    assert_eq!(updated.applied.keymap_name.as_deref(), Some("tmux"));
    assert_eq!(updated.applied.applied_at_ms, 10_700);
    assert_eq!(updated.sent_fingerprint, Some(tmux_map.fingerprint()));
}
