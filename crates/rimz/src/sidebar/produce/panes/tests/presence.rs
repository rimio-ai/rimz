use super::*;
use crate::ids::MuxClientId;
use crate::mux::{ClientPresence, ClientView};
use crate::pane::{ClientPaneView, ClientRoomMode, RoomMode};
use std::collections::BTreeMap;

#[cfg(target_os = "linux")]
#[test]
fn unfocused_terminals_keep_topology_and_afk_evidence_but_are_not_typing_viewers() {
    let pane = PaneId::from_parts(MuxName::Tmux, "%1");
    let client = MuxClientId::Tmux("human".to_owned());
    let clocks = BTreeMap::from([(client.clone(), 1_000)]);
    let view = ClientView {
        clients: vec![ClientPaneView {
            client_id: client.clone(),
            pane_id: pane.clone(),
        }],
        viewed_panes: vec![pane],
        presence: ClientPresence {
            human_clients: 1,
            client_input_ms: clocks.clone(),
            unfocused_clients: [client].into(),
            ..Default::default()
        },
    };
    let (viewed, clients, _modes, presence, fresh, _unrouted) =
        frame_client_view(None, None, MuxName::Tmux, || Ok(view.clone()));
    let presence = presence.unwrap();
    assert_eq!(
        (
            viewed,
            clients,
            fresh,
            presence.human_clients,
            presence.last_input_ms,
            presence.client_input_ms,
            presence.client_views,
        ),
        (
            view.viewed_panes,
            view.clients,
            true,
            1,
            Some(1_000),
            clocks,
            Vec::new(),
        )
    );
}

#[test]
fn frame_client_samples_carry_clocks_from_pushed_direct_and_prior_views() {
    let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let client = MuxClientId::Zellij(1);
    let clocks = BTreeMap::from([(client.clone(), 1_000)]);
    let view = ClientView {
        clients: vec![ClientPaneView {
            client_id: client.clone(),
            pane_id: pane_id.clone(),
        }],
        viewed_panes: vec![pane_id],
        presence: ClientPresence {
            human_clients: 1,
            client_input_ms: clocks.clone(),
            client_modes: BTreeMap::from([(client.clone(), RoomMode::Prefix)]),
            ..Default::default()
        },
    };
    let mut prior = frame(Vec::new());
    prior.client_views = view.clients.clone();
    prior.viewed_panes = view.viewed_panes.clone();
    prior.client_modes = vec![ClientRoomMode {
        client_id: client,
        mode: RoomMode::Prefix,
    }];
    prior.presence = Some(PresenceSample {
        client_input_ms: clocks.clone(),
        client_views: view.clients.clone(),
        ..presence_sample(1, Some(1_000), 1_000)
    });
    let unavailable = || {
        Err(crate::sidebar::produce::ProduceErr::Fixture {
            path: "unused".into(),
            reason: "client read failed".into(),
        })
    };
    let samples = [
        frame_client_view(Some(view.clone()), Some(&prior), MuxName::Zellij, || {
            panic!("pushed view needs no read")
        }),
        frame_client_view(None, Some(&prior), MuxName::Zellij, || Ok(view.clone())),
        frame_client_view(None, Some(&prior), MuxName::Zellij, unavailable),
        frame_client_view(None, Some(&prior), MuxName::Tmux, unavailable),
    ];
    let actual = samples.map(|(viewed, clients, modes, presence, fresh, _unrouted)| {
        (
            presence.map(|sample| (sample.client_input_ms, sample.client_views)),
            fresh,
            clients == view.clients,
            viewed == view.viewed_panes,
            modes == prior.client_modes,
        )
    });
    let mut legacy = serde_json::to_value(&prior).unwrap();
    for field in ["client_input_ms", "client_views"] {
        legacy["presence"].as_object_mut().unwrap().remove(field);
    }
    let legacy: PaneFrame = serde_json::from_value(legacy).unwrap();
    let legacy = legacy.presence.unwrap();
    assert_eq!(
        (
            actual,
            legacy.client_input_ms.is_empty() && legacy.client_views.is_empty()
        ),
        (
            [
                (
                    Some((clocks.clone(), view.clients.clone())),
                    true,
                    true,
                    true,
                    true
                ),
                (
                    Some((clocks.clone(), view.clients.clone())),
                    true,
                    true,
                    true,
                    true
                ),
                (
                    Some((clocks, view.clients.clone())),
                    false,
                    true,
                    true,
                    true
                ),
                (None, false, false, false, false),
            ],
            true
        )
    );
}

#[test]
fn reprobe_publishes_a_non_latest_clients_clock_without_changing_pane_pairs() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = crate::RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    let clients = [
        MuxClientId::Tmux("a".to_owned()),
        MuxClientId::Tmux("b".to_owned()),
    ];
    let mut prior = frame(vec![pane("%1", None, Some("/repo"))]);
    prior.produced_at_ms = unix_now_ms() + 60_000;
    prior.client_views = vec![ClientPaneView {
        client_id: clients[0].clone(),
        pane_id: first(&prior).pane_id.clone(),
    }];
    let pairs = prior.client_views.clone();
    prior.presence = Some(PresenceSample {
        client_input_ms: BTreeMap::from([(clients[0].clone(), 1_000), (clients[1].clone(), 2_000)]),
        client_views: pairs.clone(),
        ..presence_sample(2, Some(2_000), 1)
    });
    atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &prior).unwrap();
    let mut sample = prior.presence.clone().unwrap();
    sample.client_input_ms.insert(clients[0].clone(), 1_500);
    sample.sampled_at_ms = unix_now_ms();
    let mut producer = PaneProducer::seeded(&runtime, &prior.session_name);
    producer
        .tick_with(
            &runtime,
            MuxName::Tmux,
            &prior.session_name,
            None,
            None,
            &crate::diag::DiagSink::disabled(),
            &mut |_, _| panic!("fresh prior must not list panes"),
            &|_, _| Some((sample.clone(), Vec::new())),
            &|_| None,
        )
        .unwrap();
    let published: PaneFrame =
        serde_json::from_slice(&std::fs::read(runtime.pane_frame_path()).unwrap()).unwrap();
    assert_eq!(
        (
            published.presence.unwrap().client_input_ms,
            published.client_views
        ),
        (sample.client_input_ms, pairs)
    );
}

#[test]
fn reprobe_publishes_pane_switches_without_changing_topology_or_input_clocks() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = crate::RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    let panes = ["%1", "%2"].map(|raw| PaneId::from_parts(MuxName::Tmux, raw));
    let client = MuxClientId::Tmux("a".to_owned());
    let mut prior = frame(
        panes
            .iter()
            .map(|id| crate::pane::PaneRef {
                pane_id: id.clone(),
                ..pane(id.raw(), None, Some("/repo"))
            })
            .collect(),
    );
    prior.produced_at_ms = unix_now_ms() + 60_000;
    prior.client_views = vec![ClientPaneView {
        client_id: client.clone(),
        pane_id: panes[0].clone(),
    }];
    prior.viewed_panes = vec![panes[0].clone()];
    prior.focused_pane = Some(panes[0].clone());
    prior.client_view_fresh = true;
    prior.presence = Some(PresenceSample {
        client_input_ms: BTreeMap::from([(client, 1_000)]),
        client_views: prior.client_views.clone(),
        ..presence_sample(1, Some(1_000), 1)
    });
    atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &prior).unwrap();
    let mut sample = prior.presence.clone().unwrap();
    sample.client_views[0].pane_id = panes[1].clone();
    sample.sampled_at_ms = unix_now_ms();
    let mut producer = PaneProducer::seeded(&runtime, &prior.session_name);
    producer
        .tick_with(
            &runtime,
            MuxName::Tmux,
            &prior.session_name,
            None,
            None,
            &crate::diag::DiagSink::disabled(),
            &mut |_, _| panic!("fresh prior must not list panes"),
            &|_, _| Some((sample.clone(), Vec::new())),
            &|_| None,
        )
        .unwrap();
    let published: PaneFrame =
        serde_json::from_slice(&std::fs::read(runtime.pane_frame_path()).unwrap()).unwrap();
    assert_eq!(published.presence, Some(sample));
    assert_eq!(published.client_views, prior.client_views);
    assert_eq!(published.viewed_panes, prior.viewed_panes);
    assert_eq!(published.focused_pane, prior.focused_pane);
    assert_eq!(published.client_view_fresh, prior.client_view_fresh);
    assert_eq!(
        published.work_panes().collect::<Vec<_>>(),
        [&panes[1]],
        "the re-sampled focus is the tab's work pane"
    );
}

