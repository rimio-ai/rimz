use super::*;
use crate::ids::WorkspaceId;
use crate::sidebar::FRESH_PANE_GRACE;
use crate::utils::time::unix_now_ms;

#[test]
fn client_input_records_are_session_and_client_scoped() {
    let temp = tempfile::TempDir::new().unwrap();
    let runtime = RuntimePaths::under(
        crate::ids::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    let path = runtime.zellij_client_input_paths("room-a", 7).0;
    let mut observed = Vec::new();
    for (session, client) in [("room-a", 7), ("room-b", 7), ("room-a", 8)] {
        crate::disk::atomic::write_temp_then_rename_cache(
            &path,
            &serde_json::json!({
                "session_name": session, "client_id": client, "last_input_ms": 1_234,
            }),
        )
        .unwrap();
        observed.push(read_client_input_ms(&runtime, "room-a", 7));
    }
    assert_eq!(observed, [Some(1_234), None, None]);
}

#[test]
fn pane_topology_cache_freshness_honors_requested_floor() {
    let cache = PaneTopologyCache {
        session_name: "rimz-test".to_owned(),
        produced_at_ms: 100,
        writer: None,
        focused_pane: None,
        clients_withheld: false,
        clients: None,
        panes: Vec::new(),
    };

    assert!(pane_topology_cache_is_fresh(&cache, 101, Some(100)));
    assert!(!pane_topology_cache_is_fresh(&cache, 101, Some(101)));
}

#[test]
fn topology_listing_carries_native_tab_positions() {
    let cache: PaneTopologyCache = serde_json::from_value(serde_json::json!({
        "session_name": "rimz-test", "produced_at_ms": 42,
        "panes": [{"id": 7, "tab_position": 4}, {"id": 8, "tab_position": 4}]
    }))
    .unwrap();
    assert_eq!(
        cache
            .into_pane_listing("rimz-test".to_owned(), false, None)
            .positions,
        vec![("tab_4".to_owned(), 4)],
    );
}

#[test]
fn withheld_clients_marker_survives_cache_and_listing() {
    let mut payload = serde_json::json!({
        "session_name": "rimz-test",
        "produced_at_ms": 42,
        "panes": []
    });
    let old: PaneTopologyCache = serde_json::from_value(payload.clone()).unwrap();
    assert!(
        !old.clone()
            .into_pane_listing("rimz-test".to_owned(), false, None)
            .client_sample_withheld
    );
    assert!(
        serde_json::to_value(old)
            .unwrap()
            .get("clients_withheld")
            .is_none()
    );

    payload["clients_withheld"] = true.into();
    let cache: PaneTopologyCache = serde_json::from_value(payload.clone()).unwrap();
    assert_eq!(serde_json::to_value(&cache).unwrap(), payload);
    let listing = cache.into_pane_listing("rimz-test".to_owned(), false, None);
    assert!(listing.client_sample_withheld);
    assert!(listing.client_view.is_none());
    assert!(listing.session_focus.is_none());
}

#[test]
fn pane_topology_reap_floor_rejects_cache_older_than_fresh_pane_grace() {
    let now = unix_now_ms();
    let grace_ms = FRESH_PANE_GRACE.as_millis() as u64;
    let floor = now.saturating_sub(grace_ms);
    let old_cache = PaneTopologyCache {
        session_name: "rimz-test".to_owned(),
        produced_at_ms: floor.saturating_sub(1),
        writer: None,
        focused_pane: None,
        clients_withheld: false,
        clients: None,
        panes: Vec::new(),
    };
    let fresh_cache = PaneTopologyCache {
        produced_at_ms: floor,
        ..old_cache.clone()
    };

    assert!(!pane_topology_cache_is_fresh(&old_cache, now, Some(floor)));
    assert!(pane_topology_cache_is_fresh(&fresh_cache, now, Some(floor)));
}

#[test]
fn desired_presence_identity_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let desired = PresenceDesired {
        build: "wasm-build".to_owned(),
        config: "config-hash".to_owned(),
        recorded_at_ms: 42,
    };

    write_presence_desired(&runtime, &desired).unwrap();

    assert_eq!(read_presence_desired(&runtime), Some(desired));
}