#[test]
fn reprobe_publishes_client_modes_while_reusing_fresh_topology() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        for input_at in [Some(1_000), None] {
            let dir = tempfile::tempdir().unwrap();
            let runtime = crate::RuntimePaths::under(
                crate::WorkspaceId::from_project_root(dir.path()),
                dir.path(),
            )
            .unwrap();
            runtime.ensure_dirs().unwrap();
            let clients = match mux {
                MuxName::Tmux => [MuxClientId::Tmux("a".into()), MuxClientId::Tmux("b".into())],
                MuxName::Zellij => [MuxClientId::Zellij(1), MuxClientId::Zellij(2)],
            };
            let mut prior = frame(vec![pane("terminal_1", None, Some("/repo"))]);
            prior.produced_at_ms = unix_now_ms() + 60_000;
            prior.presence = Some(presence_sample(2, input_at, 1));
            let produced_at = prior.produced_at_ms;
            atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &prior).unwrap();
            let mut producer = PaneProducer::seeded(&runtime, &prior.session_name);
            for mode in [Some(RoomMode::Prefix), None] {
                producer.presence_probed_at_ms = None;
                Arc::make_mut(producer.prior.as_mut().unwrap())
                    .presence
                    .as_mut()
                    .unwrap()
                    .sampled_at_ms = 1;
                let modes: BTreeMap<_, _> = mode
                    .into_iter()
                    .map(|mode| (clients[0].clone(), mode))
                    .chain([(clients[1].clone(), RoomMode::Resize)])
                    .collect();
                let view = ClientView {
                    presence: ClientPresence {
                        human_clients: 2,
                        client_input_ms: input_at
                            .map(|at| (clients[0].clone(), at))
                            .into_iter()
                            .collect(),
                        client_modes: modes.clone(),
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let result = producer
                    .tick_with(
                        &runtime,
                        mux,
                        &prior.session_name,
                        None,
                        None,
                        &crate::diag::DiagSink::disabled(),
                        &mut |_, _| panic!("mode sampling must reuse the fresh pane roster"),
                        &|_, _| Some(presence_sample_from_client_view(&view, unix_now_ms())),
                        &|_| None,
                    )
                    .unwrap();
                let expected: Vec<_> = modes
                    .into_iter()
                    .map(|(client_id, mode)| ClientRoomMode { client_id, mode })
                    .collect();
                let published: PaneFrame =
                    serde_json::from_slice(&std::fs::read(runtime.pane_frame_path()).unwrap())
                        .unwrap();
                assert_eq!(
                    result.client_modes, expected,
                    "returned frame: {mux:?} {input_at:?}"
                );
                assert_eq!(
                    published.client_modes, expected,
                    "published frame: {mux:?} {input_at:?}"
                );
                assert_eq!(
                    published.produced_at_ms, produced_at,
                    "mode changes must not refresh topology age"
                );
            }
        }
    }
}

#[test]
fn healthy_zellij_reprobe_refreshes_presence_from_disk_without_sampling_clients() {
    use crate::mux::zellij::pane_topology::{
        PaneTopologyCache, PaneTopologyPane, TopologyClientView, TopologyClients, ZellijPaneId,
        pane_topology_cache_path, write_client_input, write_client_mode,
    };

    let dir = tempfile::tempdir().unwrap();
    let runtime = crate::RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    let now = unix_now_ms();
    crate::sidebar::cache::write_presence_stamp(&runtime, MuxName::Zellij, Some("s"));

    let panes = ["terminal_1", "terminal_2"].map(|raw| PaneId::from_parts(MuxName::Zellij, raw));
    let client = MuxClientId::Zellij(1);
    let mut prior = frame(
        panes
            .iter()
            .map(|id| crate::pane::PaneRef {
                pane_id: id.clone(),
                ..pane(id.raw(), None, Some("/repo"))
            })
            .collect(),
    );
    prior.produced_at_ms = now + 60_000;
    prior.client_views = vec![ClientPaneView {
        client_id: client.clone(),
        pane_id: panes[0].clone(),
    }];
    prior.viewed_panes = vec![panes[0].clone()];
    prior.focused_pane = Some(panes[0].clone());
    prior.client_view_fresh = true;
    prior.presence = Some(PresenceSample {
        client_input_ms: BTreeMap::from([(client.clone(), 1_000)]),
        client_views: prior.client_views.clone(),
        ..presence_sample(1, Some(1_000), 1)
    });
    atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &prior).unwrap();

    let topo_panes = vec![
        PaneTopologyPane {
            id: 1,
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
            pane_x: Some(0),
            pane_columns: Some(80),
            title: Some("pane-1".into()),
            pane_command: Some("zsh".into()),
            pane_cwd: Some("/repo".into()),
            pane_pid: None,
            terminal_command: Some("zsh".into()),
        },
        PaneTopologyPane {
            id: 2,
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
            pane_x: Some(80),
            pane_columns: Some(80),
            title: Some("pane-2".into()),
            pane_command: Some("zsh".into()),
            pane_cwd: Some("/repo".into()),
            pane_pid: None,
            terminal_command: Some("zsh".into()),
        },
    ];
    let write_topology = |views: Vec<TopologyClientView>| {
        let cache = PaneTopologyCache {
            session_name: "s".to_owned(),
            produced_at_ms: unix_now_ms(),
            writer: None,
            focused_pane: None,
            clients: Some(TopologyClients {
                human_clients: None,
                viewed_panes: None,
                views,
            }),
            clients_withheld: false,
            panes: topo_panes.clone(),
        };
        atomic::write_temp_then_rename_cache(&pane_topology_cache_path(&runtime), &cache).unwrap();
    };
    write_topology(vec![TopologyClientView {
        client_id: 1,
        pane_id: ZellijPaneId::Terminal(2),
    }]);
    write_client_input(&runtime, "s", 1, 5_000).unwrap();
    write_client_mode(&runtime, "s", 1, "tmux", 5_000).unwrap();

    let mut producer = PaneProducer::seeded(&runtime, "s");
    let first_tick = producer
        .tick_with(
            &runtime,
            MuxName::Zellij,
            "s",
            None,
            None,
            &crate::diag::DiagSink::disabled(),
            &mut |_, _| panic!("fresh prior must not list panes"),
            &|_, _| panic!("healthy Zellij must refresh from disk without list-clients"),
            &|_| None,
        )
        .unwrap();
    let published: PaneFrame =
        serde_json::from_slice(&std::fs::read(runtime.pane_frame_path()).unwrap()).unwrap();
    let presence = published.presence.as_ref().expect("presence sample");
    assert_eq!(presence.human_clients, 1);
    assert_eq!(presence.last_input_ms, Some(5_000));
    assert_eq!(
        presence.client_input_ms,
        BTreeMap::from([(client.clone(), 5_000)])
    );
    assert_eq!(
        presence.client_views,
        vec![ClientPaneView {
            client_id: client.clone(),
            pane_id: panes[1].clone(),
        }]
    );
    assert_eq!(
        published.client_modes,
        vec![ClientRoomMode {
            client_id: client,
            mode: RoomMode::Prefix,
        }]
    );
    assert_eq!(
        published.work_panes().collect::<Vec<_>>(),
        vec![&panes[1]],
        "pushed client switch refreshes remembered work panes",
    );
    assert_eq!(
        first_tick.presence.as_ref().unwrap().last_input_ms,
        Some(5_000)
    );

    // A second due refresh with unchanged disk state restamps in memory without rewriting disk.
    let bytes_before = std::fs::read(runtime.pane_frame_path()).unwrap();
    producer.presence_probed_at_ms = None;
    Arc::make_mut(producer.prior.as_mut().unwrap())
        .presence
        .as_mut()
        .unwrap()
        .sampled_at_ms = 1;
    let second_tick = producer
        .tick_with(
            &runtime,
            MuxName::Zellij,
            "s",
            None,
            None,
            &crate::diag::DiagSink::disabled(),
            &mut |_, _| panic!("fresh prior must not list panes"),
            &|_, _| panic!("idle healthy Zellij must not call list-clients"),
            &|_| None,
        )
        .unwrap();
    assert_eq!(
        std::fs::read(runtime.pane_frame_path()).unwrap(),
        bytes_before
    );
    assert!(second_tick.presence.as_ref().unwrap().sampled_at_ms > 1);

    // Detach pushed as empty client list reaches frame.presence without live list-clients.
    write_topology(Vec::new());
    producer.presence_probed_at_ms = None;
    Arc::make_mut(producer.prior.as_mut().unwrap())
        .presence
        .as_mut()
        .unwrap()
        .sampled_at_ms = 1;
    let detached = producer
        .tick_with(
            &runtime,
            MuxName::Zellij,
            "s",
            None,
            None,
            &crate::diag::DiagSink::disabled(),
            &mut |_, _| panic!("fresh prior must not list panes"),
            &|_, _| panic!("detached healthy Zellij must not call list-clients"),
            &|_| None,
        )
        .unwrap();
    assert_eq!(detached.presence.as_ref().unwrap().human_clients, 0);
    assert!(detached.presence.as_ref().unwrap().client_views.is_empty());
    assert!(detached.client_modes.is_empty());
}