fn test_pane(id: u64, tab_position: u64, title: &str) -> PaneTopologyPane {
    PaneTopologyPane {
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

#[test]
fn native_identity_enforces_exact_namespace_grammar() {
    let terminal = ZellijPaneId::Terminal(7);
    let plugin = ZellijPaneId::Plugin(7);
    assert_ne!(terminal, plugin);
    assert_eq!(PaneId::from(terminal).as_str(), "zellij:terminal_7");
    assert_eq!(PaneId::from(plugin).as_str(), "zellij:plugin_7");
    assert_eq!(terminal.action_target(), "terminal_7");
    assert_eq!(plugin.action_target(), "plugin_7");

    for invalid in [
        PaneId::from_parts(MuxName::Tmux, "%7"),
        PaneId::from_parts(MuxName::Zellij, "terminal_"),
        PaneId::from_parts(MuxName::Zellij, "terminal_7x"),
        PaneId::from_parts(MuxName::Zellij, "plugin_-1"),
        PaneId::from_parts(MuxName::Zellij, "terminal_18446744073709551616"),
    ] {
        assert!(ZellijPaneId::try_from(&invalid).is_err(), "{invalid}");
    }
}

#[test]
fn current_clients_override_conflicting_legacy_focus() {
    let mut cache = PaneTopologyCache {
        session_name: "rimz-test".to_owned(),
        produced_at_ms: 42,
        writer: None,
        focused_pane: Some(1),
        clients_withheld: false,
        clients: Some(TopologyClients {
            human_clients: None,
            viewed_panes: None,
            views: vec![TopologyClientView {
                client_id: 3,
                pane_id: ZellijPaneId::Terminal(2),
            }],
        }),
        panes: vec![test_pane(1, 0, "one"), test_pane(2, 0, "two")],
    };
    assert_eq!(
        cache.projected_session_focus(),
        Some(PaneId::from(ZellijPaneId::Terminal(2)))
    );

    cache.clients = None;
    assert_eq!(
        cache.projected_session_focus(),
        Some(PaneId::from(ZellijPaneId::Terminal(1)))
    );
}

/// The topology cache is a wire format shared with the
/// `rimz-presence-zellij` wasm plugin, which keeps its own deployment
/// lifetime: a running older plugin writes payloads this host must read, and
/// a newer plugin writes fields an older host must tolerate. Each row parses
/// a payload, re-serializes it, and checks every pointer survives the trip —
/// `None` meaning the key must not be emitted at all.
#[test]
fn topology_wire_format_survives_plugin_generation_skew() {
    use serde_json::{Value, json};

    /// Pointers into the re-serialized payload, each with the value it must
    /// carry — `None` when the key must not be emitted at all.
    type Pointers<'a> = &'a [(&'a str, Option<Value>)];

    let cases: &[(&str, &str, Pointers)] = &[
        (
            "a legacy payload leaves every optional absent",
            r#"{"session_name":"rimz-test","produced_at_ms":42,"panes":[{"id":7,"tab_position":0}]}"#,
            &[
                ("/focused_pane", None),
                ("/writer", None),
                ("/clients", None),
                ("/panes/0/pane_pid", None),
                ("/panes/0/pane_cwd", None),
                ("/panes/0/tab_viewed", None),
            ],
        ),
        (
            "a viewed tab round-trips",
            r#"{"session_name":"rimz-test","produced_at_ms":42,"panes":[{"id":7,"tab_position":0,"tab_viewed":true}]}"#,
            &[("/panes/0/tab_viewed", Some(json!(true)))],
        ),
        (
            "an unviewed tab omits the field",
            r#"{"session_name":"rimz-test","produced_at_ms":42,"panes":[{"id":7,"tab_position":0,"tab_viewed":false}]}"#,
            &[("/panes/0/tab_viewed", None)],
        ),
        (
            "the focused pane round-trips",
            r#"{"session_name":"rimz-test","produced_at_ms":42,"focused_pane":7,"panes":[]}"#,
            &[("/focused_pane", Some(json!(7)))],
        ),
        (
            "a writer without identity fields omits them",
            r#"{"session_name":"rimz-test","produced_at_ms":42,"writer":{"plugin_id":9,"loaded_at_ms":1000},"panes":[]}"#,
            &[
                ("/writer/plugin_id", Some(json!(9))),
                ("/writer/loaded_at_ms", Some(json!(1000))),
                ("/writer/build", None),
                ("/writer/config", None),
            ],
        ),
        (
            "a writer carrying build and config round-trips both",
            r#"{"session_name":"rimz-test","produced_at_ms":42,"writer":{"plugin_id":9,"loaded_at_ms":1000,"build":"wasm-build","config":"config-hash"},"panes":[]}"#,
            &[
                ("/writer/build", Some(json!("wasm-build"))),
                ("/writer/config", Some(json!("config-hash"))),
            ],
        ),
        (
            "clients round-trip, tagging each pane id with its namespace",
            r#"{"session_name":"rimz-test","produced_at_ms":42,"clients":{"human_clients":2,"viewed_panes":[7],"views":[{"client_id":3,"pane_id":{"kind":"terminal","id":7}},{"client_id":4,"pane_id":{"kind":"plugin","id":9}}]},"panes":[]}"#,
            &[
                ("/clients/human_clients", Some(json!(2))),
                ("/clients/viewed_panes", Some(json!([7]))),
                ("/clients/views/0/pane_id/kind", Some(json!("terminal"))),
                ("/clients/views/1/pane_id/kind", Some(json!("plugin"))),
                ("/clients/views/1/pane_id/id", Some(json!(9))),
            ],
        ),
        (
            "a pane pid round-trips",
            r#"{"session_name":"rimz-test","produced_at_ms":42,"panes":[{"id":7,"tab_position":0,"pane_pid":707}]}"#,
            &[("/panes/0/pane_pid", Some(json!(707)))],
        ),
        (
            "a pane cwd round-trips",
            r#"{"session_name":"rimz-test","produced_at_ms":42,"panes":[{"id":7,"tab_position":0,"pane_command":"zsh","pane_cwd":"/repo/main"}]}"#,
            &[("/panes/0/pane_cwd", Some(json!("/repo/main")))],
        ),
        (
            "a retired focus-resolution field is dropped rather than echoed",
            r#"{"session_name":"rimz-test","produced_at_ms":42,"active_panes":{"0":7,"1":11},"panes":[]}"#,
            &[("/active_panes", None)],
        ),
    ];

    for (skew, payload, pointers) in cases {
        let cache: PaneTopologyCache =
            serde_json::from_str(payload).unwrap_or_else(|err| panic!("{skew}: {err}"));
        let encoded = serde_json::to_value(&cache).expect("topology serializes");
        for (pointer, expected) in *pointers {
            assert_eq!(
                encoded.pointer(pointer),
                expected.as_ref(),
                "{skew}: {pointer}"
            );
        }
    }
}

#[test]
fn client_view_derives_presence_from_distinct_views() {
    // Neither `human_clients` nor `viewed_panes` is published, so both
    // derive from `views` — and the repeated client_id counts once.
    let cache: PaneTopologyCache = serde_json::from_str(
        r#"{"session_name":"rimz-test","produced_at_ms":42,"clients":{"views":[
            {"client_id":3,"pane_id":{"kind":"terminal","id":7}},
            {"client_id":3,"pane_id":{"kind":"terminal","id":7}},
            {"client_id":4,"pane_id":{"kind":"plugin","id":9}}
        ]},"panes":[]}"#,
    )
    .expect("views-only topology parses");

    let view = cache
        .clients
        .expect("client sample")
        .into_client_view(|_| None);

    assert_eq!(view.presence.human_clients, 2);
    assert_eq!(
        view.viewed_panes,
        vec![PaneId::from(ZellijPaneId::Terminal(7))]
    );
}

#[test]
fn cached_client_view_joins_attached_clients_and_rejects_withheld_or_stale_cache() {
    use std::collections::BTreeMap;

    use super::super::ZellijBackend;
    use crate::mux::MuxBackend;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let now = unix_now_ms();
    let panes = vec![test_pane(7, 0, "zsh"), test_pane(8, 0, "zsh")];
    for (id, stamp) in [(1, 1_000), (2, 2_000), (99, 99_000)] {
        write_client_input(&runtime, "rimz-test", id, stamp).unwrap();
        write_client_mode(&runtime, "rimz-test", id, "tmux", stamp).unwrap();
    }
    let backend = ZellijBackend::default();

    assert!(backend.cached_client_view(&runtime, "rimz-test").is_none());

    let mut cache = PaneTopologyCache {
        session_name: "rimz-test".to_owned(),
        produced_at_ms: now,
        writer: None,
        focused_pane: None,
        clients: Some(TopologyClients {
            human_clients: None,
            viewed_panes: None,
            views: vec![
                TopologyClientView {
                    client_id: 1,
                    pane_id: ZellijPaneId::Terminal(7),
                },
                TopologyClientView {
                    client_id: 2,
                    pane_id: ZellijPaneId::Terminal(8),
                },
            ],
        }),
        clients_withheld: false,
        panes,
    };
    write_pane_topology_cache(&runtime, &cache).unwrap();

    let _ = take_reads();
    let (produced_at_ms, view) = backend
        .cached_client_view(&runtime, "rimz-test")
        .expect("fresh non-withheld cache produces a client view");
    assert_eq!(take_reads(), 1);
    assert_eq!(produced_at_ms, now);
    assert_eq!(view.presence.human_clients, 2);
    assert_eq!(
        view.presence.client_input_ms,
        BTreeMap::from([
            (MuxClientId::Zellij(1), 1_000),
            (MuxClientId::Zellij(2), 2_000),
        ])
    );
    assert_eq!(
        view.presence.client_modes,
        BTreeMap::from([
            (MuxClientId::Zellij(1), crate::pane::RoomMode::Prefix),
            (MuxClientId::Zellij(2), crate::pane::RoomMode::Prefix),
        ])
    );
    assert!(
        backend
            .cached_client_view(&runtime, "other-session")
            .is_none()
    );
    assert!(
        crate::mux::tmux::TmuxBackend::default()
            .cached_client_view(&runtime, "rimz-test")
            .is_none()
    );

    cache.clients = Some(TopologyClients {
        human_clients: None,
        viewed_panes: None,
        views: Vec::new(),
    });
    write_pane_topology_cache(&runtime, &cache).unwrap();
    let (detached_at, detached) = backend
        .cached_client_view(&runtime, "rimz-test")
        .expect("empty attached-client list stays Some");
    assert_eq!(detached_at, now);
    assert_eq!(detached.presence.human_clients, 0);
    assert!(detached.clients.is_empty());

    cache.clients = None;
    write_pane_topology_cache(&runtime, &cache).unwrap();
    assert!(backend.cached_client_view(&runtime, "rimz-test").is_none());

    cache.clients = Some(TopologyClients {
        human_clients: None,
        viewed_panes: None,
        views: vec![TopologyClientView {
            client_id: 1,
            pane_id: ZellijPaneId::Terminal(7),
        }],
    });
    cache.clients_withheld = true;
    write_pane_topology_cache(&runtime, &cache).unwrap();
    assert!(backend.cached_client_view(&runtime, "rimz-test").is_none());

    cache.clients_withheld = false;
    cache.produced_at_ms = now.saturating_sub(PRESENCE_STAMP_FRESH.as_millis() as u64 + 1);
    write_pane_topology_cache(&runtime, &cache).unwrap();
    assert!(backend.cached_client_view(&runtime, "rimz-test").is_none());

    // Clients-only deserialization skips `panes`: even malformed pane
    // entries still produce `(produced_at_ms, ClientView)` and count one
    // topology cache read.
    crate::disk::atomic::write_temp_then_rename_cache(
        &pane_topology_cache_path(&runtime),
        &serde_json::json!({
            "session_name": "rimz-test",
            "produced_at_ms": now,
            "clients": {
                "views": [
                    {"client_id": 1, "pane_id": {"kind":"terminal", "id": 7}}
                ]
            },
            "panes": [{"not_a_pane": true}]
        }),
    )
    .unwrap();
    let _ = take_reads();
    let (clients_only_at, clients_only_view) = backend
        .cached_client_view(&runtime, "rimz-test")
        .expect("clients-only cached read must skip deserializing panes");
    assert_eq!(take_reads(), 1);
    assert_eq!(clients_only_at, now);
    assert_eq!(clients_only_view.presence.human_clients, 1);
}

#[test]
fn fresh_pane_listing_survives_withheld_clients_and_rejects_stale_or_foreign_cache() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let now_ms: u64 = 200_000;
    let produced_at_ms = now_ms - 5_000;
    let mut cache = PaneTopologyCache {
        session_name: "room-a".to_owned(),
        produced_at_ms: now_ms.saturating_sub(PRESENCE_STAMP_FRESH.as_millis() as u64 + 1),
        writer: None,
        focused_pane: None,
        clients: Some(TopologyClients {
            human_clients: Some(1),
            viewed_panes: Some(vec![7]),
            views: vec![TopologyClientView {
                client_id: 3,
                pane_id: ZellijPaneId::Terminal(7),
            }],
        }),
        clients_withheld: false,
        panes: vec![PaneTopologyPane {
            id: 7,
            is_plugin: false,
            is_fullscreen: false,
            is_held: false,
            exited: false,
            is_suppressed: false,
            is_floating: false,
            tab_position: 0,
            tab_viewed: true,
            stable_tab_id: Some(0),
            tab_name: Some("tab-0".to_owned()),
            pane_columns: Some(80),
            pane_x: Some(0),
            title: Some("claude".to_owned()),
            pane_command: Some("claude".to_owned()),
            pane_cwd: None,
            pane_pid: None,
            terminal_command: Some("claude".to_owned()),
        }],
    };
    write_pane_topology_cache(&runtime, &cache).unwrap();
    assert!(PaneTopologyCache::fresh_pane_listing(&runtime, "room-a", now_ms).is_none());

    cache.produced_at_ms = produced_at_ms;
    cache.clients_withheld = true;
    write_pane_topology_cache(&runtime, &cache).unwrap();
    let listing = PaneTopologyCache::fresh_pane_listing(&runtime, "room-a", now_ms)
        .expect("fresh roster survives clients_withheld");
    assert!(!listing.authoritative);
    assert_eq!(listing.panes.len(), 1);
    assert_eq!(
        listing.panes[0].pane_id,
        PaneId::from(ZellijPaneId::Terminal(7))
    );
    assert!(PaneTopologyCache::fresh_pane_listing(&runtime, "room-b", now_ms).is_none());
}

#[test]
fn held_and_exited_tiled_panes_hold_cells_but_are_not_live() {
    let live = test_pane(1, 0, "sh");
    let held = PaneTopologyPane {
        is_held: true,
        ..test_pane(2, 0, "sh")
    };
    let exited = PaneTopologyPane {
        exited: true,
        ..test_pane(3, 0, "sh")
    };
    let plugin = PaneTopologyPane {
        is_plugin: true,
        ..test_pane(4, 0, "plugin")
    };
    let suppressed = PaneTopologyPane {
        is_suppressed: true,
        ..test_pane(5, 0, "sh")
    };
    let floating = PaneTopologyPane {
        is_floating: true,
        ..test_pane(6, 0, "sh")
    };

    assert!(live.is_terminal() && live.is_live_terminal());
    assert!(held.is_terminal() && !held.is_live_terminal());
    assert!(exited.is_terminal() && !exited.is_live_terminal());
    assert!(!plugin.is_terminal() && !plugin.is_live_terminal());
    assert!(!suppressed.is_terminal() && !suppressed.is_live_terminal());
    assert!(!floating.is_terminal() && !floating.is_live_terminal());
}