#[test]
fn older_cached_topology_preserves_newer_remember_focus_and_live_client_views() {
    use crate::mux::zellij::pane_topology::{
        PaneTopologyCache, TopologyClientView, TopologyClients, ZellijPaneId,
        pane_topology_cache_path, write_client_input, write_client_mode,
    };
    use crate::pane::{ClientRoomMode, RoomMode};

    let dir = tempfile::tempdir().unwrap();
    let runtime = crate::RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    let now = unix_now_ms();
    crate::sidebar::cache::write_presence_stamp(&runtime, MuxName::Zellij, Some("s"));

    let in_tab = |raw: &str| crate::pane::PaneRef {
        view_id: Some("tab_0".to_owned()),
        ..pane(raw, Some("zsh"), Some("/repo"))
    };
    let pane_a = in_tab("terminal_1");
    let pane_b = in_tab("terminal_2");
    let id_a = pane_a.pane_id.clone();
    let id_b = pane_b.pane_id.clone();
    let client_1 = MuxClientId::Zellij(1);
    let client_2 = MuxClientId::Zellij(2);

    let mut prior = frame(vec![pane_a, pane_b]);
    prior.produced_at_ms = now + 60_000;
    prior.client_views = vec![ClientPaneView {
        client_id: client_1.clone(),
        pane_id: id_a.clone(),
    }];
    prior.viewed_panes = vec![id_a.clone()];
    prior.focused_pane = Some(id_a.clone());
    prior.client_view_fresh = true;
    prior.presence = Some(PresenceSample {
        client_input_ms: BTreeMap::from([(client_1.clone(), 1_000)]),
        client_views: prior.client_views.clone(),
        ..presence_sample(1, Some(1_000), 1)
    });
    atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &prior).unwrap();

    let write_topology = |produced_at_ms: u64, views: Vec<TopologyClientView>, withheld: bool| {
        let cache = PaneTopologyCache {
            session_name: "s".to_owned(),
            produced_at_ms,
            writer: None,
            focused_pane: None,
            clients: Some(TopologyClients {
                human_clients: None,
                viewed_panes: None,
                views,
            }),
            clients_withheld: withheld,
            panes: Vec::new(),
        };
        atomic::write_temp_then_rename_cache(&pane_topology_cache_path(&runtime), &cache).unwrap();
    };
    let disk = crate::diag::DiagSink::disabled();
    let mut producer = PaneProducer::seeded(&runtime, "s");

    // 1. remember_focus at sent_at_ms > produced_at_ms must not be reverted by an older
    //    pane-topology.json on the next due 1 Hz cached refresh, while clocks and modes still
    //    refresh from disk.
    let older_topo_ms = now.saturating_sub(2_000);
    let focus_sent_ms = now.saturating_sub(1_000);
    producer.remember_focus(
        &runtime,
        &[(focus_sent_ms, vec![id_b.clone()])],
        None,
        &disk,
    );
    write_topology(
        older_topo_ms,
        vec![TopologyClientView {
            client_id: 1,
            pane_id: ZellijPaneId::Terminal(1),
        }],
        false,
    );
    write_client_input(&runtime, "s", 1, 5_000).unwrap();
    write_client_mode(&runtime, "s", 1, "tmux", 5_000).unwrap();

    let after_focus = producer
        .tick_with(
            &runtime,
            MuxName::Zellij,
            "s",
            None,
            None,
            &disk,
            &mut |_, _| panic!("fresh prior must not list panes"),
            &|_, _| panic!("healthy Zellij must refresh from disk"),
            &|_| None,
        )
        .unwrap();
    assert_eq!(
        after_focus.work_panes().collect::<Vec<_>>(),
        vec![&id_b],
        "older topology cache must not revert newer remember_focus work pane"
    );
    assert_eq!(
        after_focus.presence.as_ref().unwrap().last_input_ms,
        Some(5_000)
    );
    assert_eq!(
        after_focus.client_modes,
        vec![ClientRoomMode {
            client_id: client_1.clone(),
            mode: RoomMode::Prefix,
        }]
    );

    // 2. A live sample_presence read (when cache is withheld) records live_presence_at_ms. A
    //    subsequent older pane-topology.json (produced_at_ms < live_at_ms) must keep the live
    //    client_views, human_clients, work_panes, and client_2's prior input clock while refreshing
    //    client_1's disk clock, mode, and sampled_at_ms.
    let live_at_ms = now;
    write_topology(older_topo_ms, Vec::new(), true);
    producer.presence_probed_at_ms = None;
    Arc::make_mut(producer.prior.as_mut().unwrap())
        .presence
        .as_mut()
        .unwrap()
        .sampled_at_ms = 1;
    let live_views = vec![
        ClientPaneView {
            client_id: client_1.clone(),
            pane_id: id_b.clone(),
        },
        ClientPaneView {
            client_id: client_2.clone(),
            pane_id: id_b.clone(),
        },
    ];
    let live_sample = PresenceSample {
        human_clients: 2,
        last_input_ms: Some(6_000),
        client_input_ms: BTreeMap::from([(client_1.clone(), 5_500), (client_2.clone(), 6_000)]),
        client_views: live_views.clone(),
        sampled_at_ms: live_at_ms,
    };
    let after_live = producer
        .tick_with(
            &runtime,
            MuxName::Zellij,
            "s",
            None,
            None,
            &disk,
            &mut |_, _| panic!("fresh prior must not list panes"),
            &|_, _| Some((live_sample.clone(), Vec::new())),
            &|_| None,
        )
        .unwrap();
    assert_eq!(after_live.presence.as_ref().unwrap().human_clients, 2);

    // Now write an older non-withheld cache (produced_at_ms < live_at_ms) with
    // only client_1 on pane_a, plus newer disk input/mode for client_1.
    write_topology(
        live_at_ms.saturating_sub(500),
        vec![TopologyClientView {
            client_id: 1,
            pane_id: ZellijPaneId::Terminal(1),
        }],
        false,
    );
    write_client_input(&runtime, "s", 1, 8_000).unwrap();
    write_client_mode(&runtime, "s", 1, "pane", 8_000).unwrap();
    producer.presence_probed_at_ms = None;
    Arc::make_mut(producer.prior.as_mut().unwrap())
        .presence
        .as_mut()
        .unwrap()
        .sampled_at_ms = 1;

    let merged = producer
        .tick_with(
            &runtime,
            MuxName::Zellij,
            "s",
            None,
            None,
            &disk,
            &mut |_, _| panic!("fresh prior must not list panes"),
            &|_, _| panic!("healthy Zellij must refresh from disk without live sample"),
            &|_| None,
        )
        .unwrap();
    let merged_presence = merged.presence.as_ref().unwrap();
    assert_eq!(
        merged_presence.client_views, live_views,
        "older cache must preserve newer live client_views"
    );
    assert_eq!(merged_presence.human_clients, 2);
    assert_eq!(
        merged_presence.client_input_ms,
        BTreeMap::from([(client_1.clone(), 8_000), (client_2.clone(), 6_000)]),
        "older cache refreshes cached client input while preserving missing live client input"
    );
    assert_eq!(merged_presence.last_input_ms, Some(8_000));
    assert!(merged_presence.sampled_at_ms >= live_at_ms);
    assert_eq!(
        merged.client_modes,
        vec![ClientRoomMode {
            client_id: client_1.clone(),
            mode: RoomMode::Pane,
        }]
    );
    assert_eq!(merged.work_panes().collect::<Vec<_>>(), vec![&id_b]);

    // 3. A newer pane-topology.json (produced_at_ms >= live_at_ms) takes effect and updates
    //    client_views, human_clients, and work_panes.
    write_topology(
        live_at_ms + 100,
        vec![TopologyClientView {
            client_id: 1,
            pane_id: ZellijPaneId::Terminal(1),
        }],
        false,
    );
    producer.presence_probed_at_ms = None;
    Arc::make_mut(producer.prior.as_mut().unwrap())
        .presence
        .as_mut()
        .unwrap()
        .sampled_at_ms = 1;

    let newer = producer
        .tick_with(
            &runtime,
            MuxName::Zellij,
            "s",
            None,
            None,
            &disk,
            &mut |_, _| panic!("fresh prior must not list panes"),
            &|_, _| panic!("healthy Zellij must refresh from disk"),
            &|_| None,
        )
        .unwrap();
    let newer_presence = newer.presence.as_ref().unwrap();
    assert_eq!(newer_presence.human_clients, 1);
    assert_eq!(
        newer_presence.client_views,
        vec![ClientPaneView {
            client_id: client_1,
            pane_id: id_a.clone(),
        }]
    );
    assert_eq!(newer.work_panes().collect::<Vec<_>>(), vec![&id_a]);
}

#[test]
fn zellij_presence_reprobe_falls_back_to_live_sample_when_unhealthy_or_cache_unusable() {
    use crate::mux::zellij::pane_topology::{
        PaneTopologyCache, TopologyClientView, TopologyClients, ZellijPaneId,
        pane_topology_cache_path,
    };
    use crate::sidebar::cache::{PresenceStamp, presence_stamp_path};

    enum Case {
        Unstamped,
        StaleStamp,
        MissingTopology,
        StaleTopology,
        ClientsAbsent,
        ClientsWithheld,
        TmuxWithFreshStamp,
    }
    let cases = [
        ("unstamped", Case::Unstamped, MuxName::Zellij),
        ("stale_stamp", Case::StaleStamp, MuxName::Zellij),
        ("missing_topology", Case::MissingTopology, MuxName::Zellij),
        ("stale_topology", Case::StaleTopology, MuxName::Zellij),
        ("clients_absent", Case::ClientsAbsent, MuxName::Zellij),
        ("clients_withheld", Case::ClientsWithheld, MuxName::Zellij),
        ("tmux_fresh_stamp", Case::TmuxWithFreshStamp, MuxName::Tmux),
    ];
    let stale_ms =
        unix_now_ms().saturating_sub(crate::mux::PRESENCE_STAMP_FRESH.as_millis() as u64 + 10);
    let mut results = Vec::new();
    for (name, case, mux) in cases {
        let dir = tempfile::tempdir().unwrap();
        let runtime = crate::RuntimePaths::under(
            crate::WorkspaceId::from_project_root(dir.path()),
            dir.path(),
        )
        .unwrap();
        runtime.ensure_dirs().unwrap();
        let now = unix_now_ms();
        match case {
            Case::Unstamped => {}
            Case::StaleStamp => {
                atomic::write_temp_then_rename_cache(
                    &presence_stamp_path(&runtime),
                    &PresenceStamp {
                        written_at_ms: stale_ms,
                        mux: Some(mux),
                        session_name: Some("s".into()),
                    },
                )
                .unwrap();
            }
            _ => crate::sidebar::cache::write_presence_stamp(&runtime, mux, Some("s")),
        }
        let default_clients = Some(TopologyClients {
            human_clients: None,
            viewed_panes: None,
            views: vec![TopologyClientView {
                client_id: 1,
                pane_id: ZellijPaneId::Terminal(1),
            }],
        });
        let topology = match case {
            Case::MissingTopology => None,
            Case::StaleTopology => Some(PaneTopologyCache {
                session_name: "s".into(),
                produced_at_ms: stale_ms,
                writer: None,
                focused_pane: None,
                clients: default_clients,
                clients_withheld: false,
                panes: Vec::new(),
            }),
            Case::ClientsAbsent => Some(PaneTopologyCache {
                session_name: "s".into(),
                produced_at_ms: now,
                writer: None,
                focused_pane: None,
                clients: None,
                clients_withheld: false,
                panes: Vec::new(),
            }),
            Case::ClientsWithheld => Some(PaneTopologyCache {
                session_name: "s".into(),
                produced_at_ms: now,
                writer: None,
                focused_pane: None,
                clients: default_clients,
                clients_withheld: true,
                panes: Vec::new(),
            }),
            _ => Some(PaneTopologyCache {
                session_name: "s".into(),
                produced_at_ms: now,
                writer: None,
                focused_pane: None,
                clients: default_clients,
                clients_withheld: false,
                panes: Vec::new(),
            }),
        };
        if let Some(cache) = topology {
            atomic::write_temp_then_rename_cache(&pane_topology_cache_path(&runtime), &cache)
                .unwrap();
        }
        let mut prior = frame(vec![pane("terminal_1", None, Some("/repo"))]);
        prior.produced_at_ms = now + 60_000;
        prior.presence = Some(presence_sample(1, Some(1_000), 1));
        atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &prior).unwrap();
        let mut producer = PaneProducer::seeded(&runtime, "s");
        let calls = std::cell::Cell::new(0);
        let live_sample = presence_sample(1, Some(9_000), now);
        let frame = producer
            .tick_with(
                &runtime,
                mux,
                "s",
                None,
                None,
                &crate::diag::DiagSink::disabled(),
                &mut |_, _| panic!("{name}: fresh prior must not list panes"),
                &|_, _| {
                    calls.set(calls.get() + 1);
                    Some((live_sample.clone(), Vec::new()))
                },
                &|_| None,
            )
            .unwrap();
        results.push((
            name,
            calls.get(),
            frame.presence.as_ref().unwrap().last_input_ms,
        ));
    }
    assert_eq!(
        results,
        vec![
            ("unstamped", 1, Some(9_000)),
            ("stale_stamp", 1, Some(9_000)),
            ("missing_topology", 1, Some(9_000)),
            ("stale_topology", 1, Some(9_000)),
            ("clients_absent", 1, Some(9_000)),
            ("clients_withheld", 1, Some(9_000)),
            ("tmux_fresh_stamp", 1, Some(9_000)),
        ]
    );
}

#[cfg(target_os = "linux")]
mod terminal_typing {
    use super::*;
    use crate::mux::typing::TypingRecord;
    use std::cell::Cell;
    use std::os::unix::fs::MetadataExt;

    struct Fixture {
        _dir: tempfile::TempDir,
        runtime: crate::RuntimePaths,
        producer: PaneProducer,
        ttys: HashMap<PaneId, PathBuf>,
        sample: PresenceSample,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let runtime = crate::RuntimePaths::under(
                crate::WorkspaceId::from_project_root(dir.path()),
                dir.path(),
            )
            .unwrap();
            runtime.ensure_dirs().unwrap();
            let mut prior = frame(vec![
                pane("terminal_1", None, None),
                pane("terminal_2", None, None),
            ]);
            prior.produced_at_ms = unix_now_ms() + 60_000;
            prior.client_views = prior
                .pane_states()
                .enumerate()
                .map(|(i, pane)| ClientPaneView {
                    client_id: MuxClientId::Zellij(u32::try_from(i).unwrap() + 1),
                    pane_id: pane.pane_id.clone(),
                })
                .collect();
            prior.viewed_panes = prior
                .client_views
                .iter()
                .map(|c| c.pane_id.clone())
                .collect();
            prior.focused_pane = Some(prior.viewed_panes[0].clone());
            prior.client_view_fresh = true;
            let sample = PresenceSample {
                client_views: prior.client_views.clone(),
                ..presence_sample(2, None, prior.produced_at_ms)
            };
            prior.presence = Some(sample.clone());
            let ttys = prior
                .pane_states()
                .map(|pane| {
                    let path = dir.path().join(pane.pane_id.raw());
                    std::fs::write(&path, b"").unwrap();
                    (pane.pane_id.clone(), path)
                })
                .collect();
            atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &prior).unwrap();
            let fixture = Self {
                producer: PaneProducer::seeded(&runtime, "s"),
                _dir: dir,
                runtime,
                ttys,
                sample,
            };
            fixture.input(100);
            fixture
        }

        fn input(&self, seconds: u64) {
            for path in self.ttys.values() {
                std::fs::File::open(path)
                    .unwrap()
                    .set_times(
                        std::fs::FileTimes::new()
                            .set_accessed(std::time::UNIX_EPOCH + Duration::from_secs(seconds)),
                    )
                    .unwrap();
            }
        }

        fn tick(&mut self, sample: &PresenceSample, reads: &Cell<usize>) -> Arc<PaneFrame> {
            self.producer
                .tick_with(
                    &self.runtime,
                    MuxName::Zellij,
                    "s",
                    None,
                    None,
                    &crate::diag::DiagSink::disabled(),
                    &mut |_, _| panic!("fresh prior must not list panes"),
                    &|_, _| {
                        reads.set(reads.get() + 1);
                        Some((sample.clone(), Vec::new()))
                    },
                    &|pane| self.ttys.get(&pane.pane_id).cloned(),
                )
                .unwrap()
        }

        fn record(&self) -> serde_json::Value {
            serde_json::to_value(TypingRecord::load(&self.runtime)).unwrap()
        }
    }

    #[test]
    fn ticks_baseline_then_leave_unchanged_records_and_frames_unwritten() {
        let mut fixture = Fixture::new();
        let reads = Cell::new(0);
        let sample = fixture.sample.clone();
        let frame_bytes = std::fs::read(fixture.runtime.pane_frame_path()).unwrap();
        fixture.tick(&sample, &reads);
        assert_eq!(
            (
                fixture.record()["panes"]["zellij:terminal_1"]["atime_s"].as_u64(),
                reads.get()
            ),
            (Some(100), 0)
        );
        let record_path = fixture.runtime.typing_path();
        let inode = std::fs::metadata(&record_path).unwrap().ino();
        fixture.tick(&sample, &reads);
        assert_eq!(std::fs::metadata(record_path).unwrap().ino(), inode);
        assert_eq!(
            reads.get(),
            0,
            "unchanged atimes need no direct client read"
        );
        assert_eq!(
            std::fs::read(fixture.runtime.pane_frame_path()).unwrap(),
            frame_bytes
        );
    }

    #[test]
    fn pending_advances_share_one_post_stat_read_and_departure_never_counts() {
        let mut fixture = Fixture::new();
        let reads = Cell::new(0);
        let mut sample = fixture.sample.clone();
        let prior = fixture.tick(&sample, &reads);
        fixture.input(200);
        sample.client_input_ms = sample
            .client_views
            .iter()
            .map(|client| (client.client_id.clone(), 200_000))
            .collect();
        sample.last_input_ms = Some(200_000);
        fixture.tick(&sample, &reads);
        let record = fixture.record();
        assert_eq!(
            (
                reads.get(),
                record["panes"]["zellij:terminal_1"]["input_ms"].as_u64(),
                record["panes"]["zellij:terminal_2"]["input_ms"].as_u64()
            ),
            (1, Some(200_000), Some(200_000))
        );
        fixture.input(300);
        let departed = PresenceSample {
            client_views: Vec::new(),
            ..sample
        };
        let returned = fixture.tick(&departed, &reads);
        let record = fixture.record();
        assert_eq!(reads.get(), 2);
        for pane in ["zellij:terminal_1", "zellij:terminal_2"] {
            assert_eq!(record["panes"][pane]["atime_s"], 300);
            assert_eq!(record["panes"][pane]["input_ms"], 200_000);
        }
        let published: PaneFrame =
            serde_json::from_slice(&std::fs::read(fixture.runtime.pane_frame_path()).unwrap())
                .unwrap();
        assert_eq!(returned.presence, Some(departed.clone()));
        assert_eq!(published.presence, Some(departed));
        assert_eq!(published.client_views, prior.client_views);
        assert_eq!(published.viewed_panes, prior.viewed_panes);
        assert_eq!(published.focused_pane, prior.focused_pane);
        assert_eq!(published.client_view_fresh, prior.client_view_fresh);
        assert_eq!(published.topology_stamp_ms, prior.topology_stamp_ms);
    }

    #[test]
    fn pending_advances_still_corroborate_via_live_sample_on_healthy_zellij() {
        use crate::mux::zellij::pane_topology::{
            PaneTopologyCache, TopologyClientView, TopologyClients, ZellijPaneId,
            write_pane_topology_cache,
        };
        let mut fixture = Fixture::new();
        let mut prior = (*fixture.producer.prior.as_ref().unwrap().as_ref()).clone();
        prior.presence.as_mut().unwrap().sampled_at_ms = 1;
        atomic::write_temp_then_rename_cache(&fixture.runtime.pane_frame_path(), &prior).unwrap();
        fixture.producer = PaneProducer::seeded(&fixture.runtime, "s");
        let now = unix_now_ms();
        crate::sidebar::cache::write_presence_stamp(&fixture.runtime, MuxName::Zellij, Some("s"));
        write_pane_topology_cache(
            &fixture.runtime,
            &PaneTopologyCache {
                session_name: "s".to_owned(),
                produced_at_ms: now,
                writer: None,
                focused_pane: None,
                clients: Some(TopologyClients {
                    human_clients: None,
                    viewed_panes: None,
                    views: vec![
                        TopologyClientView {
                            client_id: 1,
                            pane_id: ZellijPaneId::Terminal(1),
                        },
                        TopologyClientView {
                            client_id: 2,
                            pane_id: ZellijPaneId::Terminal(2),
                        },
                    ],
                }),
                clients_withheld: false,
                panes: Vec::new(),
            },
        )
        .unwrap();
        let reads = Cell::new(0);
        let mut sample = fixture.sample.clone();
        let refreshed = fixture.tick(&sample, &reads);
        assert_eq!(
            reads.get(),
            0,
            "due cached refresh must not invoke live sample_presence"
        );
        assert!(
            refreshed.presence.as_ref().unwrap().sampled_at_ms >= now,
            "first tick must execute the due cached refresh"
        );
        fixture.input(200);
        sample.client_input_ms = sample
            .client_views
            .iter()
            .map(|client| (client.client_id.clone(), 200_000))
            .collect();
        sample.last_input_ms = Some(200_000);
        fixture.tick(&sample, &reads);
        assert_eq!(
            reads.get(),
            1,
            "pending tty atime advance must corroborate via live sample_presence even on healthy Zellij"
        );
    }

    #[test]
    fn older_cached_topology_does_not_revert_live_observe_typing_views() {
        use crate::mux::zellij::pane_topology::{
            PaneTopologyCache, TopologyClientView, TopologyClients, ZellijPaneId,
            write_client_input, write_client_mode, write_pane_topology_cache,
        };
        use crate::pane::{ClientRoomMode, RoomMode};

        let mut fixture = Fixture::new();
        let now = unix_now_ms();
        let older_topo_ms = now.saturating_sub(2_000);
        let in_tab = |raw: &str| crate::pane::PaneRef {
            view_id: Some("tab_0".to_owned()),
            ..pane(raw, None, None)
        };
        let mut prior = frame(vec![in_tab("terminal_1"), in_tab("terminal_2")]);
        prior.produced_at_ms = now + 60_000;
        prior.client_views = fixture.sample.client_views.clone();
        prior.viewed_panes = prior
            .client_views
            .iter()
            .map(|c| c.pane_id.clone())
            .collect();
        prior.focused_pane = Some(prior.viewed_panes[0].clone());
        prior.client_view_fresh = true;
        prior.presence = Some(fixture.sample.clone());
        atomic::write_temp_then_rename_cache(&fixture.runtime.pane_frame_path(), &prior).unwrap();
        fixture.producer = PaneProducer::seeded(&fixture.runtime, "s");
        let pane_1 = PaneId::from_parts(MuxName::Zellij, "terminal_1");
        let pane_2 = PaneId::from_parts(MuxName::Zellij, "terminal_2");
        let client_1 = MuxClientId::Zellij(1);
        let client_2 = MuxClientId::Zellij(2);

        crate::sidebar::cache::write_presence_stamp(&fixture.runtime, MuxName::Zellij, Some("s"));
        write_pane_topology_cache(
            &fixture.runtime,
            &PaneTopologyCache {
                session_name: "s".to_owned(),
                produced_at_ms: older_topo_ms,
                writer: None,
                focused_pane: None,
                clients: Some(TopologyClients {
                    human_clients: None,
                    viewed_panes: None,
                    views: vec![TopologyClientView {
                        client_id: 1,
                        pane_id: ZellijPaneId::Terminal(1),
                    }],
                }),
                clients_withheld: false,
                panes: Vec::new(),
            },
        )
        .unwrap();

        let reads = Cell::new(0);
        let baseline = fixture.sample.clone();
        fixture.tick(&baseline, &reads);
        assert_eq!(reads.get(), 0);

        // Advance tty atime so observe_typing corroborates via live sample
        // reporting both clients now on terminal_2 at sampled_at_ms > older_topo_ms.
        fixture.input(200);
        let live_views = vec![
            ClientPaneView {
                client_id: client_1.clone(),
                pane_id: pane_2.clone(),
            },
            ClientPaneView {
                client_id: client_2.clone(),
                pane_id: pane_2.clone(),
            },
        ];
        let live_sample = PresenceSample {
            human_clients: 2,
            last_input_ms: Some(200_000),
            client_input_ms: BTreeMap::from([
                (client_1.clone(), 200_000),
                (client_2.clone(), 190_000),
            ]),
            client_views: live_views.clone(),
            sampled_at_ms: now,
        };
        let corroborated = fixture.tick(&live_sample, &reads);
        assert_eq!(reads.get(), 1);
        assert_eq!(
            corroborated.presence.as_ref().unwrap().client_views,
            live_views
        );

        // Next due 1 Hz tick reads the still-older pane-topology.json (which
        // only lists client 1 on terminal_1), plus refreshed disk input/mode
        // for client 1: live client_views and work_panes must stay on terminal_2.
        write_client_input(&fixture.runtime, "s", 1, 210_000).unwrap();
        write_client_mode(&fixture.runtime, "s", 1, "tmux", 210_000).unwrap();
        fixture.producer.presence_probed_at_ms = None;
        Arc::make_mut(fixture.producer.prior.as_mut().unwrap())
            .presence
            .as_mut()
            .unwrap()
            .sampled_at_ms = 1;
        let after_older_cache = fixture.tick(&live_sample, &reads);
        assert_eq!(
            reads.get(),
            1,
            "due cached refresh must not call live sample"
        );
        let presence = after_older_cache.presence.as_ref().unwrap();
        assert_eq!(presence.client_views, live_views);
        assert_eq!(presence.human_clients, 2);
        assert_eq!(
            presence.client_input_ms,
            BTreeMap::from([(client_1.clone(), 210_000), (client_2, 190_000)])
        );
        assert_eq!(presence.last_input_ms, Some(210_000));
        assert_eq!(
            after_older_cache.client_modes,
            vec![ClientRoomMode {
                client_id: client_1.clone(),
                mode: RoomMode::Prefix,
            }]
        );
        assert_eq!(
            after_older_cache.work_panes().collect::<Vec<_>>(),
            vec![&pane_2]
        );

        // A newer pane-topology.json (produced_at_ms >= live_at_ms) takes effect.
        write_pane_topology_cache(
            &fixture.runtime,
            &PaneTopologyCache {
                session_name: "s".to_owned(),
                produced_at_ms: now + 100,
                writer: None,
                focused_pane: None,
                clients: Some(TopologyClients {
                    human_clients: None,
                    viewed_panes: None,
                    views: vec![TopologyClientView {
                        client_id: 1,
                        pane_id: ZellijPaneId::Terminal(1),
                    }],
                }),
                clients_withheld: false,
                panes: Vec::new(),
            },
        )
        .unwrap();
        fixture.producer.presence_probed_at_ms = None;
        Arc::make_mut(fixture.producer.prior.as_mut().unwrap())
            .presence
            .as_mut()
            .unwrap()
            .sampled_at_ms = 1;
        let after_newer_cache = fixture.tick(&live_sample, &reads);
        assert_eq!(reads.get(), 1);
        assert_eq!(
            after_newer_cache.presence.as_ref().unwrap().human_clients,
            1
        );
        assert_eq!(
            after_newer_cache.presence.as_ref().unwrap().client_views,
            vec![ClientPaneView {
                client_id: client_1,
                pane_id: pane_1.clone(),
            }]
        );
        assert_eq!(
            after_newer_cache.work_panes().collect::<Vec<_>>(),
            vec![&pane_1]
        );
    }

    #[test]
    fn absent_entries_survive_live_input_or_exclusion_but_expired_entries_drop() {
        let mut fixture = Fixture::new();
        let mut entries = serde_json::Map::new();
        for (name, input, quiet) in [
            ("input", Some(unix_now_ms() + 60_000), 0),
            ("quiet", None, unix_now_ms() + 60_000),
            ("expired", Some(1), 1),
        ] {
            entries.insert(
                format!("zellij:{name}"),
                serde_json::json!({
                    "tty": null, "atime_s": 1, "viewers": [],
                    "quiet_until_ms": quiet, "input_ms": input
                }),
            );
        }
        atomic::write_temp_then_rename_cache(
            &fixture.runtime.typing_path(),
            &serde_json::json!({"panes": entries}),
        )
        .unwrap();
        fixture.tick(&fixture.sample.clone(), &Cell::new(0));
        let record = fixture.record();
        assert!(record["panes"].get("zellij:input").is_some());
        assert!(record["panes"].get("zellij:quiet").is_some());
        assert!(record["panes"].get("zellij:expired").is_none());
    }

    #[test]
    fn pending_client_reads_leave_the_typing_lock_available() {
        let mut fixture = Fixture::new();
        let sample = fixture.sample.clone();
        fixture.tick(&sample, &Cell::new(0));
        fixture.input(200);
        let lock_available = Cell::new(false);
        fixture
            .producer
            .tick_with(
                &fixture.runtime,
                MuxName::Zellij,
                "s",
                None,
                None,
                &crate::diag::DiagSink::disabled(),
                &mut |_, _| panic!("fresh prior must not list panes"),
                &|_, _| {
                    lock_available.set(TypingRecord::update(&fixture.runtime, |_| {}).is_ok());
                    Some((sample.clone(), Vec::new()))
                },
                &|pane| fixture.ttys.get(&pane.pane_id).cloned(),
            )
            .unwrap();
        assert!(
            lock_available.get(),
            "client read must not exclude pane-write stamps"
        );
    }

    #[test]
    fn tty_resolution_is_reused_until_the_pane_pid_changes() {
        let mut fixture = Fixture::new();
        let sample = fixture.sample.clone();
        let resolutions = Cell::new(0);
        for _ in 0..2 {
            fixture
                .producer
                .tick_with(
                    &fixture.runtime,
                    MuxName::Zellij,
                    "s",
                    None,
                    None,
                    &crate::diag::DiagSink::disabled(),
                    &mut |_, _| panic!("fresh prior must not list panes"),
                    &|_, _| Some((sample.clone(), Vec::new())),
                    &|pane| {
                        resolutions.set(resolutions.get() + 1);
                        fixture.ttys.get(&pane.pane_id).cloned()
                    },
                )
                .unwrap();
        }
        assert_eq!(
            resolutions.get(),
            2,
            "unchanged pids reuse both tty resolutions"
        );
        let frame = Arc::make_mut(fixture.producer.prior.as_mut().unwrap());
        first_mut(frame).current.pid = Some(u32::MAX);
        first_mut(frame).current.command = Some("rimz sidebar serve".into());
        fixture
            .producer
            .tick_with(
                &fixture.runtime,
                MuxName::Zellij,
                "s",
                None,
                None,
                &crate::diag::DiagSink::disabled(),
                &mut |_, _| panic!("fresh prior must not list panes"),
                &|_, _| Some((sample.clone(), Vec::new())),
                &|pane| {
                    resolutions.set(resolutions.get() + 1);
                    fixture.ttys.get(&pane.pane_id).cloned()
                },
            )
            .unwrap();
        assert_eq!(resolutions.get(), 3, "only the changed pid is re-resolved");
    }
}

#[test]
fn focus_on_a_pane_the_frame_lacks_waits_for_the_next_produced_frame() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = crate::RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    let in_tab = |raw: &str, command: &str| crate::pane::PaneRef {
        view_id: Some("tab_0".to_owned()),
        ..pane(raw, Some(command), Some("/repo"))
    };
    let [s, a, b, c] = [
        in_tab("terminal_0", "rimz-sidebar"),
        in_tab("terminal_1", "zsh"),
        in_tab("terminal_2", "zsh"),
        in_tab("terminal_3", "zsh"),
    ];
    let ids = [&s, &a, &b, &c].map(|pane| pane.pane_id.clone());
    let disk = crate::diag::DiagSink::disabled();
    let mut prior =
        crate::sidebar::frame::assemble_frame(vec![s.clone(), a.clone()], unix_now_ms(), "s");
    prior.produced_at_ms = unix_now_ms() + 60_000;
    let mut producer = PaneProducer::seeded(&runtime, "s");
    producer.seed_test_frame(Some(Arc::new(prior)));
    // B was split from A and the user went to the sidebar; C is named but
    // never listed.
    let events = [
        (10, vec![ids[1].clone(), ids[2].clone()]),
        (11, vec![ids[2].clone(), ids[0].clone()]),
        (12, vec![ids[3].clone()]),
    ];
    producer.remember_focus(&runtime, &events, None, &disk);
    let produced = |listed: Vec<crate::pane::PaneRef>| {
        move |_: &mut FrameContext<'_>, prior: Option<&PaneFrame>| {
            let client = ClientPaneView {
                client_id: MuxClientId::Zellij(1),
                pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_0"),
            };
            let now = unix_now_ms();
            let (frame, _) = crate::sidebar::frame::assemble_frame_from_inputs(FrameInputs {
                panes: listed.clone(),
                views: Vec::new(),
                positions: Vec::new(),
                produced_at_ms: now,
                observed_at_ms: now,
                session_name: "s".to_owned(),
                session_focus: None,
                client_viewed: &[],
                client_views: std::slice::from_ref(&client),
                client_view_at_ms: now,
                client_view_fresh: true,
                client_sample_withheld: false,
                prior,
            });
            Ok(Accepted::Fresh(frame))
        }
    };
    let tick = |producer: &mut PaneProducer,
                produce: &mut dyn FnMut(
        &mut FrameContext<'_>,
        Option<&PaneFrame>,
    ) -> Result<Accepted>| {
        producer
            .tick_with(
                &runtime,
                MuxName::Zellij,
                "s",
                None,
                None,
                &disk,
                produce,
                &|_, _| None,
                &|_| None,
            )
            .unwrap()
    };
    let remembered = |frame: &PaneFrame| frame.work_panes().cloned().collect::<Vec<_>>();

    let cached = tick(&mut producer, &mut |_, _| panic!("a fresh prior is reused"));
    assert_eq!(remembered(&cached), [ids[1].clone()], "cached: still A");
    let mut stale = (*cached).clone();
    stale.produced_at_ms = 1;
    producer.seed_test_frame(Some(Arc::new(stale.clone())));
    let held = tick(&mut producer, &mut |_, _| Ok(Accepted::Held(stale.clone())));
    assert_eq!(remembered(&held), [ids[1].clone()], "held: still A");

    let fresh = tick(
        &mut producer,
        &mut produced(vec![s.clone(), a.clone(), b.clone()]),
    );
    assert_eq!(remembered(&fresh), [ids[2].clone()], "produced: B");
    let published: PaneFrame =
        serde_json::from_slice(&std::fs::read(runtime.pane_frame_path()).unwrap()).unwrap();
    assert_eq!(remembered(&published), [ids[2].clone()], "published: B");

    let later = tick(&mut producer, &mut produced(vec![s, a, b, c]));
    assert_eq!(
        remembered(&later),
        [ids[2].clone()],
        "C was dropped once a produced frame lacked it"
    );
}

#[test]
fn client_samples_are_stamped_when_the_read_starts_and_withheld_frames_ignore_them() {
    let pane_at = |raw: &str| PaneId::from_parts(MuxName::Zellij, raw);
    let view = ClientView {
        clients: vec![ClientPaneView {
            client_id: MuxClientId::Zellij(1),
            pane_id: pane_at("terminal_2"),
        }],
        viewed_panes: vec![pane_at("terminal_2")],
        presence: ClientPresence::default(),
    };
    let read_started = std::cell::Cell::new(0);
    let (_, _, _, presence, _, _) = frame_client_view(None, None, MuxName::Tmux, || {
        read_started.set(unix_now_ms());
        std::thread::sleep(std::time::Duration::from_millis(5));
        Ok(view.clone())
    });
    let (sample, modes) = (presence.unwrap(), Vec::new());
    assert!(
        sample.sampled_at_ms <= read_started.get(),
        "stamped at the read's start"
    );

    let in_tab = |raw: &str| crate::pane::PaneRef {
        view_id: Some("tab_0".to_owned()),
        ..pane(raw, Some("zsh"), Some("/repo"))
    };
    let mut withheld = frame(vec![in_tab("terminal_1"), in_tab("terminal_2")]);
    withheld.client_sample_withheld = true;
    withheld.tabs[0].work_pane = Some(pane_at("terminal_1"));
    let sampled_at_ms = sample.sampled_at_ms;
    apply_presence_sample(&mut withheld, (sample, modes), sampled_at_ms);
    assert_eq!(
        withheld.work_panes().collect::<Vec<_>>(),
        [&pane_at("terminal_1")],
        "a withheld frame keeps its work pane"
    );
}

#[test]
fn forced_zellij_production_over_fresh_cache_with_clients_spawns_no_mux_commands() {
    use crate::mux::zellij::pane_topology::{
        PaneTopologyCache, PaneTopologyPane, TopologyClientView, TopologyClients, ZellijPaneId,
        pane_topology_cache_path,
    };

    let dir = tempfile::tempdir().unwrap();
    let runtime = crate::RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    let now = unix_now_ms();
    let prior_ms = now.saturating_sub(1_000);
    crate::sidebar::cache::write_presence_stamp(&runtime, MuxName::Zellij, Some("s"));

    let in_tab = |raw: &str, command: &str| crate::pane::PaneRef {
        view_id: Some("tab_0".to_owned()),
        ..pane(raw, Some(command), Some("/repo"))
    };
    let s = in_tab("terminal_0", "rimz-sidebar");
    let a = in_tab("terminal_1", "zsh");
    let b = in_tab("terminal_2", "zsh");
    let (own_id, id_a, id_b) = (s.pane_id.clone(), a.pane_id.clone(), b.pane_id.clone());
    let client = MuxClientId::Zellij(1);
    let mut prior = crate::sidebar::frame::assemble_frame(vec![s, a, b], prior_ms, "s");
    prior.client_views = vec![ClientPaneView {
        client_id: client.clone(),
        pane_id: id_a.clone(),
    }];
    prior.viewed_panes = vec![id_a.clone()];
    prior.focused_pane = Some(id_a);
    prior.client_view_fresh = true;
    atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &prior).unwrap();

    let topo_pane = |id: u64, command: &str| PaneTopologyPane {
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
        pane_cwd: Some("/repo".to_owned()),
        pane_pid: None,
        terminal_command: Some(command.to_owned()),
    };
    let cache = PaneTopologyCache {
        session_name: "s".to_owned(),
        produced_at_ms: now,
        writer: None,
        focused_pane: None,
        clients: Some(TopologyClients {
            human_clients: None,
            viewed_panes: None,
            views: vec![TopologyClientView {
                client_id: 1,
                pane_id: ZellijPaneId::Terminal(2),
            }],
        }),
        clients_withheld: false,
        panes: vec![
            topo_pane(0, "rimz-sidebar"),
            topo_pane(1, "zsh"),
            topo_pane(2, "zsh"),
        ],
    };
    atomic::write_temp_then_rename_cache(&pane_topology_cache_path(&runtime), &cache).unwrap();

    let mut producer = PaneProducer::seeded(&runtime, "s");
    let forks_before = crate::proc::testkit::spawn_count();
    let produced = producer
        .tick_with(
            &runtime,
            MuxName::Zellij,
            "s",
            Some(now),
            Some(&own_id),
            &crate::diag::DiagSink::disabled(),
            &mut |ctx, prior| ctx.produce(prior, None),
            &|_, _| panic!("forced Zellij production must not call sample_presence"),
            &|_| None,
        )
        .expect("forced production over fresh cache succeeds");
    assert_eq!(
        crate::proc::testkit::spawn_count() - forks_before,
        0,
        "forced Zellij production over a fresh cache carrying clients must not fork"
    );

    let expected_views = vec![ClientPaneView {
        client_id: client,
        pane_id: id_b.clone(),
    }];
    assert_eq!(produced.focused_pane, Some(id_b.clone()));
    assert_eq!(produced.viewed_panes, vec![id_b.clone()]);
    assert_eq!(produced.client_views, expected_views);
    assert!(produced.client_view_fresh);

    let published: PaneFrame =
        serde_json::from_slice(&std::fs::read(runtime.pane_frame_path()).unwrap()).unwrap();
    assert_eq!(published.focused_pane, Some(id_b.clone()));
    assert_eq!(published.viewed_panes, vec![id_b]);
    assert_eq!(published.client_views, expected_views);
    assert!(published.client_view_fresh);
    assert_eq!(published.client_view_at_ms, Some(now));
    assert_eq!(published.presence_views_at_ms, Some(now));
}

#[test]
fn presence_views_at_ms_uses_source_observation_time_and_clears_when_withheld() {
    let pane_a = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let view = ClientPaneView {
        client_id: MuxClientId::Zellij(1),
        pane_id: pane_a.clone(),
    };
    let mut frame = frame(vec![pane("terminal_1", None, None)]);
    let sample = PresenceSample {
        human_clients: 1,
        last_input_ms: None,
        client_input_ms: Default::default(),
        client_views: vec![view],
        sampled_at_ms: 9_000,
    };

    // Cached presence carries `sampled_at_ms = now` (9_000) for TTL, while
    // `view_at_ms` is the source observation time (4_000).
    apply_presence_sample(&mut frame, (sample.clone(), Vec::new()), 4_000);
    assert_eq!(frame.presence_views_at_ms, Some(4_000));

    // A withheld frame clears `presence_views_at_ms` so withheld views never
    // count as fresh visits.
    frame.client_sample_withheld = true;
    apply_presence_sample(&mut frame, (sample, Vec::new()), 9_000);
    assert_eq!(frame.presence_views_at_ms, None);
}
