use std::cell::RefCell;
use std::collections::BTreeMap;

use super::*;
use crate::policy::{self, KEEPALIVE_MS, POKE_FLOOR_MS};

#[derive(Clone)]
struct FakeHost {
    pids: BTreeMap<u32, u32>,
    pid_calls: RefCell<Vec<u32>>,
    telemetry: PluginTelemetry,
}

impl Default for FakeHost {
    fn default() -> Self {
        Self {
            pids: BTreeMap::new(),
            pid_calls: RefCell::new(Vec::new()),
            telemetry: PluginTelemetry {
                plugin_id: None,
                plugin_build: None,
                loaded_at_ms: 0,
                mem_pages: 12,
                uptime_ms: 0,
                commands_completed: 34,
                commands_succeeded: 34,
                stale_writer_rejections: 0,
                topology_failures: 0,
                other_failures: 0,
                zellij_version: "0.44.3".to_owned(),
                last_failure: None,
            },
        }
    }
}

impl Host for FakeHost {
    fn pane_pid(&self, pane_id: u32) -> Option<u32> {
        self.pid_calls.borrow_mut().push(pane_id);
        self.pids.get(&pane_id).copied()
    }

    fn telemetry(&self) -> PluginTelemetry {
        self.telemetry.clone()
    }
}

fn keymap(modes: &[&str]) -> wire::Keymap {
    serde_json::from_value(serde_json::json!({
        "report_modes":false,
        "commands":[
            ["sidebar","focus","--toggle","--session-name","session-1","--mux","zellij"],
            ["pane","zoom","--session-name","session-1","--mux","zellij"]
        ],
        "modes":modes.iter().map(|mode| serde_json::json!({
            "mode":mode,"clear":false,"binds":[
                {"key":"Alt p","steps":[{"run":0}]},
                {"key":"Alt g","steps":[{"run":1}]}
            ]
        })).collect::<Vec<_>>()
    }))
    .unwrap()
}

fn config() -> EngineConfig {
    EngineConfig {
        workspace_id: Some("workspace-1".to_owned()),
        session_name: Some("session-1".to_owned()),
        rimz_bin: Some("/bin/rimz".to_owned()),
        plugin_id: Some(9),
        client_id: Some(17),
        plugin_build: Some("wasm-build".to_owned()),
        plugin_config: Some("config-hash".to_owned()),
        keymap: Some(keymap(&[])),
        session_options: Vec::new(),
    }
}

#[test]
fn mode_changes_publish_per_client_unthrottled_even_when_topology_is_muted() {
    let host = FakeHost::default();
    let mut config = config();
    config.keymap.as_mut().unwrap().report_modes = true;
    let mut engine = Engine::new(0, config);
    let loaded = engine.on_load(0, &host);
    assert!(!reasons(&loaded).contains(&"mode"));
    assert!(engine.on_mode_update("tmux", 0).is_empty());
    let granted = engine.on_permission_granted(1, &host);
    assert!(
        reasons(&granted).contains(&"mode"),
        "grant clears a reused client's mode: {granted:?}"
    );
    let mut modes = Vec::new();
    engine.muted = true;
    for (mode, at) in [("tmux", 10), ("tmux", 10), ("resize", 10), ("locked", 10)] {
        for argv in run_commands(&engine.on_mode_update(mode, at)) {
            if let Some(index) = argv.iter().position(|arg| arg == "--mode") {
                modes.push((argv[index + 1].clone(), argv[argv.len() - 1].clone()));
                assert!(!argv.iter().any(|arg| arg == "--topology"));
            }
        }
    }
    assert_eq!(
        modes,
        [
            ("tmux".into(), "10".into()),
            ("resize".into(), "11".into()),
            ("locked".into(), "12".into())
        ]
    );
}

#[test]
fn native_keymaps_never_publish_modes() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    let granted = engine.on_permission_granted(1, &host);
    let changed = engine.on_mode_update("tmux", 2);
    assert!(!reasons(&granted).contains(&"mode"));
    assert!(!reasons(&changed).contains(&"mode"));
}

#[test]
fn input_filters_clients_cli_and_hover_and_publishes_the_leading_edge() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 0, &host);
    let observed = [
        (18, None, false),
        (17, Some(2), false),
        (17, None, true),
        (17, None, false),
    ]
    .map(|(client, cli, hover)| {
        reasons(&engine.on_user_action(client, cli, hover, false, 100, &host))
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<_>>()
    });
    assert_eq!(observed, [vec![], vec![], vec![], vec!["input".to_owned()]]);
    let effects = engine.on_timer(1_100, &host);
    assert!(!reasons(&effects).contains(&"input"), "{effects:?}");
}

#[test]
fn input_burst_publishes_one_trailing_wake_with_the_latest_action_time() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 0, &host);
    let first = engine.on_user_action(17, None, false, false, 100, &host);
    let mut observations = vec![reasons(&first).contains(&"input")];
    for now in [200, 400, 900] {
        let effects = engine.on_user_action(17, None, false, false, now, &host);
        observations.push(reasons(&effects).contains(&"input"));
    }
    observations.push(reasons(&engine.on_timer(1_099, &host)).contains(&"input"));
    let trailing = engine.on_timer(1_100, &host);
    observations.push(reasons(&trailing).contains(&"input"));
    assert_eq!(observations, [true, false, false, false, false, true]);
    let commands = run_commands(&trailing);
    let argv = commands
        .iter()
        .find(|argv| arg_after(argv, "--reason") == Some("input"))
        .unwrap();
    assert_eq!(arg_after(argv, "--last-input-ms"), Some("900"));
    assert_eq!(arg_after(argv, "--client-id"), Some("17"));
    assert!(arg_after(argv, "--topology").is_none());
    assert!(!reasons(&engine.on_timer(2_100, &host)).contains(&"input"));
    assert!(
        reasons(&engine.on_user_action(17, None, false, false, 2_101, &host)).contains(&"input")
    );
}

#[test]
fn input_is_independent_of_topology_writer_muting_and_is_not_rebroadcast() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    assert!(!reasons(&engine.on_user_action(17, None, false, false, 0, &host)).contains(&"input"));
    grant(&mut engine, 1, &host);
    for now in 2..5 {
        engine.on_run_command_result(
            Some(wire::STALE_WRITER_EXIT_CODE),
            Some(now),
            now,
            &host,
            false,
        );
    }
    assert!(engine.muted);
    let first = engine.on_user_action(17, None, false, false, 10, &host);
    let next = engine.on_user_action(17, None, false, false, 20, &host);
    let trailing = engine.on_timer(1_010, &host);
    assert_eq!(
        [
            reasons(&first).contains(&"input"),
            reasons(&next).contains(&"input"),
            reasons(&trailing).contains(&"input")
        ],
        [true, false, true]
    );
    for effects in [
        engine.on_dump_topology_pipe(1_020, &host),
        engine.on_timer(KEEPALIVE_MS, &host),
        engine.on_dump_topology_pipe(KEEPALIVE_MS + 1, &host),
    ] {
        assert!(!reasons(&effects).contains(&"input"), "{effects:?}");
    }
}

fn reconfigure_config() -> EngineConfig {
    EngineConfig {
        keymap: Some(keymap(&["normal", "locked"])),
        // Zellij hands `load` a `BTreeMap`, so the shell collects the host's
        // `opt_` entries in key order, not in the host's resolved order.
        session_options: vec![
            ("on_force_close".to_owned(), "quit".to_owned()),
            ("pane_frames".to_owned(), "false".to_owned()),
            ("scroll_buffer_size".to_owned(), "123456".to_owned()),
        ],
        ..config()
    }
}

#[test]
fn key_pipe_runs_only_configured_command_indices_after_permission() {
    let host = FakeHost::default();
    let mut config = config();
    config.keymap = Some(
        serde_json::from_value(serde_json::json!({
            "report_modes":false,
            "commands":[["pane","zoom","--session-name","session-1","--mux","zellij"]],
            "modes":[]
        }))
        .unwrap(),
    );
    let mut engine = Engine::new(0, config);
    assert!(engine.on_key_pipe(Some("0")).is_empty());

    grant(&mut engine, 1, &host);
    let command = engine.on_key_pipe(Some("0"));
    assert_eq!(
        command,
        vec![Effect::RunKeyCommand {
            argv: strings(&[
                "/bin/rimz",
                "pane",
                "zoom",
                "--session-name",
                "session-1",
                "--mux",
                "zellij",
            ]),
        }]
    );
    assert!(engine.on_key_pipe(Some("1")).is_empty());
    assert!(engine.on_key_pipe(Some("0; sh")).is_empty());
    engine.on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":10}"#));
    assert!(engine.muted);
    assert_eq!(
        engine.on_key_pipe(Some("0")),
        command,
        "topology retirement must not drop this client's indexed command"
    );
}

#[test]
fn palette_pipe_payloads_require_permission_and_default_to_cards() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    let focus = Some(ProjectedPaneId::Terminal(7));
    assert!(
        engine
            .on_palette_pipe(Some("commands"), focus, PaletteSender::Broadcast)
            .is_empty()
    );
    grant(&mut engine, 1, &host);
    for (payload, mode) in [
        (Some("cards"), "cards"),
        (Some("commands"), "commands"),
        (Some("new"), "new"),
        (Some("keys"), "keys"),
        (None, "cards"),
        (Some("unknown"), "cards"),
        (Some("worktrees"), "cards"),
    ] {
        assert_eq!(
            engine.on_palette_pipe(payload, focus, PaletteSender::Broadcast),
            vec![Effect::RunKeyCommand {
                argv: strings(&[
                    "/bin/rimz",
                    "palette",
                    "--popup",
                    "--mode",
                    mode,
                    "--from-pane",
                    "zellij:terminal_7",
                    "--session-name",
                    "session-1",
                    "--mux",
                    "zellij",
                ]),
            }],
            "{payload:?}",
        );
    }
    engine.on_permission_denied(2, &host);
    assert!(
        engine
            .on_palette_pipe(Some("cards"), focus, PaletteSender::OwnClientKey)
            .is_empty()
    );
}

#[test]
fn palette_pipe_without_focus_opens_and_a_muted_copy_opens_only_for_its_own_key() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);
    assert_eq!(
        engine.on_palette_pipe(None, None, PaletteSender::Broadcast),
        vec![Effect::RunKeyCommand {
            argv: strings(&[
                "/bin/rimz",
                "palette",
                "--popup",
                "--mode",
                "cards",
                "--session-name",
                "session-1",
                "--mux",
                "zellij",
            ]),
        }],
    );
    engine.on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":10}"#));
    assert!(engine.muted);
    assert!(
        engine
            .on_palette_pipe(Some("new"), None, PaletteSender::Broadcast)
            .is_empty()
    );
    assert_eq!(
        engine.on_palette_pipe(Some("new"), None, PaletteSender::OwnClientKey),
        vec![Effect::RunKeyCommand {
            argv: strings(&[
                "/bin/rimz",
                "palette",
                "--popup",
                "--mode",
                "new",
                "--session-name",
                "session-1",
                "--mux",
                "zellij",
            ]),
        }],
        "topology muting must not drop this client's palette key",
    );
}

fn guarded_engine(host: &FakeHost) -> Engine {
    let mut config = config();
    config.keymap = Some(
        serde_json::from_value(serde_json::json!({
            "report_modes":false,
            "commands":[["sidebar","split","down","--session-name","session-1"]],
            "modes":[],
            "sidebar":"rimz-sidebar"
        }))
        .unwrap(),
    );
    let mut engine = Engine::new(0, config);
    let at = |id, x, columns| PaneFields {
        pane_x: Some(x),
        pane_columns: Some(columns),
        ..pane(id)
    };
    let sidebar = PaneFields {
        title: "rimz-sidebar".to_owned(),
        ..at(1, 0, 30)
    };
    let floating = PaneFields {
        title: "rimz-sidebar".to_owned(),
        is_floating: true,
        ..at(4, 30, 20)
    };
    let other_tab = PaneFields {
        pane_columns: Some(30),
        ..pane_in_tab(5, 1)
    };
    let beside_other_tab = PaneFields {
        pane_x: Some(30),
        ..pane_in_tab(6, 1)
    };
    seed_manifest(
        &mut engine,
        tabs_by_index(vec![
            (
                0,
                vec![
                    sidebar,
                    at(2, 30, 50),
                    at(3, 80, 40),
                    floating,
                    plugin_pane(8),
                ],
            ),
            (1, vec![other_tab, beside_other_tab]),
        ]),
        1,
        host,
    );
    grant(&mut engine, 2, host);
    engine
}

#[test]
fn guard_on_the_sidebar_runs_only_its_command_with_the_pressed_pane() {
    let host = FakeHost::default();
    let mut engine = guarded_engine(&host);
    let sidebar = Some(ProjectedPaneId::Terminal(1));
    assert_eq!(
        engine.on_guard_pipe(Some("NewPane Down 0"), sidebar),
        vec![Effect::RunKeyCommand {
            argv: strings(&[
                "/bin/rimz",
                "sidebar",
                "split",
                "down",
                "--session-name",
                "session-1",
                "--from-pane",
                "zellij:terminal_1",
            ]),
        }]
    );
    for payload in [
        "CloseFocus",
        "MovePane Left",
        "MovePane Right",
        "NewPane Right",
    ] {
        assert!(
            engine.on_guard_pipe(Some(payload), sidebar).is_empty(),
            "{payload}"
        );
    }
    engine.on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":10}"#));
    assert!(engine.muted);
    assert_eq!(
        engine.on_guard_pipe(Some("NewPane Down 0"), sidebar).len(),
        1,
        "topology retirement must not drop this client's guarded key"
    );
}

#[test]
fn guard_on_a_work_pane_performs_the_native_action_unless_its_partner_is_the_sidebar() {
    let host = FakeHost::default();
    let mut engine = guarded_engine(&host);
    let beside = Some(ProjectedPaneId::Terminal(2));
    let rightmost = Some(ProjectedPaneId::Terminal(3));
    assert_eq!(
        engine.on_guard_pipe(Some("CloseFocus"), beside),
        vec![Effect::ClosePane(ProjectedPaneId::Terminal(2))]
    );
    assert_eq!(
        engine.on_guard_pipe(Some("NewPane Down 0"), beside),
        vec![Effect::SplitPane(wire::Direction::Down)]
    );
    assert_eq!(
        engine.on_guard_pipe(Some("NewPane Right"), rightmost),
        vec![Effect::SplitPane(wire::Direction::Right)]
    );
    assert!(
        engine
            .on_guard_pipe(Some("MovePane Left"), beside)
            .is_empty()
    );
    for (payload, focus, direction) in [
        ("MovePane Right", beside, wire::Direction::Right),
        ("MovePane Up", beside, wire::Direction::Up),
        ("MovePane Down", beside, wire::Direction::Down),
        ("MovePane Left", rightmost, wire::Direction::Left),
        ("MovePane Right", rightmost, wire::Direction::Right),
    ] {
        assert_eq!(
            engine.on_guard_pipe(Some(payload), focus),
            vec![Effect::MovePane(direction)],
            "{payload} {focus:?}"
        );
    }
}

#[test]
fn guard_treats_floating_and_plugin_panes_as_work_panes() {
    let host = FakeHost::default();
    let mut engine = guarded_engine(&host);
    for pane in [ProjectedPaneId::Terminal(4), ProjectedPaneId::Plugin(8)] {
        assert_eq!(
            engine.on_guard_pipe(Some("CloseFocus"), Some(pane)),
            vec![Effect::ClosePane(pane)],
            "{pane:?}"
        );
        assert_eq!(
            engine.on_guard_pipe(Some("MovePane Left"), Some(pane)),
            vec![Effect::MovePane(wire::Direction::Left)],
            "{pane:?}"
        );
    }
    assert_eq!(
        engine.on_guard_pipe(Some("MovePane Left"), Some(ProjectedPaneId::Terminal(6))),
        vec![Effect::MovePane(wire::Direction::Left)],
        "a sidebar in another tab is not the partner"
    );
}

#[test]
fn guard_blocks_move_left_when_sidebar_or_focused_rectangle_is_unknown() {
    let host = FakeHost::default();
    let cases = [
        (
            "sidebar pane_x missing",
            (None, Some(30), Some(80), Some(40)),
        ),
        (
            "sidebar pane_columns missing",
            (Some(0), None, Some(80), Some(40)),
        ),
        (
            "focused pane_x missing",
            (Some(0), Some(30), None, Some(40)),
        ),
        (
            "focused pane_columns missing",
            (Some(0), Some(30), Some(80), None),
        ),
        ("both unknown", (None, None, None, None)),
    ];
    let mut results = Vec::new();
    for (label, (sx, sc, fx, fc)) in cases {
        let mut engine = guarded_engine(&host);
        let sidebar = engine
            .room
            .panes
            .get_mut(&PaneKey::from(ProjectedPaneId::Terminal(1)))
            .unwrap()
            .manifest
            .as_mut()
            .unwrap();
        sidebar.pane_x = sx;
        sidebar.pane_columns = sc;
        let focused = engine
            .room
            .panes
            .get_mut(&PaneKey::from(ProjectedPaneId::Terminal(3)))
            .unwrap()
            .manifest
            .as_mut()
            .unwrap();
        focused.pane_x = fx;
        focused.pane_columns = fc;
        let blocked = engine
            .on_guard_pipe(Some("MovePane Left"), Some(ProjectedPaneId::Terminal(3)))
            .is_empty();
        results.push((label, blocked));
    }
    assert_eq!(
        results,
        cases.map(|(label, _)| (label, true)).to_vec(),
        "MovePane Left must block whenever either pane's rectangle is unknown",
    );

    // After a close in tab 0, surviving non-adjacent panes block MovePane Left
    // until the next manifest refills rectangles; other directions and floating
    // panes still run.
    let mut engine = guarded_engine(&host);
    let _ = engine.on_pane_closed(ProjectedPaneId::Terminal(2), 100, &host);
    assert!(
        engine
            .on_guard_pipe(Some("MovePane Left"), Some(ProjectedPaneId::Terminal(3)))
            .is_empty(),
        "unknown rectangles after close must block MovePane Left",
    );
    assert_eq!(
        engine.on_guard_pipe(Some("MovePane Right"), Some(ProjectedPaneId::Terminal(3))),
        vec![Effect::MovePane(wire::Direction::Right)],
    );
    assert_eq!(
        engine.on_guard_pipe(Some("MovePane Left"), Some(ProjectedPaneId::Terminal(4))),
        vec![Effect::MovePane(wire::Direction::Left)],
        "floating panes are unaffected by the tiled left-edge guard",
    );
    let refilled = tabs_by_index(vec![(
        0,
        vec![
            PaneFields {
                title: "rimz-sidebar".to_owned(),
                pane_x: Some(0),
                pane_columns: Some(30),
                ..pane(1)
            },
            PaneFields {
                pane_x: Some(30),
                pane_columns: Some(50),
                ..pane(2)
            },
            PaneFields {
                pane_x: Some(80),
                pane_columns: Some(40),
                ..pane(3)
            },
        ],
    )]);
    let _ = engine.on_pane_manifest(
        raw_hash(&refilled),
        focus_sig(&refilled),
        |_| refilled,
        150,
        &host,
    );
    assert_eq!(
        engine.on_guard_pipe(Some("MovePane Left"), Some(ProjectedPaneId::Terminal(3))),
        vec![Effect::MovePane(wire::Direction::Left)],
        "refilled rectangles restore normal MovePane Left decisions",
    );
    assert!(
        engine
            .on_guard_pipe(Some("MovePane Left"), Some(ProjectedPaneId::Terminal(2)))
            .is_empty(),
        "adjacent pane still blocks MovePane Left after refill",
    );
}

#[test]
fn guard_closes_nothing_it_cannot_place_but_still_splits_and_swaps() {
    let host = FakeHost::default();
    let mut engine = guarded_engine(&host);
    let unknown = [ProjectedPaneId::Terminal(77), ProjectedPaneId::Plugin(1)];
    let mut unnamed = guarded_engine(&host);
    unnamed.config.keymap.as_mut().unwrap().sidebar = None;
    let check = |engine: &mut Engine, pane: ProjectedPaneId, why: &str| {
        assert!(
            engine
                .on_guard_pipe(Some("CloseFocus"), Some(pane))
                .is_empty(),
            "{pane:?}: {why}"
        );
        assert_eq!(
            engine.on_guard_pipe(Some("NewPane Down 0"), Some(pane)),
            vec![Effect::SplitPane(wire::Direction::Down)],
            "{pane:?}: {why}"
        );
        assert_eq!(
            engine.on_guard_pipe(Some("MovePane Left"), Some(pane)),
            vec![Effect::MovePane(wire::Direction::Left)],
            "{pane:?}: {why}"
        );
    };
    for pane in unknown {
        check(&mut engine, pane, "no manifest");
    }
    check(
        &mut unnamed,
        ProjectedPaneId::Terminal(2),
        "no sidebar named yet",
    );
}

#[test]
fn guard_does_nothing_without_focus_a_valid_payload_or_permission() {
    let host = FakeHost::default();
    let mut engine = guarded_engine(&host);
    for payload in ["CloseFocus", "MovePane Right", "NewPane Down 0"] {
        assert!(
            engine.on_guard_pipe(Some(payload), None).is_empty(),
            "{payload}"
        );
    }
    let work = Some(ProjectedPaneId::Terminal(2));
    for payload in [None, Some("Detach"), Some("NewPane Down 3")] {
        assert!(
            engine.on_guard_pipe(payload, work).is_empty(),
            "{payload:?}"
        );
    }
    engine.on_permission_denied(3, &host);
    assert!(engine.on_guard_pipe(Some("CloseFocus"), work).is_empty());
}

#[test]
fn focused_key_runs_its_command_with_the_focused_pane_and_nothing_without_one() {
    let host = FakeHost::default();
    let mut config = config();
    config.keymap = Some(
        serde_json::from_value(serde_json::json!({
            "report_modes":false,
            "commands":[["sidebar","close","--session-name","session-1"]],
            "modes":[]
        }))
        .unwrap(),
    );
    let mut engine = Engine::new(0, config);
    let focus = Some(ProjectedPaneId::Terminal(3));
    assert!(engine.on_focused_key_pipe(Some("0"), focus).is_empty());
    grant(&mut engine, 1, &host);
    let close = vec![Effect::RunKeyCommand {
        argv: strings(&[
            "/bin/rimz",
            "sidebar",
            "close",
            "--session-name",
            "session-1",
            "--from-pane",
            "zellij:terminal_3",
        ]),
    }];
    assert_eq!(engine.on_focused_key_pipe(Some("0"), focus), close);
    assert!(engine.on_focused_key_pipe(Some("0"), None).is_empty());
    for payload in [None, Some("1"), Some("0; sh")] {
        assert!(
            engine.on_focused_key_pipe(payload, focus).is_empty(),
            "{payload:?}"
        );
    }
    engine.on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":10}"#));
    assert!(engine.muted);
    assert_eq!(
        engine.on_focused_key_pipe(Some("0"), focus),
        close,
        "topology retirement must not drop this client's key"
    );
    engine.on_permission_denied(3, &host);
    assert!(engine.on_focused_key_pipe(Some("0"), focus).is_empty());
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn tab_update_publishes_stable_identity_after_the_pane_manifest() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let pane = PaneFields {
        stable_tab_id: None,
        ..pane(1)
    };
    seed_manifest(&mut engine, tabs(vec![pane]), 20, &host);
    engine.on_tab_update(
        Some(0),
        BTreeMap::from([(0, "main".to_owned())]),
        &BTreeMap::from([(0, 42)]),
        &BTreeSet::new(),
        0,
        200,
        &host,
    );
    let effects = engine.on_dump_topology_pipe(300, &host);
    let topology = topology_json(run_commands(&effects)[0]);
    assert_eq!(topology["panes"][0]["stable_tab_id"], 42);
}

fn pane(id: u32) -> PaneFields {
    PaneFields {
        id,
        is_plugin: false,
        is_fullscreen: false,
        is_suppressed: false,
        is_floating: false,
        exited: false,
        is_held: false,
        tab_position: 0,
        tab_viewed: false,
        stable_tab_id: Some(0),
        tab_name: Some("main".to_owned()),
        pane_x: Some(0),
        pane_columns: Some(80),
        title: format!("pane-{id}"),
        pane_command: None,
        pane_cwd: None,
        pane_pid: None,
        terminal_command: Some("zsh".to_owned()),
    }
}

fn pane_in_tab(id: u32, tab: usize) -> PaneFields {
    PaneFields {
        tab_position: tab as u64,
        stable_tab_id: Some(tab as u64),
        tab_name: Some(format!("tab-{tab}")),
        ..pane(id)
    }
}

fn plugin_pane(id: u32) -> PaneFields {
    PaneFields {
        is_plugin: true,
        ..pane(id)
    }
}

fn tabs(panes: Vec<PaneFields>) -> BTreeMap<usize, Vec<PaneFields>> {
    BTreeMap::from([(0, panes)])
}

fn tabs_by_index(entries: Vec<(usize, Vec<PaneFields>)>) -> BTreeMap<usize, Vec<PaneFields>> {
    entries.into_iter().collect()
}

fn raw_hash(tabs: &BTreeMap<usize, Vec<PaneFields>>) -> u64 {
    policy::raw_stable_hash(tabs.iter().flat_map(|(tab, panes)| {
        panes.iter().map(move |pane| {
            (
                *tab,
                policy::RawStablePaneFields {
                    id: pane.id,
                    is_plugin: pane.is_plugin,
                    is_fullscreen: pane.is_fullscreen,
                    is_suppressed: pane.is_suppressed,
                    is_floating: pane.is_floating,
                    exited: pane.exited,
                    is_held: pane.is_held,
                    tab_position: pane.tab_position,
                    stable_tab_id: pane.stable_tab_id,
                    tab_name: pane.tab_name.as_deref(),
                    pane_x: pane.pane_x,
                    pane_columns: pane.pane_columns,
                    terminal_command: pane.terminal_command.as_deref(),
                },
            )
        })
    }))
}

fn focus_sig_with_focused(
    tabs: &BTreeMap<usize, Vec<PaneFields>>,
    focused: impl Fn(usize, &PaneFields) -> bool,
) -> u64 {
    policy::pane_focus_signature(tabs.iter().flat_map(|(tab, panes)| {
        panes.iter().map(|pane| policy::RawPaneFocusFields {
            tab_position: *tab as u64,
            is_plugin: pane.is_plugin,
            id: pane.id,
            is_focused: focused(*tab, pane),
            is_floating: pane.is_floating,
            is_suppressed: pane.is_suppressed,
        })
    }))
}

fn focus_sig(tabs: &BTreeMap<usize, Vec<PaneFields>>) -> u64 {
    focus_sig_with_focused(tabs, |_, _| false)
}

fn grant(engine: &mut Engine, now: u64, host: &FakeHost) {
    let _ = engine.on_permission_granted(now, host);
}

fn seed_manifest(
    engine: &mut Engine,
    manifest: BTreeMap<usize, Vec<PaneFields>>,
    now: u64,
    host: &FakeHost,
) {
    let hash = raw_hash(&manifest);
    let focus = focus_sig(&manifest);
    let _ = engine.on_pane_manifest(hash, focus, |_| manifest, now, host);
}

fn run_commands(effects: &[Effect]) -> Vec<&Vec<String>> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::RunCommand { argv, .. } | Effect::RunKeyCommand { argv } => Some(argv),
            _ => None,
        })
        .collect()
}

fn reasons(effects: &[Effect]) -> Vec<&str> {
    run_commands(effects)
        .into_iter()
        .filter_map(|argv| arg_after(argv, "--reason"))
        .collect()
}

fn arg_after<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    argv.windows(2)
        .find(|window| window[0] == flag)
        .map(|window| window[1].as_str())
}

fn topology_json(argv: &[String]) -> serde_json::Value {
    serde_json::from_str(arg_after(argv, "--topology").expect("topology argv"))
        .expect("topology JSON")
}

fn viewed_panes(effects: &[Effect]) -> Vec<u64> {
    let commands = run_commands(effects);
    assert_eq!(commands.len(), 1, "a view change must publish topology");
    topology_json(commands[0])["panes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|pane| pane.get("tab_viewed") == Some(&serde_json::json!(true)))
        .map(|pane| pane["id"].as_u64().unwrap())
        .collect()
}

#[test]
fn viewed_tabs_publish_and_stick_across_manifest_updates() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    seed_manifest(
        &mut engine,
        tabs_by_index(vec![
            (0, vec![pane_in_tab(1, 0), pane_in_tab(2, 0)]),
            (1, vec![pane_in_tab(3, 1)]),
        ]),
        20,
        &host,
    );
    let ids = BTreeMap::from([(0, 0), (1, 1)]);
    let effects = engine.on_tab_update(
        Some(0),
        BTreeMap::new(),
        &ids,
        &BTreeSet::new(),
        0,
        200,
        &host,
    );
    assert_eq!(viewed_panes(&effects), vec![1, 2]);

    // The unchanged raw manifest must not swallow the latch's publication.
    seed_manifest(
        &mut engine,
        tabs_by_index(vec![
            (0, vec![pane_in_tab(1, 0), pane_in_tab(2, 0)]),
            (1, vec![pane_in_tab(3, 1)]),
        ]),
        210,
        &host,
    );
    let effects = engine.on_tab_update(
        Some(1),
        BTreeMap::new(),
        &ids,
        &BTreeSet::new(),
        0,
        400,
        &host,
    );
    assert_eq!(viewed_panes(&effects), vec![1, 2, 3]);

    seed_manifest(
        &mut engine,
        tabs_by_index(vec![
            (
                0,
                vec![pane_in_tab(1, 0), pane_in_tab(2, 0), pane_in_tab(4, 0)],
            ),
            (1, vec![pane_in_tab(3, 1)]),
        ]),
        410,
        &host,
    );
    assert_eq!(viewed_panes(&engine.on_timer(500, &host)), vec![1, 2, 4, 3]);
}

#[test]
fn other_clients_view_tabs_without_an_active_tab() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 20, &host);
    let effects = engine.on_tab_update(
        None,
        BTreeMap::new(),
        &BTreeMap::from([(0, 0)]),
        &BTreeSet::from([0]),
        0,
        200,
        &host,
    );
    assert_eq!(viewed_panes(&effects), vec![1]);
}

#[test]
fn zero_clients_clear_viewed_tabs_and_a_positive_count_does_not_restore_them() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 20, &host);
    let _ = engine.on_tab_update(
        Some(0),
        BTreeMap::new(),
        &BTreeMap::from([(0, 0)]),
        &BTreeSet::new(),
        0,
        200,
        &host,
    );
    let _ = engine.on_timer(450, &host);
    let cleared = engine.on_session_update(Some(0), 1000, &host);
    assert_eq!(
        reasons(&cleared),
        vec!["panes-changed"],
        "detach must force a clear publish"
    );
    let topology = topology_json(run_commands(&cleared)[0]);
    assert!(topology["panes"][0].get("tab_viewed").is_none());
    let _ = engine.on_session_update(Some(1), 1010, &host);
    assert!(viewed_panes(&engine.on_dump_topology_pipe(1020, &host)).is_empty());
    let _ = engine.on_timer(1250, &host);
    assert!(viewed_panes(&engine.on_timer(1000 + KEEPALIVE_MS, &host)).is_empty());
}

#[test]
fn viewed_tabs_are_pruned_by_stable_id_not_position() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 20, &host);
    let ids = BTreeMap::from([(0, 42)]);
    let viewed = engine.on_tab_update(
        Some(0),
        BTreeMap::new(),
        &ids,
        &BTreeSet::new(),
        0,
        200,
        &host,
    );
    assert_eq!(viewed_panes(&viewed), vec![1]);
    let _ = engine.on_tab_update(
        None,
        BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        400,
        &host,
    );
    let _ = engine.on_tab_update(None, BTreeMap::new(), &ids, &BTreeSet::new(), 0, 600, &host);
    assert!(viewed_panes(&engine.on_dump_topology_pipe(610, &host)).is_empty());

    let _ = engine.on_tab_update(
        Some(0),
        BTreeMap::new(),
        &ids,
        &BTreeSet::new(),
        0,
        800,
        &host,
    );
    let _ = engine.on_tab_update(
        None,
        BTreeMap::new(),
        &BTreeMap::from([(1, 42)]),
        &BTreeSet::new(),
        0,
        1000,
        &host,
    );
    seed_manifest(
        &mut engine,
        tabs_by_index(vec![(
            1,
            vec![PaneFields {
                stable_tab_id: Some(42),
                ..pane_in_tab(1, 1)
            }],
        )]),
        1010,
        &host,
    );
    assert_eq!(
        viewed_panes(&engine.on_dump_topology_pipe(1020, &host)),
        vec![1]
    );
}

#[test]
fn unchanged_tab_update_does_not_publish_again() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 20, &host);
    let ids = BTreeMap::from([(0, 0)]);
    let _ = engine.on_tab_update(
        Some(0),
        BTreeMap::new(),
        &ids,
        &BTreeSet::new(),
        0,
        200,
        &host,
    );
    let _ = engine.on_timer(450, &host);
    let effects = engine.on_tab_update(
        Some(0),
        BTreeMap::new(),
        &ids,
        &BTreeSet::new(),
        0,
        1000,
        &host,
    );
    assert!(run_commands(&effects).is_empty());
}

fn has_timeout(effects: &[Effect], delay_ms: u64) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::SetTimeout(actual) if *actual == delay_ms))
}

#[test]
fn client_attach_replays_runtime_configuration_once_per_attach_after_grant() {
    let host = FakeHost::default();
    let count = |effects: Vec<Effect>| {
        effects
            .iter()
            .filter(|effect| matches!(effect, Effect::Reconfigure(_)))
            .count()
    };
    let mut engine = Engine::new(0, reconfigure_config());
    assert_eq!(count(engine.on_session_update(Some(0), 10, &host)), 1);
    for (at, clients, expected) in [
        (20, Some(1), 1),
        (30, Some(1), 0),
        (40, Some(2), 1),
        (50, Some(2), 0),
        (60, Some(1), 0),
        (70, None, 0),
        (80, Some(0), 0),
        (90, Some(1), 1),
    ] {
        assert_eq!(
            count(engine.on_session_update(clients, at, &host)),
            expected,
            "client count {clients:?} at {at}"
        );
    }
    let mut fresh = Engine::new(0, reconfigure_config());
    assert_eq!(
        count(fresh.on_session_update(Some(1), 10, &host)),
        1,
        "initial grant applies once, without a replay"
    );
    let mut unconfigured = Engine::new(0, config());
    assert_eq!(count(unconfigured.on_session_update(Some(0), 10, &host)), 0);
    assert_eq!(count(unconfigured.on_session_update(Some(1), 20, &host)), 0);
}

#[test]
fn pregrant_unknown_patch_is_retained_until_the_manifest_arrives() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, reconfigure_config());

    let effects = engine.on_command_changed(
        ProjectedPaneId::Terminal(1),
        strings(&["codex"]),
        true,
        10,
        &host,
    );
    assert!(run_commands(&effects).is_empty());

    let effects = engine.on_permission_granted(20, &host);
    assert!(effects.contains(&Effect::HideSelf));
    let reconfigurations: Vec<_> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Reconfigure(kdl) => Some(kdl),
            _ => None,
        })
        .collect();
    assert!(!reconfigurations.is_empty());
    assert!(reconfigurations.iter().all(|kdl| kdl.starts_with(
        "on_force_close \"quit\"\npane_frames false\nscroll_buffer_size 123456\nkeybinds {\n"
    )));
    assert!(effects.contains(&Effect::ListClients));
    assert_eq!(reasons(&effects), vec!["panes-changed"]);

    let manifest = tabs(vec![pane(1)]);
    let effects = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus_sig(&manifest),
        |_| manifest,
        30,
        &host,
    );
    assert!(run_commands(&effects).is_empty());
    assert!(
        has_timeout(&effects, POKE_FLOOR_MS - 10),
        "first manifest with held pre-grant overlay queues a floor-deferred publish: {effects:?}",
    );
    let effects = engine.on_timer(20 + POKE_FLOOR_MS, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    let topology = topology_json(run_commands(&effects)[0]);
    assert_eq!(topology["panes"][0]["pane_command"], "codex");
    assert!(
        run_commands(&engine.on_timer(20 + POKE_FLOOR_MS + 250, &host)).is_empty(),
        "no follow-up settle poke fires after publishing the bootstrap overlay",
    );
    let effects = engine.on_dump_topology_pipe(400, &host);
    let topology = topology_json(run_commands(&effects)[0]);
    assert_eq!(topology["panes"][0]["pane_command"], "codex");

    let mut fresh = Engine::new(0, config());
    let effects = fresh.on_permission_granted(20, &host);
    assert!(effects.contains(&Effect::ListClients));
    assert_eq!(reasons(&effects), vec!["alive"]);
}

#[test]
fn cached_grant_on_first_manifest_hides_and_first_manifest_is_baseline() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    let manifest = tabs(vec![pane(1), pane(2), plugin_pane(9)]);

    let effects = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus_sig(&manifest),
        |_| manifest.clone(),
        10,
        &host,
    );

    assert_eq!(
        effects.iter().filter(|e| **e == Effect::HideSelf).count(),
        1
    );
    assert!(effects.contains(&Effect::ListClients));
    assert_eq!(reasons(&effects), vec!["alive"]);
}

#[test]
fn visible_own_pane_is_hidden_even_on_the_stable_manifest_fast_path() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);
    let manifest = tabs(vec![pane(1), plugin_pane(9)]);
    let hash = raw_hash(&manifest);
    let effects = engine.on_pane_manifest(hash, 0, |_| manifest, 10, &host);
    assert_eq!(
        effects.iter().filter(|e| **e == Effect::HideSelf).count(),
        1
    );
    let effects = engine.on_pane_manifest(hash, 0, |_| panic!("stable projection"), 20, &host);
    assert_eq!(
        effects.iter().filter(|e| **e == Effect::HideSelf).count(),
        1
    );
}

#[test]
fn deferred_own_pane_is_hidden_only_after_it_materializes() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    for (now, panes, hides) in [
        (10, vec![pane(1)], 0),
        (
            20,
            vec![
                pane(1),
                PaneFields {
                    is_floating: true,
                    ..plugin_pane(9)
                },
            ],
            1,
        ),
        (
            30,
            vec![
                pane(1),
                PaneFields {
                    is_suppressed: true,
                    ..plugin_pane(9)
                },
            ],
            0,
        ),
    ] {
        let manifest = tabs(panes);
        let effects = engine.on_pane_manifest(
            raw_hash(&manifest),
            focus_sig(&manifest),
            |_| manifest,
            now,
            &host,
        );
        assert_eq!(
            effects.iter().filter(|e| **e == Effect::HideSelf).count(),
            hides,
            "at {now}"
        );
    }
}

#[test]
fn manifest_hides_only_the_unsuppressed_own_plugin_in_any_tab() {
    let host = FakeHost::default();
    for (plugin_id, own_pane, hides) in [
        (Some(9), plugin_pane(9), 1),
        (
            Some(9),
            PaneFields {
                is_suppressed: true,
                ..plugin_pane(9)
            },
            0,
        ),
        (Some(9), plugin_pane(10), 0),
        (Some(9), pane(9), 0),
        (None, plugin_pane(9), 0),
    ] {
        let mut engine = Engine::new(
            0,
            EngineConfig {
                plugin_id,
                ..config()
            },
        );
        grant(&mut engine, 1, &host);
        let _ = engine.on_tab_update(
            Some(0),
            BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            0,
            2,
            &host,
        );
        let manifest = tabs_by_index(vec![
            (0, vec![pane(1)]),
            (
                1,
                vec![PaneFields {
                    is_plugin: own_pane.is_plugin,
                    is_suppressed: own_pane.is_suppressed,
                    ..pane_in_tab(own_pane.id, 1)
                }],
            ),
        ]);
        let effects = engine.on_pane_manifest(
            raw_hash(&manifest),
            focus_sig(&manifest),
            |_| manifest,
            10,
            &host,
        );
        assert_eq!(
            effects.iter().filter(|e| **e == Effect::HideSelf).count(),
            hides
        );
    }
}

#[test]
fn pregrant_events_and_tab_grant_evidence_do_not_hide() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    for effects in [
        engine.on_load(1, &host),
        engine.on_timer(2, &host),
        engine.on_permission_denied(3, &host),
    ] {
        assert!(!effects.contains(&Effect::HideSelf));
    }
    let effects = engine.on_tab_update(
        Some(0),
        BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        4,
        &host,
    );
    assert!(!effects.contains(&Effect::HideSelf));
}

#[test]
fn permission_answers_hide_every_time() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    for now in [5, 6] {
        let effects = engine.on_permission_granted(now, &host);
        assert_eq!(
            effects.iter().filter(|e| **e == Effect::HideSelf).count(),
            1
        );
    }
}

#[test]
fn first_manifest_after_explicit_grant_is_baseline() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let manifest = tabs(vec![pane(1), pane(2)]);

    let effects = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus_sig(&manifest),
        |_| manifest.clone(),
        20,
        &host,
    );

    assert!(run_commands(&effects).is_empty());
}

#[test]
fn stable_manifest_skips_lazy_projection() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 20, &host);
    let renamed = tabs(vec![PaneFields {
        title: "title-only churn".to_owned(),
        ..pane(1)
    }]);

    let effects = engine.on_pane_manifest(
        raw_hash(&renamed),
        focus_sig(&renamed),
        |_| panic!("stable manifest must not project"),
        30,
        &host,
    );

    assert!(run_commands(&effects).is_empty());
}

#[test]
fn manifest_adding_two_card_panes_emits_one_changed_snapshot() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 20, &host);
    let manifest = tabs(vec![pane(1), pane(2), pane(3)]);

    let effects = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus_sig(&manifest),
        |_| manifest.clone(),
        30,
        &host,
    );

    assert_eq!(reasons(&effects), vec!["panes-changed"]);
}

#[test]
fn command_and_close_changes_share_the_room_poke_floor() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1), pane(2)]), 20, &host);

    let effects = engine.on_command_changed(
        ProjectedPaneId::Terminal(1),
        strings(&["vim"]),
        true,
        100,
        &host,
    );
    assert_eq!(reasons(&effects), vec!["panes-changed"]);

    let effects = engine.on_command_changed(
        ProjectedPaneId::Terminal(1),
        strings(&["vim", "README.md"]),
        true,
        150,
        &host,
    );
    assert!(run_commands(&effects).is_empty());
    assert!(has_timeout(&effects, POKE_FLOOR_MS - 50));

    let effects = engine.on_timer(100 + POKE_FLOOR_MS, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);

    let effects = engine.on_command_changed(
        ProjectedPaneId::Terminal(2),
        strings(&["top"]),
        true,
        210,
        &host,
    );
    assert!(run_commands(&effects).is_empty());
    assert!(has_timeout(&effects, POKE_FLOOR_MS - 10));

    let _ = engine.on_pane_closed(ProjectedPaneId::Terminal(1), 220, &host);
    let effects = engine.on_command_changed(
        ProjectedPaneId::Terminal(1),
        strings(&["python"]),
        true,
        230,
        &host,
    );
    assert!(run_commands(&effects).is_empty());
}

#[test]
fn pane_closed_signals_canonical_room_changes() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1), plugin_pane(9)]), 20, &host);

    let effects = engine.on_pane_closed(ProjectedPaneId::Terminal(1), 30, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);

    let effects = engine.on_pane_closed(ProjectedPaneId::Plugin(9), 40, &host);
    assert!(run_commands(&effects).is_empty());
}

#[test]
fn closing_a_pane_clears_survivor_rectangles_in_that_tab_and_next_manifest_refills_them() {
    let host = FakeHost::default();
    let at = |id, tab, x, cols| PaneFields {
        pane_x: Some(x),
        pane_columns: Some(cols),
        ..pane_in_tab(id, tab)
    };
    let floating = |id, tab, x, cols| PaneFields {
        is_floating: true,
        ..at(id, tab, x, cols)
    };
    let plugin = |id, tab, x, cols| PaneFields {
        is_plugin: true,
        ..at(id, tab, x, cols)
    };
    let initial = || {
        tabs_by_index(vec![
            (
                0,
                vec![
                    at(1, 0, 0, 30),
                    at(2, 0, 30, 50),
                    at(3, 0, 80, 40),
                    floating(4, 0, 10, 20),
                    plugin(9, 0, 0, 120),
                ],
            ),
            (
                1,
                vec![at(5, 1, 0, 30), at(6, 1, 30, 90), plugin(10, 1, 0, 120)],
            ),
        ])
    };
    let cases = [
        ("tiled", ProjectedPaneId::Terminal(3)),
        ("floating", ProjectedPaneId::Terminal(4)),
        ("plugin", ProjectedPaneId::Plugin(9)),
    ];
    let mut cleared_results = Vec::new();
    let mut refilled_results = Vec::new();
    for (kind, closed) in cases {
        let mut engine = Engine::new(0, config());
        grant(&mut engine, 10, &host);
        let before = initial();
        let before_hash = raw_hash(&before);
        seed_manifest(&mut engine, before.clone(), 20, &host);

        let effects = engine.on_pane_closed(closed, 500, &host);
        assert_eq!(reasons(&effects), vec!["panes-changed"], "{kind}");
        let topology = topology_json(run_commands(&effects)[0]);
        let panes = topology["panes"].as_array().unwrap();
        let tab0: Vec<_> = panes
            .iter()
            .filter(|pane| pane["tab_position"] == 0)
            .collect();
        let tab1: Vec<_> = panes
            .iter()
            .filter(|pane| pane["tab_position"] == 1)
            .collect();
        assert_eq!(tab0.len(), 4, "{kind}: tab 0 must publish all 4 survivors");
        assert_eq!(tab1.len(), 3, "{kind}: tab 1 must publish all 3 survivors");
        let tab0_all_cleared = tab0
            .iter()
            .all(|pane| pane.get("pane_x").is_none() && pane.get("pane_columns").is_none());
        let tab1_all_kept = tab1
            .iter()
            .all(|pane| pane.get("pane_x").is_some() && pane.get("pane_columns").is_some());
        cleared_results.push((kind, tab0_all_cleared, tab1_all_kept));

        // Even when the next manifest hashes identically to the pre-close one
        // (same-shaped reuse), it must still refill every rectangle.
        let _ = engine.on_pane_manifest(before_hash, 0, |_| before.clone(), 520, &host);
        let effects = engine.on_timer(500 + POKE_FLOOR_MS, &host);
        assert_eq!(reasons(&effects), vec!["panes-changed"], "{kind} refill");
        let topology = topology_json(run_commands(&effects)[0]);
        let refilled_panes = topology["panes"].as_array().unwrap();
        assert_eq!(
            refilled_panes.len(),
            8,
            "{kind}: refill must publish all 8 panes across both tabs",
        );
        let all_complete = refilled_panes
            .iter()
            .all(|pane| pane.get("pane_x").is_some() && pane.get("pane_columns").is_some());
        refilled_results.push((kind, all_complete));
    }
    assert_eq!(
        cleared_results,
        cases.map(|(kind, _)| (kind, true, true)).to_vec(),
        "close publish must clear tab 0 rectangles and keep tab 1 rectangles",
    );
    assert_eq!(
        refilled_results,
        cases.map(|(kind, _)| (kind, true)).to_vec(),
        "next manifest must refill rectangles even on an equal raw stable hash",
    );
}

#[test]
fn closing_a_manifestless_pane_clears_every_tabs_rectangles_and_same_hash_manifest_refills() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let manifest = tabs_by_index(vec![
        (0, vec![pane_in_tab(1, 0), pane_in_tab(2, 0)]),
        (1, vec![pane_in_tab(3, 1), pane_in_tab(4, 1)]),
    ]);
    let manifest_hash = raw_hash(&manifest);
    seed_manifest(&mut engine, manifest.clone(), 20, &host);
    // A command event for an unseen pane retains a manifest-less PaneState.
    let _ = engine.on_command_changed(
        ProjectedPaneId::Terminal(99),
        strings(&["zsh"]),
        true,
        50,
        &host,
    );

    let effects = engine.on_pane_closed(ProjectedPaneId::Terminal(99), 500, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    let topology = topology_json(run_commands(&effects)[0]);
    let panes = topology["panes"].as_array().unwrap();
    assert_eq!(panes.len(), 4);
    assert!(
        panes
            .iter()
            .all(|pane| pane.get("pane_x").is_none() && pane.get("pane_columns").is_none()),
        "closing a pane with no known tab must clear every tab's rectangles: {topology}",
    );

    let _ = engine.on_pane_manifest(manifest_hash, 0, |_| manifest.clone(), 520, &host);
    let effects = engine.on_timer(500 + POKE_FLOOR_MS, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    let topology = topology_json(run_commands(&effects)[0]);
    assert!(
        topology["panes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|pane| pane.get("pane_x").is_some() && pane.get("pane_columns").is_some()),
        "same-hash manifest must refill every tab's rectangles: {topology}",
    );
}

#[test]
fn closing_an_unknown_pane_clears_nothing_and_publishes_nothing() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_manifest(
        &mut engine,
        tabs_by_index(vec![
            (0, vec![pane_in_tab(1, 0), pane_in_tab(2, 0)]),
            (1, vec![pane_in_tab(3, 1)]),
        ]),
        20,
        &host,
    );

    let effects = engine.on_pane_closed(ProjectedPaneId::Terminal(999), 500, &host);
    assert!(
        run_commands(&effects).is_empty(),
        "unknown pane close must publish nothing: {effects:?}",
    );
    let dump = engine.on_dump_topology_pipe(510, &host);
    let topology = topology_json(run_commands(&dump)[0]);
    assert!(
        topology["panes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|pane| pane.get("pane_x").is_some() && pane.get("pane_columns").is_some()),
        "unknown pane close must clear no rectangles: {topology}",
    );
}

#[test]
fn dump_topology_bypasses_floor_and_pregrant_dump_holds_signal() {
    let host = FakeHost::default();
    let mut pregrant = Engine::new(0, config());
    let effects = pregrant.on_dump_topology_pipe(10, &host);
    assert!(effects.is_empty());
    let effects = pregrant.on_permission_granted(20, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);

    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 20, &host);
    let _ = engine.on_command_changed(
        ProjectedPaneId::Terminal(1),
        strings(&["vim"]),
        true,
        100,
        &host,
    );

    let effects = engine.on_dump_topology_pipe(150, &host);
    assert_eq!(reasons(&effects), vec!["alive"]);
    assert!(
        run_commands(&effects)[0].contains(&"--topology".to_owned()),
        "dump publishes immediate topology even inside the duplicate floor",
    );
    let _ = engine.on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":200}"#));
    let effects = engine.on_dump_topology_pipe(210, &host);
    assert_eq!(
        topology_json(run_commands(&effects)[0])["clients_withheld"],
        true
    );
}

#[test]
fn topology_publications_carry_the_load_time_client_id() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 2, &host);
    let effects = engine.on_dump_topology_pipe(3, &host);
    assert_eq!(
        topology_json(run_commands(&effects)[0])["writer"]["client_id"],
        17
    );
}

#[test]
fn muted_copy_reduces_events_without_publishing_or_querying() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 2, &host);
    let _ = engine.on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":10}"#));
    let manifest = tabs(vec![pane(1), pane(2)]);
    let updates = [
        engine.on_pane_manifest(
            raw_hash(&manifest),
            focus_sig(&manifest),
            |_| manifest,
            20,
            &host,
        ),
        engine.on_session_update(Some(2), 30, &host),
        engine.on_command_changed(
            ProjectedPaneId::Terminal(2),
            strings(&["vim"]),
            true,
            40,
            &host,
        ),
        engine.on_cwd_changed(
            ProjectedPaneId::Terminal(2),
            Some("/new".to_owned()),
            50,
            &host,
        ),
        engine.on_timer(KEEPALIVE_MS, &host),
    ];
    for effects in updates {
        assert!(run_commands(&effects).is_empty(), "{effects:?}");
        assert!(!effects.contains(&Effect::ListClients), "{effects:?}");
    }
    let effects = engine.on_dump_topology_pipe(KEEPALIVE_MS + 1, &host);
    let topology = topology_json(run_commands(&effects)[0]);
    let added = topology["panes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| pane["id"] == 2);
    assert!(added.is_some(), "{topology}");
    assert_eq!(added.unwrap()["pane_command"], "vim");
    assert_eq!(added.unwrap()["pane_cwd"], "/new");
}

#[test]
fn revival_withholds_pre_dump_replies_until_a_post_dump_query_returns() {
    for dump_at in [30, 50] {
        let host = FakeHost::default();
        let mut engine = Engine::new(0, config());
        grant(&mut engine, 10, &host);
        seed_manifest(&mut engine, tabs(vec![pane(1)]), 20, &host);
        let _ = engine.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(1))], 30, &host);
        let _ = engine.on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":40}"#));
        let effects = engine.on_dump_topology_pipe(dump_at, &host);
        assert_eq!(
            topology_json(run_commands(&effects)[0])["clients_withheld"],
            true
        );
        assert!(
            !effects.contains(&Effect::ListClients),
            "the pre-dump query is still in flight"
        );

        let effects =
            engine.on_list_clients(vec![client(18, ProjectedPaneId::Terminal(1))], 60, &host);
        assert!(effects.contains(&Effect::ListClients));
        let effects = engine.on_timer(160, &host);
        assert_eq!(
            topology_json(run_commands(&effects)[0])["clients_withheld"],
            true
        );
        let effects =
            engine.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(1))], 260, &host);
        let topology = topology_json(run_commands(&effects)[0]);
        assert!(topology.get("clients_withheld").is_none());
        assert_eq!(topology["clients"]["views"][0]["client_id"], 17);
    }
}

#[test]
fn revival_without_an_in_flight_query_publishes_withheld_and_queries() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 2, &host);
    let _ = engine.on_list_clients(Vec::new(), 3, &host);
    let _ = engine.on_list_clients(Vec::new(), 4, &host);
    let _ = engine.on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":10}"#));
    let effects = engine.on_dump_topology_pipe(20, &host);
    assert!(effects.contains(&Effect::ListClients), "{effects:?}");
    assert_eq!(
        topology_json(run_commands(&effects)[0])["clients_withheld"],
        true
    );
}

#[test]
fn manifest_probes_each_pane_pid_once_including_failures() {
    let mut host = FakeHost::default();
    host.pids.insert(1, 101);
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let initial = tabs(vec![pane(1)]);
    let _ = engine.on_pane_manifest(
        raw_hash(&initial),
        focus_sig(&initial),
        |_| initial,
        20,
        &host,
    );
    let manifest = tabs(vec![pane(1), pane(2)]);
    let effects = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus_sig(&manifest),
        |_| manifest.clone(),
        200,
        &host,
    );

    assert_eq!(*host.pid_calls.borrow(), vec![1, 2]);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    let topology = topology_json(run_commands(&effects)[0]);
    assert_eq!(topology["panes"][0]["pane_pid"], 101);
    assert!(topology["panes"][1].get("pane_pid").is_none());

    let changed = tabs(vec![pane(1), pane(2)]);
    let _ = engine.on_pane_manifest(
        raw_hash(&changed),
        focus_sig(&changed),
        |_| changed,
        300,
        &host,
    );
    assert_eq!(
        *host.pid_calls.borrow(),
        vec![1, 2],
        "a failed pid lookup is not retried on later manifests",
    );
}

#[test]
fn dump_topology_on_fresh_state_probes_missing_pids() {
    let mut host = FakeHost::default();
    host.pids.insert(1, 101);
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    assert!(engine.room.apply_manifest(tabs(vec![pane(1)]), &host));

    let effects = engine.on_dump_topology_pipe(20, &host);

    assert_eq!(reasons(&effects), vec!["alive"]);
    assert_eq!(*host.pid_calls.borrow(), vec![1]);
    let topology = topology_json(run_commands(&effects)[0]);
    assert_eq!(topology["panes"][0]["pane_pid"], 101);
}

#[test]
fn canonical_room_retains_partial_tabs_and_event_enrichment_while_moving_panes() {
    let host = FakeHost::default();
    let mut room = RoomState::default();
    assert!(room.apply_manifest(
        tabs_by_index(vec![
            (0, vec![pane_in_tab(10, 0)]),
            (1, vec![pane_in_tab(20, 1)]),
        ]),
        &host,
    ));
    assert!(room.update_foreground(
        ProjectedPaneId::Terminal(10),
        Some("codex --search".to_owned()),
    ));

    assert!(!room.apply_manifest(tabs_by_index(vec![(0, vec![pane_in_tab(10, 0)])]), &host,));
    assert!(!room.apply_manifest(tabs_by_index(vec![(1, Vec::new())]), &host));
    let retained = room.published_panes();
    assert_eq!(retained.len(), 2);
    assert_eq!(retained[0].pane_command.as_deref(), Some("codex --search"));
    assert_eq!(retained[1].tab_position, 1);

    assert!(room.apply_manifest(
        tabs_by_index(vec![(0, vec![pane_in_tab(10, 0), pane_in_tab(20, 0)],)]),
        &host,
    ));
    let moved = room.published_panes();
    assert_eq!(
        moved.iter().map(|pane| pane.id).collect::<Vec<_>>(),
        vec![10, 20]
    );
    assert!(moved.iter().all(|pane| pane.tab_position == 0));
}

#[test]
fn canonical_room_ignores_command_enrichment_for_plugin_panes() {
    let host = FakeHost::default();
    let mut room = RoomState::default();
    assert!(room.apply_manifest(tabs(vec![plugin_pane(9)]), &host));

    assert!(!room.update_foreground(ProjectedPaneId::Plugin(9), Some("ignored".to_owned()),));
    assert!(room.published_panes()[0].pane_command.is_none());
}

#[test]
fn cwd_changed_updates_published_topology_and_signals() {
    let mut host = FakeHost::default();
    host.pids.insert(1, 101);
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 20, &host);

    let effects = engine.on_cwd_changed(
        ProjectedPaneId::Terminal(1),
        Some("/repo/main".to_owned()),
        200,
        &host,
    );

    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    let topology = topology_json(run_commands(&effects)[0]);
    assert_eq!(topology["panes"][0]["pane_cwd"], "/repo/main");
    assert_eq!(topology["panes"][0]["pane_pid"], 101);
}

#[test]
fn shell_command_replaces_finished_foreground_in_topology() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 20, &host);
    let _ = engine.on_command_changed(
        ProjectedPaneId::Terminal(1),
        strings(&["sleep", "5"]),
        true,
        200,
        &host,
    );

    let effects = engine.on_command_changed(
        ProjectedPaneId::Terminal(1),
        strings(&["zsh"]),
        false,
        400,
        &host,
    );

    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    let topology = topology_json(run_commands(&effects)[0]);
    assert_eq!(topology["panes"][0]["pane_command"], "zsh");
}

#[test]
fn closing_a_pane_prunes_enrichment_and_allows_a_new_lifetime_probe() {
    let mut host = FakeHost::default();
    host.pids.insert(1, 101);
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let manifest = tabs(vec![pane(1)]);
    seed_manifest(&mut engine, manifest.clone(), 20, &host);
    let _ = engine.on_cwd_changed(
        ProjectedPaneId::Terminal(1),
        Some("/old".to_owned()),
        30,
        &host,
    );
    let _ = engine.on_command_changed(
        ProjectedPaneId::Terminal(1),
        strings(&["zsh"]),
        false,
        40,
        &host,
    );

    let _ = engine.on_pane_closed(ProjectedPaneId::Terminal(1), 50, &host);
    let effects = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus_sig(&manifest),
        |_| manifest,
        200,
        &host,
    );

    assert_eq!(*host.pid_calls.borrow(), vec![1, 1]);
    let topology = topology_json(run_commands(&effects)[0]);
    assert!(topology["panes"][0].get("pane_command").is_none());
    assert!(topology["panes"][0].get("pane_cwd").is_none());
    assert_eq!(topology["panes"][0]["pane_pid"], 101);
}

#[test]
fn list_clients_publish_presence_and_unique_session_focus() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1), pane(2)]), 20, &host);

    let sample = vec![
        ProjectedClientFocus {
            client_id: 2,
            pane_id: ProjectedPaneId::Terminal(2),
        },
        ProjectedClientFocus {
            client_id: 1,
            pane_id: ProjectedPaneId::Terminal(1),
        },
        ProjectedClientFocus {
            client_id: 1,
            pane_id: ProjectedPaneId::Terminal(1),
        },
    ];
    let effects = engine.on_list_clients(sample.clone(), 30, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    let topology = topology_json(run_commands(&effects)[0]);
    assert!(topology["clients"].get("human_clients").is_none());
    assert!(topology["clients"].get("viewed_panes").is_none());
    assert_eq!(topology["clients"]["views"].as_array().unwrap().len(), 2);

    let effects = engine.on_list_clients(sample, 40, &host);
    assert!(
        run_commands(&effects).is_empty(),
        "unchanged client sample should not wake"
    );

    let effects = engine.on_list_clients(
        vec![ProjectedClientFocus {
            client_id: 1,
            pane_id: ProjectedPaneId::Terminal(1),
        }],
        50,
        &host,
    );
    assert!(run_commands(&effects).is_empty());
    let effects = engine.on_timer(30 + POKE_FLOOR_MS, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
}

fn client(client_id: u16, pane_id: ProjectedPaneId) -> ProjectedClientFocus {
    ProjectedClientFocus { client_id, pane_id }
}

fn seed_switch_room(engine: &mut Engine, host: &FakeHost) -> BTreeMap<usize, String> {
    let names = BTreeMap::from([(0, "tab-0".to_owned()), (1, "tab-1".to_owned())]);
    let _ = engine.on_tab_update(
        Some(0),
        names.clone(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        20,
        host,
    );
    seed_manifest(
        engine,
        tabs_by_index(vec![
            (0, vec![pane_in_tab(1, 0)]),
            (1, vec![pane_in_tab(10, 1), pane_in_tab(11, 1)]),
        ]),
        30,
        host,
    );
    let _ = engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 40, host);
    let _ = engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 50, host);
    names
}

#[test]
fn unchanged_pane_update_skips_projection_and_client_query() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let manifest = tabs(vec![pane(1), pane(2)]);
    let focus = focus_sig_with_focused(&manifest, |_, p| p.id == 1);
    let _ = engine.on_pane_manifest(raw_hash(&manifest), focus, |_| manifest.clone(), 20, &host);
    let _ = engine.on_list_clients(Vec::new(), 30, &host);
    let _ = engine.on_list_clients(Vec::new(), 40, &host);

    let effects = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus,
        |_| panic!("unchanged PaneUpdate must not project topology"),
        50,
        &host,
    );

    assert!(!effects.contains(&Effect::ListClients), "{effects:?}");
    assert!(run_commands(&effects).is_empty(), "{effects:?}");
}

#[test]
fn focus_only_pane_update_refreshes_clients_without_republishing_topology() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let manifest = tabs(vec![pane(1), pane(2)]);
    let initial_focus = focus_sig_with_focused(&manifest, |_, p| p.id == 1);
    let shifted_focus = focus_sig_with_focused(&manifest, |_, p| p.id == 2);
    let _ = engine.on_pane_manifest(
        raw_hash(&manifest),
        initial_focus,
        |_| manifest.clone(),
        20,
        &host,
    );
    let _ = engine.on_list_clients(Vec::new(), 30, &host);
    let _ = engine.on_list_clients(Vec::new(), 40, &host);

    let effects = engine.on_pane_manifest(
        raw_hash(&manifest),
        shifted_focus,
        |_| panic!("focus-only PaneUpdate must not project topology"),
        50,
        &host,
    );

    assert_eq!(
        effects
            .iter()
            .filter(|effect| **effect == Effect::ListClients)
            .count(),
        1,
        "{effects:?}"
    );
    assert!(run_commands(&effects).is_empty(), "{effects:?}");
}

#[test]
fn tab_update_refreshes_clients_on_floating_or_other_client_change_when_active_is_unchanged() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let names = BTreeMap::from([(0, "tab-0".to_owned()), (1, "tab-1".to_owned())]);
    let ids = BTreeMap::from([(0, 10), (1, 11)]);
    let tab_sig = |floating: bool, other: Vec<u16>| {
        policy::tab_focus_signature([
            policy::RawTabFocusFields {
                tab_id: 10,
                are_floating_panes_visible: floating,
                other_focused_clients: other,
            },
            policy::RawTabFocusFields {
                tab_id: 11,
                are_floating_panes_visible: false,
                other_focused_clients: Vec::new(),
            },
        ])
    };
    let base_sig = tab_sig(false, vec![2]);
    let _ = engine.on_tab_update(
        Some(0),
        names.clone(),
        &ids,
        &BTreeSet::from([10]),
        base_sig,
        20,
        &host,
    );
    let _ = engine.on_list_clients(Vec::new(), 30, &host);
    let _ = engine.on_list_clients(Vec::new(), 40, &host);

    // Identical TabUpdate (e.g. CLI RemoveClient broadcast) queues no ListClients.
    let same = engine.on_tab_update(
        Some(0),
        names.clone(),
        &ids,
        &BTreeSet::from([10]),
        base_sig,
        50,
        &host,
    );
    assert!(!same.contains(&Effect::ListClients), "{same:?}");

    // Toggling floating layer visibility while active tab stays Some(0) queues ListClients.
    let floating_sig = tab_sig(true, vec![2]);
    let floating = engine.on_tab_update(
        Some(0),
        names.clone(),
        &ids,
        &BTreeSet::from([10]),
        floating_sig,
        60,
        &host,
    );
    assert!(floating.contains(&Effect::ListClients), "{floating:?}");
    let _ = engine.on_list_clients(Vec::new(), 70, &host);

    // Another client leaving the tab while active tab stays Some(0) queues ListClients.
    let other_moved_sig = tab_sig(true, Vec::new());
    let other_moved = engine.on_tab_update(
        Some(0),
        names.clone(),
        &ids,
        &BTreeSet::new(),
        other_moved_sig,
        80,
        &host,
    );
    assert!(
        other_moved.contains(&Effect::ListClients),
        "{other_moved:?}"
    );
    let _ = engine.on_list_clients(Vec::new(), 90, &host);

    // Switching active tab Some(0) -> Some(1) even with a changed tab signature keeps the
    // 250 ms SwitchSettled path instead of issuing an immediate ListClients.
    let switched_sig = tab_sig(false, Vec::new());
    let switched = engine.on_tab_update(
        Some(1),
        names.clone(),
        &ids,
        &BTreeSet::new(),
        switched_sig,
        100,
        &host,
    );
    assert!(!switched.contains(&Effect::ListClients), "{switched:?}");
    assert!(
        engine
            .on_timer(100 + policy::FOCUS_SETTLE_MS, &host)
            .contains(&Effect::ListClients)
    );
    let _ = engine.on_list_clients(Vec::new(), 400, &host);

    // Detached replica (active stays None): repeated identical TabUpdate queues no ListClients,
    // while a tab-focus change still refreshes clients.
    let detached = engine.on_tab_update(
        None,
        names.clone(),
        &ids,
        &BTreeSet::new(),
        switched_sig,
        500,
        &host,
    );
    assert!(
        detached.contains(&Effect::ListClients),
        "Some->None refreshes: {detached:?}"
    );
    let _ = engine.on_list_clients(Vec::new(), 510, &host);
    let detached_repeat = engine.on_tab_update(
        None,
        names.clone(),
        &ids,
        &BTreeSet::new(),
        switched_sig,
        520,
        &host,
    );
    assert!(
        !detached_repeat.contains(&Effect::ListClients),
        "unchanged None->None must not spam ListClients: {detached_repeat:?}"
    );
    let detached_changed = engine.on_tab_update(
        None,
        names,
        &ids,
        &BTreeSet::from([10]),
        base_sig,
        530,
        &host,
    );
    assert!(
        detached_changed.contains(&Effect::ListClients),
        "changed None->None refreshes: {detached_changed:?}"
    );
}

#[test]
fn baseline_manifest_queues_follow_up_after_grant_query_and_coalesces_on_cached_grant() {
    let host = FakeHost::default();
    let manifest = tabs(vec![pane(1), pane(2)]);
    let focus = focus_sig_with_focused(&manifest, |_, p| p.id == 1);

    // Explicit grant dispatches a query before the baseline manifest arrives;
    // the baseline manifest must queue one post-manifest follow-up.
    let mut explicit = Engine::new(0, config());
    let granted = explicit.on_permission_granted(10, &host);
    assert!(granted.contains(&Effect::ListClients), "{granted:?}");
    let baseline =
        explicit.on_pane_manifest(raw_hash(&manifest), focus, |_| manifest.clone(), 20, &host);
    assert!(!baseline.contains(&Effect::ListClients), "{baseline:?}");
    let after_first_reply =
        explicit.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(1))], 30, &host);
    assert!(
        after_first_reply.contains(&Effect::ListClients),
        "baseline manifest must queue a follow-up query after a pre-manifest grant query: {after_first_reply:?}"
    );
    let after_follow_up =
        explicit.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(1))], 40, &host);
    assert!(
        !after_follow_up.contains(&Effect::ListClients),
        "{after_follow_up:?}"
    );

    // Cached grant: first manifest flips granted and baselines focus in one
    // turn, coalescing to a single ListClients query.
    let mut cached = Engine::new(0, config());
    let first =
        cached.on_pane_manifest(raw_hash(&manifest), focus, |_| manifest.clone(), 20, &host);
    assert_eq!(
        first
            .iter()
            .filter(|effect| **effect == Effect::ListClients)
            .count(),
        1,
        "{first:?}"
    );
    let reply = cached.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(1))], 30, &host);
    assert!(
        !reply.contains(&Effect::ListClients),
        "cached-grant baseline must coalesce to one query: {reply:?}"
    );
}

#[test]
fn focus_moving_user_actions_schedule_settled_client_query_for_any_client_or_cli() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    // Ungranted replicas ignore focus actions too.
    assert!(
        engine
            .on_user_action(17, None, false, true, 5, &host)
            .is_empty()
    );

    grant(&mut engine, 10, &host);
    let manifest = tabs(vec![pane(1), pane(2)]);
    let focus = focus_sig_with_focused(&manifest, |_, p| p.id == 1);
    let _ = engine.on_pane_manifest(raw_hash(&manifest), focus, |_| manifest.clone(), 20, &host);
    let _ = engine.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(1))], 30, &host);
    let _ = engine.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(1))], 40, &host);

    // Own-client focus action publishes input on the leading edge and arms a
    // 50 ms settle timer rather than querying synchronously.
    let own = engine.on_user_action(17, None, false, true, 100, &host);
    assert!(reasons(&own).contains(&"input"), "{own:?}");
    assert!(!own.contains(&Effect::ListClients), "{own:?}");
    assert!(
        own.contains(&Effect::SetTimeout(policy::ACTION_FOCUS_SETTLE_MS)),
        "{own:?}"
    );
    assert!(
        !engine
            .on_timer(100 + policy::ACTION_FOCUS_SETTLE_MS - 1, &host)
            .contains(&Effect::ListClients)
    );
    let due = engine.on_timer(100 + policy::ACTION_FOCUS_SETTLE_MS, &host);
    assert!(due.contains(&Effect::ListClients), "{due:?}");
    let _ = engine.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(2))], 160, &host);

    // Non-focus own-client typing never arms a 50 ms focus settle query.
    let typing = engine.on_user_action(17, None, false, false, 2_000, &host);
    assert!(reasons(&typing).contains(&"input"), "{typing:?}");
    assert!(
        !typing.contains(&Effect::SetTimeout(policy::ACTION_FOCUS_SETTLE_MS)),
        "{typing:?}"
    );
    assert!(
        !engine
            .on_timer(2_000 + policy::ACTION_FOCUS_SETTLE_MS, &host)
            .contains(&Effect::ListClients)
    );

    // Another client's broadcast focus action on the unmuted writer publishes
    // no input clock for this replica's client, but still queries clients after
    // ACTION_FOCUS_SETTLE_MS.
    let other = engine.on_user_action(18, None, false, true, 3_000, &host);
    assert!(!reasons(&other).contains(&"input"), "{other:?}");
    assert!(!other.contains(&Effect::ListClients), "{other:?}");
    assert!(
        other.contains(&Effect::SetTimeout(policy::ACTION_FOCUS_SETTLE_MS)),
        "{other:?}"
    );
    let other_due = engine.on_timer(3_000 + policy::ACTION_FOCUS_SETTLE_MS, &host);
    assert!(other_due.contains(&Effect::ListClients), "{other_due:?}");
    let _ = engine.on_list_clients(vec![client(18, ProjectedPaneId::Terminal(2))], 3_060, &host);

    // CLI-sourced focus action skips input tracking and queries after 50 ms.
    let cli = engine.on_user_action(17, Some(2), false, true, 4_000, &host);
    assert!(!reasons(&cli).contains(&"input"), "{cli:?}");
    assert!(
        cli.contains(&Effect::SetTimeout(policy::ACTION_FOCUS_SETTLE_MS)),
        "{cli:?}"
    );
    let cli_due = engine.on_timer(4_000 + policy::ACTION_FOCUS_SETTLE_MS, &host);
    assert!(cli_due.contains(&Effect::ListClients), "{cli_due:?}");
}

#[test]
fn hover_motion_schedules_focus_query_only_when_focus_follows_mouse_is_enabled() {
    let host = FakeHost::default();
    let mut default_engine = Engine::new(0, config());
    grant(&mut default_engine, 10, &host);
    let _ = default_engine.on_list_clients(Vec::new(), 20, &host);
    assert!(
        default_engine
            .on_user_action(17, None, true, false, 100, &host)
            .is_empty()
    );
    assert!(
        !default_engine
            .on_timer(100 + policy::ACTION_FOCUS_SETTLE_MS, &host)
            .contains(&Effect::ListClients)
    );

    let mut ffm_config = config();
    ffm_config
        .session_options
        .push(("focus_follows_mouse".to_owned(), "true".to_owned()));
    let mut ffm_engine = Engine::new(0, ffm_config);
    grant(&mut ffm_engine, 10, &host);
    let _ = ffm_engine.on_list_clients(Vec::new(), 20, &host);
    let hover = ffm_engine.on_user_action(18, None, true, false, 100, &host);
    assert!(!reasons(&hover).contains(&"input"), "{hover:?}");
    assert!(
        hover.contains(&Effect::SetTimeout(policy::ACTION_FOCUS_SETTLE_MS)),
        "{hover:?}"
    );
    let due = ffm_engine.on_timer(100 + policy::ACTION_FOCUS_SETTLE_MS, &host);
    assert!(due.contains(&Effect::ListClients), "{due:?}");
}

#[test]
fn muted_replica_queues_action_focus_without_arming_settle_timer() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let _ = engine.on_list_clients(Vec::new(), 20, &host);
    let _ = engine.on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":40}"#));
    assert!(engine.muted);

    // Other-client focus action while muted queues a general observation with
    // no 50 ms timer and no immediate query.
    let other = engine.on_user_action(18, None, false, true, 100, &host);
    assert!(other.is_empty(), "{other:?}");

    // Own-client focus action while muted still publishes input, but arms no
    // 50 ms settle timer.
    let own = engine.on_user_action(17, None, false, true, 110, &host);
    assert!(reasons(&own).contains(&"input"), "{own:?}");
    assert!(
        !own.contains(&Effect::SetTimeout(policy::ACTION_FOCUS_SETTLE_MS)),
        "{own:?}"
    );
    assert!(
        !engine
            .on_timer(110 + policy::ACTION_FOCUS_SETTLE_MS, &host)
            .contains(&Effect::ListClients)
    );

    // Unmuting via an accepted topology result dispatches the queued query.
    let unmuted = engine.on_run_command_result(Some(0), Some(120), 200, &host, false);
    assert!(unmuted.contains(&Effect::ListClients), "{unmuted:?}");
}

#[test]
fn action_focus_burst_coalesces_and_is_superseded_by_manifest_or_tab_switch() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let names = seed_switch_room(&mut engine, &host);
    let manifest = tabs_by_index(vec![
        (0, vec![pane_in_tab(1, 0)]),
        (1, vec![pane_in_tab(10, 1), pane_in_tab(11, 1)]),
    ]);

    // Rapid focus burst coalesces to one query after the last action settles.
    let first = engine.on_user_action(18, None, false, true, 100, &host);
    assert!(
        first.contains(&Effect::SetTimeout(policy::ACTION_FOCUS_SETTLE_MS)),
        "{first:?}"
    );
    let second = engine.on_user_action(18, None, false, true, 120, &host);
    assert!(!second.contains(&Effect::ListClients), "{second:?}");
    let early = engine.on_timer(100 + policy::ACTION_FOCUS_SETTLE_MS, &host);
    assert!(!early.contains(&Effect::ListClients), "{early:?}");
    assert!(early.contains(&Effect::SetTimeout(20)), "{early:?}");
    let settled = engine.on_timer(120 + policy::ACTION_FOCUS_SETTLE_MS, &host);
    assert!(settled.contains(&Effect::ListClients), "{settled:?}");
    let _ = engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 200, &host);

    // A focus-changing PaneUpdate supersedes the pending 50 ms action deadline.
    let _ = engine.on_user_action(18, None, false, true, 300, &host);
    let shifted = focus_sig_with_focused(&manifest, |_, p| p.id == 10);
    let manifest_effects = engine.on_pane_manifest(
        raw_hash(&manifest),
        shifted,
        |_| manifest.clone(),
        310,
        &host,
    );
    assert!(
        manifest_effects.contains(&Effect::ListClients),
        "{manifest_effects:?}"
    );
    let _ = engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(10))], 320, &host);
    assert!(
        !engine
            .on_timer(300 + policy::ACTION_FOCUS_SETTLE_MS, &host)
            .contains(&Effect::ListClients),
        "manifest focus query must clear the superseded action timer"
    );

    // A Some(old) -> Some(new) TabUpdate switch supersedes the 50 ms deadline
    // with the 250 ms SwitchSettled deadline.
    let _ = engine.on_user_action(18, None, false, true, 400, &host);
    let switch = engine.on_tab_update(
        Some(1),
        names,
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        410,
        &host,
    );
    assert!(!switch.contains(&Effect::ListClients), "{switch:?}");
    assert!(
        !engine
            .on_timer(400 + policy::ACTION_FOCUS_SETTLE_MS, &host)
            .contains(&Effect::ListClients),
        "tab switch must supersede the 50 ms action timer"
    );
    assert!(
        engine
            .on_timer(410 + policy::FOCUS_SETTLE_MS, &host)
            .contains(&Effect::ListClients)
    );
}

#[test]
fn roster_change_publishes_immediately_without_stale_focus() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_switch_room(&mut engine, &host);
    let _ = engine.on_timer(400, &host);
    let manifest = tabs_by_index(vec![(
        1,
        vec![pane_in_tab(10, 1), pane_in_tab(11, 1), pane_in_tab(12, 1)],
    )]);

    let effects = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus_sig(&manifest),
        |_| manifest,
        1000,
        &host,
    );
    assert_eq!(
        reasons(&effects),
        vec!["panes-changed"],
        "the roster cannot wait for clients"
    );
    assert!(effects.contains(&Effect::ListClients));
    let topology = topology_json(run_commands(&effects)[0]);
    assert_eq!(topology["panes"].as_array().unwrap().len(), 4);
    assert_eq!(topology["clients_withheld"], true);
    assert!(topology.get("clients").is_none());
    assert!(topology.get("focused_pane").is_none());

    let effects =
        engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(12))], 1150, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    let topology = topology_json(run_commands(&effects)[0]);
    assert_eq!(topology["clients"]["views"][0]["pane_id"]["id"], 12);
    assert!(topology.get("clients_withheld").is_none());
    assert_eq!(topology["panes"].as_array().unwrap().len(), 4);
}

#[test]
fn pre_manifest_reply_keeps_clients_omitted_until_a_fresh_unchanged_sample() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_switch_room(&mut engine, &host);
    let _ = engine.on_timer(400, &host);
    let manifest = tabs_by_index(vec![(
        1,
        vec![pane_in_tab(10, 1), pane_in_tab(11, 1), pane_in_tab(12, 1)],
    )]);
    assert!(
        engine
            .on_session_update(Some(1), 900, &host)
            .contains(&Effect::ListClients)
    );
    let _ = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus_sig(&manifest),
        |_| manifest,
        1000,
        &host,
    );

    let effects =
        engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 1010, &host);
    assert!(
        run_commands(&effects).is_empty(),
        "an older query cannot release the roster wake"
    );
    assert!(effects.contains(&Effect::ListClients));
    let effects = engine.on_dump_topology_pipe(1011, &host);
    let topology = topology_json(run_commands(&effects)[0]);
    assert!(topology.get("clients").is_none());
    assert!(topology.get("focused_pane").is_none());
    let effects =
        engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 1120, &host);
    assert_eq!(
        reasons(&effects),
        vec!["panes-changed"],
        "an unchanged fresh sample must republish"
    );
    assert_eq!(
        topology_json(run_commands(&effects)[0])["clients"]["views"][0]["pane_id"]["id"],
        1
    );
    assert!(run_commands(&engine.on_timer(1121, &host)).is_empty());
}

#[test]
fn roster_and_tab_switch_omit_clients_until_the_settled_sample() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let names = seed_switch_room(&mut engine, &host);
    let _ = engine.on_timer(400, &host);
    let manifest = tabs_by_index(vec![(
        1,
        vec![pane_in_tab(10, 1), pane_in_tab(11, 1), pane_in_tab(12, 1)],
    )]);
    let _ = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus_sig(&manifest),
        |_| manifest,
        1000,
        &host,
    );
    let _ = engine.on_tab_update(
        Some(1),
        names,
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        1010,
        &host,
    );

    let effects =
        engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 1200, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    let topology = topology_json(run_commands(&effects)[0]);
    assert!(
        topology.get("clients").is_none(),
        "a general reply during a switch is not settled evidence"
    );
    assert_eq!(topology["clients_withheld"], true);
    assert!(topology.get("focused_pane").is_none());
    let effects = engine.on_timer(1010 + policy::FOCUS_SETTLE_MS, &host);
    assert!(run_commands(&effects).is_empty());
    assert!(effects.contains(&Effect::ListClients));
    let effects =
        engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(12))], 1360, &host);
    assert!(reasons(&effects).contains(&"panes-changed"));
    assert!(reasons(&effects).contains(&"switch-settled"));
    for argv in run_commands(&effects) {
        assert!(topology_json(argv).get("clients_withheld").is_none());
        assert_eq!(
            topology_json(argv)["clients"]["views"][0]["pane_id"]["id"],
            12
        );
    }
}

#[test]
fn roster_change_omits_clients_without_a_reply_or_settle_poke() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_switch_room(&mut engine, &host);
    let _ = engine.on_timer(400, &host);
    let manifest = tabs_by_index(vec![(
        1,
        vec![pane_in_tab(10, 1), pane_in_tab(11, 1), pane_in_tab(12, 1)],
    )]);
    let effects = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus_sig(&manifest),
        |_| manifest,
        1000,
        &host,
    );
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    assert!(
        !has_timeout(&effects, 250),
        "no follow-up settle timer is armed after a roster change: {effects:?}",
    );
    let topology = topology_json(run_commands(&effects)[0]);
    assert!(topology.get("clients").is_none());
    assert!(topology.get("focused_pane").is_none());
    assert_eq!(topology["clients_withheld"], true);
    assert!(run_commands(&engine.on_timer(1250, &host)).is_empty());
    assert!(run_commands(&engine.on_timer(1500, &host)).is_empty());
    let effects = engine.on_dump_topology_pipe(2000, &host);
    assert!(
        topology_json(run_commands(&effects)[0])
            .get("clients")
            .is_none()
    );
    assert!(
        topology_json(run_commands(&effects)[0])
            .get("focused_pane")
            .is_none()
    );
}

#[test]
fn immediate_dump_omits_the_stale_sample_without_delaying_alive() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_switch_room(&mut engine, &host);
    let _ = engine.on_timer(400, &host);
    let manifest = tabs_by_index(vec![(
        1,
        vec![pane_in_tab(10, 1), pane_in_tab(11, 1), pane_in_tab(12, 1)],
    )]);
    let _ = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus_sig(&manifest),
        |_| manifest,
        1000,
        &host,
    );

    let effects = engine.on_dump_topology_pipe(1001, &host);
    assert_eq!(reasons(&effects), vec!["alive"]);
    assert!(
        topology_json(run_commands(&effects)[0])
            .get("clients")
            .is_none(),
        "an unthrottled dump cannot leak the retained pre-roster sample"
    );
    assert!(
        topology_json(run_commands(&effects)[0])
            .get("focused_pane")
            .is_none()
    );
}

#[test]
fn plain_switch_keeps_clients_until_the_settled_observation() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let names = seed_switch_room(&mut engine, &host);
    let _ = engine.on_timer(400, &host);
    let _ = engine.on_tab_update(
        Some(0),
        names.clone(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        500,
        &host,
    );
    let _ = engine.on_timer(800, &host);
    let _ = engine.on_tab_update(
        Some(1),
        names,
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        1000,
        &host,
    );
    let effects = engine.on_dump_topology_pipe(1100, &host);
    assert_eq!(reasons(&effects), vec!["alive"]);
    let topology = topology_json(run_commands(&effects)[0]);
    assert!(
        topology.get("clients").is_some(),
        "a plain switch must retain its client sample in mid-switch wakes"
    );
    assert!(topology.get("clients_withheld").is_none());
    assert_eq!(topology["clients"]["views"][0]["pane_id"]["id"], 1);
    let _ = engine.on_timer(1000 + policy::FOCUS_SETTLE_MS, &host);
    let effects =
        engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 1360, &host);
    assert_eq!(reasons(&effects), vec!["switch-settled"]);
    assert_eq!(
        topology_json(run_commands(&effects)[0])["clients"]["views"][0]["pane_id"]["id"],
        1
    );
}

#[test]
fn closing_a_pane_publishes_immediately_without_stale_clients() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_switch_room(&mut engine, &host);
    let _ = engine.on_timer(400, &host);
    let effects = engine.on_pane_closed(ProjectedPaneId::Terminal(10), 1000, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    assert!(effects.contains(&Effect::ListClients));
    let topology = topology_json(run_commands(&effects)[0]);
    assert_eq!(topology["panes"].as_array().unwrap().len(), 2);
    assert!(topology.get("clients").is_none());
    assert!(topology.get("focused_pane").is_none());
}

#[test]
fn tab_switch_emits_one_settled_observation_at_the_deadline() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let names = seed_switch_room(&mut engine, &host);

    let effects = engine.on_tab_update(
        Some(1),
        names,
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        100,
        &host,
    );
    assert!(!effects.contains(&Effect::ListClients));
    assert!(
        !engine
            .on_timer(100 + policy::FOCUS_SETTLE_MS - 1, &host)
            .contains(&Effect::ListClients)
    );

    let effects = engine.on_timer(100 + policy::FOCUS_SETTLE_MS, &host);
    assert!(effects.contains(&Effect::ListClients));
    let settled = engine.on_list_clients(
        vec![client(1, ProjectedPaneId::Terminal(10))],
        100 + policy::FOCUS_SETTLE_MS + 1,
        &host,
    );
    assert!(reasons(&settled).contains(&"switch-settled"));
    assert_eq!(
        arg_after(run_commands(&settled)[0], "--active-tab"),
        Some("1")
    );
    assert_eq!(
        arg_after(run_commands(&settled)[0], "--focus-generation"),
        Some("1")
    );
    assert_eq!(
        arg_after(run_commands(&settled)[0], "--focus-clients"),
        Some(r#"[{"client_id":1,"pane_id":{"kind":"terminal","id":10}}]"#)
    );
    let topology = topology_json(run_commands(&settled)[0]);
    assert!(topology.get("focused_pane").is_none());
    assert_eq!(topology["clients"]["views"][0]["pane_id"]["id"], 10);
    assert_eq!(
        run_commands(&settled)[0][1..4],
        ["sidebar", "wake", "--reason"],
        "plugin reports evidence and leaves classification to the host",
    );
}

#[test]
fn rapid_switch_supersedes_the_old_query() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let names = seed_switch_room(&mut engine, &host);

    let first = engine.on_tab_update(
        Some(1),
        names.clone(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        100,
        &host,
    );
    assert!(!first.contains(&Effect::ListClients));
    assert!(
        engine
            .on_timer(100 + policy::FOCUS_SETTLE_MS, &host)
            .contains(&Effect::ListClients)
    );
    let second = engine.on_tab_update(
        Some(0),
        names,
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        360,
        &host,
    );
    assert!(!second.contains(&Effect::ListClients));

    let stale = engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(11))], 370, &host);
    assert!(!reasons(&stale).contains(&"switch-settled"));

    assert!(
        engine
            .on_timer(360 + policy::FOCUS_SETTLE_MS, &host)
            .contains(&Effect::ListClients)
    );
    let latest = engine.on_list_clients(
        vec![client(1, ProjectedPaneId::Terminal(1))],
        360 + policy::FOCUS_SETTLE_MS + 1,
        &host,
    );
    assert!(reasons(&latest).contains(&"switch-settled"));
    assert_eq!(
        arg_after(run_commands(&latest)[0], "--focus-generation"),
        Some("2")
    );
}

#[test]
fn same_and_distinct_client_views_publish_without_a_focus_verdict() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1), pane(2)]), 20, &host);
    let _ = engine.on_list_clients(Vec::new(), 30, &host);
    let _ = engine.on_list_clients(Vec::new(), 40, &host);

    let effects = engine.on_list_clients(
        vec![
            client(1, ProjectedPaneId::Terminal(1)),
            client(2, ProjectedPaneId::Terminal(1)),
        ],
        50,
        &host,
    );
    assert!(run_commands(&effects).is_empty());
    let effects = engine.on_timer(30 + POKE_FLOOR_MS, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    let topology = topology_json(run_commands(&effects)[0]);
    assert!(topology.get("focused_pane").is_none());
    assert_eq!(topology["clients"]["views"].as_array().unwrap().len(), 2);

    let effects = engine.on_list_clients(
        vec![
            client(1, ProjectedPaneId::Terminal(1)),
            client(2, ProjectedPaneId::Terminal(2)),
        ],
        140,
        &host,
    );
    assert!(run_commands(&effects).is_empty());
    let effects = engine.on_timer(30 + 2 * POKE_FLOOR_MS, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    assert!(
        topology_json(run_commands(&effects)[0])
            .get("focused_pane")
            .is_none()
    );
}

#[test]
fn detached_switch_still_emits_the_settled_observation() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let names = seed_switch_room(&mut engine, &host);
    let _ = engine.on_tab_update(
        Some(1),
        names,
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        100,
        &host,
    );
    assert!(
        engine
            .on_timer(100 + policy::FOCUS_SETTLE_MS, &host)
            .contains(&Effect::ListClients)
    );
    let settled = engine.on_list_clients(Vec::new(), 100 + policy::FOCUS_SETTLE_MS + 1, &host);
    assert!(reasons(&settled).contains(&"switch-settled"));
    assert_eq!(
        arg_after(run_commands(&settled)[0], "--focus-clients"),
        Some("[]")
    );
}

#[test]
fn expired_untagged_reply_is_general_and_rearms_settled_query() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let names = seed_switch_room(&mut engine, &host);
    let _ = engine.on_tab_update(
        Some(1),
        names,
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        100,
        &host,
    );

    let expired = engine.on_timer(100 + policy::FOCUS_SETTLE_MS, &host);
    assert!(expired.contains(&Effect::ListClients));

    let stale = engine.on_list_clients(
        vec![client(1, ProjectedPaneId::Terminal(10))],
        100 + policy::FOCUS_SETTLE_MS + KEEPALIVE_MS + 1,
        &host,
    );
    assert!(!reasons(&stale).contains(&"switch-settled"));
    assert!(stale.contains(&Effect::ListClients));

    let settled = engine.on_list_clients(
        vec![client(1, ProjectedPaneId::Terminal(10))],
        100 + policy::FOCUS_SETTLE_MS + KEEPALIVE_MS + 2,
        &host,
    );
    assert!(reasons(&settled).contains(&"switch-settled"));
}

#[test]
fn plugin_client_views_publish_without_derived_presence_fields() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 20, &host);

    let effects = engine.on_list_clients(vec![client(7, ProjectedPaneId::Plugin(99))], 30, &host);
    let topology = topology_json(run_commands(&effects)[0]);
    assert!(topology["clients"].get("human_clients").is_none());
    assert!(topology["clients"].get("viewed_panes").is_none());
    assert_eq!(topology["clients"]["views"][0]["client_id"], 7);
    assert!(topology.get("focused_pane").is_none());
}

#[test]
fn session_update_and_keepalive_request_client_sample() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let _ = engine.on_list_clients(Vec::new(), 15, &host);

    let effects = engine.on_session_update(Some(1), 20, &host);
    assert!(effects.contains(&Effect::ListClients));
    let effects = engine.on_session_update(Some(1), 30, &host);
    assert!(!effects.contains(&Effect::ListClients));
    let _ = engine.on_list_clients(Vec::new(), 35, &host);

    let effects = engine.on_timer(KEEPALIVE_MS, &host);
    assert!(effects.contains(&Effect::ListClients));
    assert_eq!(reasons(&effects), vec!["alive"]);
}

#[test]
fn repeated_active_tab_update_keeps_the_original_settle_deadline() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let names = BTreeMap::from([(0, "tab-0".to_owned()), (1, "tab-1".to_owned())]);
    let _ = engine.on_tab_update(
        Some(0),
        names.clone(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        20,
        &host,
    );
    seed_manifest(
        &mut engine,
        tabs_by_index(vec![
            (0, vec![pane_in_tab(1, 0)]),
            (1, vec![pane_in_tab(10, 1), pane_in_tab(11, 1)]),
        ]),
        30,
        &host,
    );
    let _ = engine.on_list_clients(Vec::new(), 40, &host);
    let _ = engine.on_list_clients(Vec::new(), 50, &host);

    let effects = engine.on_tab_update(
        Some(1),
        names.clone(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        100,
        &host,
    );
    assert!(!effects.contains(&Effect::ListClients));

    let effects = engine.on_tab_update(
        Some(1),
        names,
        &BTreeMap::new(),
        &BTreeSet::new(),
        0,
        110,
        &host,
    );
    assert!(!effects.contains(&Effect::ListClients));
    assert!(
        engine
            .on_timer(100 + policy::FOCUS_SETTLE_MS, &host)
            .contains(&Effect::ListClients)
    );
}

#[test]
fn client_query_merge_prefers_switches_and_newer_generations() {
    let older = ClientQueryPurpose::SwitchSettled {
        generation: 1,
        tab: 1,
    };
    let newer = ClientQueryPurpose::SwitchSettled {
        generation: 2,
        tab: 0,
    };

    assert_eq!(
        latest_client_query(ClientQueryPurpose::General, older),
        older
    );
    assert_eq!(
        latest_client_query(older, ClientQueryPurpose::General),
        older
    );
    assert_eq!(latest_client_query(older, newer), newer);
    assert_eq!(latest_client_query(newer, older), newer);
}

#[test]
fn retire_pipe_mutes_same_plugin_topology_and_closes_different_older_instance() {
    let host = FakeHost::default();
    let mut same_id = Engine::new(0, config());
    grant(&mut same_id, 1, &host);
    seed_manifest(&mut same_id, tabs(vec![pane(1)]), 2, &host);

    assert!(
        same_id
            .on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":10}"#))
            .is_empty()
    );
    assert!(!same_id.on_key_pipe(Some("0")).is_empty());
    assert!(!same_id.on_key_pipe(Some("1")).is_empty());
    let effects = same_id.on_timer(KEEPALIVE_MS, &host);
    assert!(run_commands(&effects).is_empty());
    assert!(!effects.contains(&Effect::ListClients));
    let effects = same_id.on_pane_manifest(
        raw_hash(&tabs(vec![pane(1), plugin_pane(9)])),
        focus_sig(&tabs(vec![pane(1), plugin_pane(9)])),
        |_| tabs(vec![pane(1), plugin_pane(9)]),
        20,
        &host,
    );
    assert!(run_commands(&effects).is_empty());
    assert!(!effects.contains(&Effect::ListClients));
    assert!(
        same_id
            .on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":20}"#))
            .is_empty()
    );

    let effects = same_id.on_dump_topology_pipe(30, &host);
    assert_eq!(reasons(&effects), vec!["alive"]);
    assert!(run_commands(&effects)[0].contains(&"--topology".to_owned()));
    assert_eq!(
        topology_json(run_commands(&effects)[0])["clients_withheld"],
        true
    );
    assert!(!same_id.on_key_pipe(Some("0")).is_empty());
    assert!(!same_id.on_key_pipe(Some("1")).is_empty());
    assert_eq!(
        same_id.on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":40}"#)),
        Vec::new(),
        "a revived stale clone remains retireable",
    );

    let mut different_id = Engine::new(0, config());
    assert_eq!(
        different_id.on_retire_pipe(Some(r#"{"plugin_id":10,"loaded_at_ms":10}"#)),
        vec![Effect::CloseSelf]
    );
}

#[test]
fn muted_copy_still_closes_for_a_newer_generation() {
    for generation in [
        r#"{"plugin_id":10,"loaded_at_ms":10}"#,
        r#"{"plugin_id":9,"loaded_at_ms":0,"build":"new-build","config":"new-config"}"#,
    ] {
        let mut engine = Engine::new(0, config());
        assert!(
            engine
                .on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":10}"#))
                .is_empty()
        );
        assert_eq!(
            engine.on_retire_pipe(Some(generation)),
            vec![Effect::CloseSelf],
            "{generation}",
        );
    }
}

#[test]
fn retire_pipe_closes_a_newer_instance_with_the_wrong_identity() {
    let mut engine = Engine::new(100, config());

    assert_eq!(
        engine.on_retire_pipe(Some(
            r#"{"plugin_id":1,"loaded_at_ms":10,"build":"new-build","config":"new-config"}"#,
        )),
        vec![Effect::CloseSelf]
    );
}

#[test]
fn repeated_command_failures_fall_back_to_path_once_and_success_resets_the_streak() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);

    assert!(
        engine
            .on_run_command_result(None, None, 10, &host, false)
            .is_empty()
    );
    assert!(
        engine
            .on_run_command_result(Some(0), None, 20, &host, false)
            .is_empty()
    );
    assert!(
        engine
            .on_run_command_result(Some(1), None, 30, &host, false)
            .is_empty()
    );
    assert!(
        engine
            .on_run_command_result(None, None, 40, &host, false)
            .is_empty()
    );

    let effects = engine.on_run_command_result(Some(1), None, 50, &host, false);
    assert_eq!(reasons(&effects), vec!["alive"]);
    assert_eq!(run_commands(&effects).len(), 1);
    assert_eq!(
        run_commands(&effects)[0].first().map(String::as_str),
        Some("rimz")
    );

    assert!(
        engine
            .on_run_command_result(None, None, 60, &host, false)
            .is_empty()
    );
    assert!(
        engine
            .on_run_command_result(None, None, 70, &host, false)
            .is_empty()
    );
    assert!(
        engine
            .on_run_command_result(None, None, 80, &host, false)
            .is_empty(),
        "PATH mode does not keep firing fallback pokes",
    );
}

#[test]
fn key_command_results_never_change_the_wake_failure_budget_or_pinned_binary() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);
    engine.on_run_command_result(Some(1), None, 2, &host, false);
    for (now, exit) in [(3, Some(0)), (4, Some(2)), (5, None), (6, Some(1))] {
        engine.on_run_command_result(exit, None, now, &host, true);
    }
    assert_eq!(
        engine.config.rimz_bin.as_deref(),
        Some("/bin/rimz"),
        "failing key commands must never switch wakeups to PATH"
    );
    assert_eq!(
        engine.wake_fork_failures, 1,
        "key success must not reset wake failures"
    );
    assert!(matches!(
        engine.on_key_pipe(Some("0")).as_slice(),
        [Effect::RunKeyCommand { .. }]
    ));
    engine.on_run_command_result(Some(1), None, 7, &host, false);
    let effects = engine.on_run_command_result(Some(1), None, 8, &host, false);
    assert_eq!(
        run_commands(&effects)[0][0],
        "rimz",
        "wake failures still fall back"
    );
}

#[test]
fn repeated_stale_writer_rejections_mute_the_losing_plugin() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 2, &host);

    assert!(
        engine
            .on_run_command_result(
                Some(wire::STALE_WRITER_EXIT_CODE),
                Some(10),
                10,
                &host,
                false
            )
            .is_empty()
    );
    assert!(
        engine
            .on_run_command_result(Some(0), None, 15, &host, false)
            .is_empty(),
        "an unrelated successful command does not reset publish rejections",
    );
    assert!(
        engine
            .on_run_command_result(
                Some(wire::STALE_WRITER_EXIT_CODE),
                Some(20),
                20,
                &host,
                false
            )
            .is_empty()
    );
    assert!(
        engine
            .on_run_command_result(Some(2), Some(25), 25, &host, false)
            .is_empty(),
        "a failed topology fork preserves the stale-writer rejection streak",
    );
    assert_eq!(
        engine.on_run_command_result(
            Some(wire::STALE_WRITER_EXIT_CODE),
            Some(30),
            30,
            &host,
            false
        ),
        Vec::new()
    );
    assert!(engine.on_timer(40, &host).is_empty());
    let effects = engine.on_dump_topology_pipe(50, &host);
    assert_eq!(reasons(&effects), vec!["alive"]);
    assert_eq!(
        topology_json(run_commands(&effects)[0])["clients_withheld"],
        true
    );
    assert!(
        engine
            .on_run_command_result(
                Some(wire::STALE_WRITER_EXIT_CODE),
                Some(60),
                60,
                &host,
                false
            )
            .is_empty()
    );
    assert!(
        !engine.on_key_pipe(Some("0")).is_empty(),
        "revival resets the rejection streak"
    );

    let mut reset = Engine::new(0, config());
    grant(&mut reset, 1, &host);
    assert!(
        reset
            .on_run_command_result(
                Some(wire::STALE_WRITER_EXIT_CODE),
                Some(10),
                10,
                &host,
                false
            )
            .is_empty()
    );
    assert!(
        reset
            .on_run_command_result(Some(0), Some(20), 20, &host, false)
            .is_empty()
    );
    assert!(
        reset
            .on_run_command_result(
                Some(wire::STALE_WRITER_EXIT_CODE),
                Some(30),
                30,
                &host,
                false
            )
            .is_empty()
    );
}

#[test]
fn accepted_topology_unmutes_and_runs_queued_work_immediately() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 2, &host);
    let _ = engine.on_list_clients(Vec::new(), 3, &host);
    let _ = engine.on_list_clients(Vec::new(), 4, &host);
    let issued = engine.on_dump_topology_pipe(5, &host);
    let accepted_at = topology_json(run_commands(&issued)[0])["produced_at_ms"]
        .as_u64()
        .unwrap();
    for issued_at in 6..=8 {
        let _ = engine.on_run_command_result(
            Some(wire::STALE_WRITER_EXIT_CODE),
            Some(issued_at),
            10 + issued_at,
            &host,
            false,
        );
    }
    let manifest = tabs(vec![pane(1)]);
    let changed_focus = focus_sig_with_focused(&manifest, |_, p| p.id == 1);
    let queued =
        engine.on_pane_manifest(raw_hash(&manifest), changed_focus, |_| manifest, 20, &host);
    assert!(!queued.contains(&Effect::ListClients));

    let accepted = engine.on_run_command_result(Some(0), Some(accepted_at), 30, &host, false);
    assert!(
        accepted.contains(&Effect::ListClients),
        "acceptance must run the query queued while muted: {accepted:?}",
    );
    let manifest = tabs(vec![pane(1), pane(2)]);
    let effects = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus_sig(&manifest),
        |_| manifest,
        1_100,
        &host,
    );
    assert!(!run_commands(&effects).is_empty(), "{effects:?}");
}

/// Mutes a copy whose dump publication is still in flight, lets `absorb` reduce an
/// observation while muted, then accepts that publication.
fn publication_on_unmute(
    absorb: impl FnOnce(&mut Engine, &FakeHost) -> Vec<Effect>,
) -> serde_json::Value {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 2, &host);
    let _ = engine.on_list_clients(Vec::new(), 3, &host);
    let _ = engine.on_list_clients(Vec::new(), 4, &host);
    let issued = engine.on_dump_topology_pipe(5, &host);
    let accepted_at = topology_json(run_commands(&issued)[0])["produced_at_ms"]
        .as_u64()
        .unwrap();
    for issued_at in 6..=8 {
        let _ = engine.on_run_command_result(
            Some(wire::STALE_WRITER_EXIT_CODE),
            Some(issued_at),
            10 + issued_at,
            &host,
            false,
        );
    }
    assert!(run_commands(&absorb(&mut engine, &host)).is_empty());
    assert!(run_commands(&engine.on_timer(1_300, &host)).is_empty());

    let effects = engine.on_run_command_result(Some(0), Some(accepted_at), 1_500, &host, false);
    let published = run_commands(&effects);
    assert!(
        !published.is_empty(),
        "acceptance must publish what the copy reduced while muted: {effects:?}",
    );
    topology_json(published[0])
}

#[test]
fn accepted_topology_publishes_a_change_reduced_while_muted() {
    let topology = publication_on_unmute(|engine, host| {
        engine.on_cwd_changed(
            ProjectedPaneId::Terminal(1),
            Some("/new".to_owned()),
            1_000,
            host,
        )
    });
    assert_eq!(topology["panes"][0]["pane_cwd"], "/new", "{topology}");
}

#[test]
fn accepted_topology_publishes_a_client_sample_taken_while_muted() {
    let topology = publication_on_unmute(|engine, host| {
        engine.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(1))], 1_000, host)
    });
    assert_eq!(
        topology["clients"]["views"][0]["client_id"], 17,
        "{topology}"
    );
}

#[test]
fn accepted_topology_ignores_older_and_tied_rejections() {
    for rejected_at in [[4, 5, 6], [10, 10, 10]] {
        let host = FakeHost::default();
        let mut engine = Engine::new(0, config());
        grant(&mut engine, 1, &host);
        seed_manifest(&mut engine, tabs(vec![pane(1)]), 2, &host);
        let _ = engine.on_list_clients(Vec::new(), 3, &host);
        let _ = engine.on_list_clients(Vec::new(), 4, &host);
        let _ = engine.on_run_command_result(Some(0), Some(10), 20, &host, false);
        let _ = engine.on_run_command_result(Some(0), Some(3), 21, &host, false);
        for issued_at in rejected_at {
            let _ = engine.on_run_command_result(
                Some(wire::STALE_WRITER_EXIT_CODE),
                Some(issued_at),
                30,
                &host,
                false,
            );
        }
        let manifest = tabs(vec![pane(1), pane(2)]);
        let effects = engine.on_pane_manifest(
            raw_hash(&manifest),
            focus_sig(&manifest),
            |_| manifest,
            1_100,
            &host,
        );
        assert!(
            !run_commands(&effects).is_empty() && effects.contains(&Effect::ListClients),
            "late or tied rejections must not mute the accepted writer: {effects:?}",
        );
    }
}

#[test]
fn rejections_after_accepted_topology_still_mute() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 2, &host);
    let _ = engine.on_run_command_result(Some(0), Some(10), 20, &host, false);
    for issued_at in 11..=13 {
        let _ = engine.on_run_command_result(
            Some(wire::STALE_WRITER_EXIT_CODE),
            Some(issued_at),
            30,
            &host,
            false,
        );
    }
    let manifest = tabs(vec![pane(1), pane(2)]);
    let effects = engine.on_pane_manifest(
        raw_hash(&manifest),
        focus_sig(&manifest),
        |_| manifest,
        1_100,
        &host,
    );
    assert!(run_commands(&effects).is_empty(), "{effects:?}");
    assert!(!effects.contains(&Effect::ListClients), "{effects:?}");
}

#[track_caller]
fn muted_after_stale_rejections(
    engine_config: EngineConfig,
    initial_clients: Option<usize>,
    host: &FakeHost,
) -> Engine {
    let mut engine = Engine::new(0, engine_config);
    grant(&mut engine, 1, host);
    seed_manifest(&mut engine, tabs(vec![pane(1), pane(2)]), 2, host);
    let _ = engine.on_list_clients(Vec::new(), 3, host);
    let _ = engine.on_list_clients(Vec::new(), 4, host);
    if let Some(count) = initial_clients {
        let _ = engine.on_session_update(Some(count), 5, host);
        let _ = engine.on_list_clients(
            vec![
                client(17, ProjectedPaneId::Terminal(1)),
                client(57, ProjectedPaneId::Terminal(2)),
            ],
            6,
            host,
        );
    }
    for issued_at in [10, 20, 30] {
        let _ = engine.on_run_command_result(
            Some(wire::STALE_WRITER_EXIT_CODE),
            Some(issued_at),
            issued_at,
            host,
            false,
        );
    }
    assert!(engine.muted);
    engine
}

#[test]
fn client_count_drop_revives_muted_copy_and_withholds_clients_until_fresh_reply() {
    let host = FakeHost::default();
    let cases = [("stale-writer mute", false), ("retire mute", true)];
    let mut outcomes = Vec::new();
    for (label, retire_mute) in cases {
        let mut engine = if retire_mute {
            let mut engine = Engine::new(0, config());
            grant(&mut engine, 1, &host);
            seed_manifest(&mut engine, tabs(vec![pane(1), pane(2)]), 2, &host);
            let _ = engine.on_list_clients(Vec::new(), 3, &host);
            let _ = engine.on_list_clients(Vec::new(), 4, &host);
            let _ = engine.on_session_update(Some(2), 5, &host);
            let _ = engine.on_list_clients(
                vec![
                    client(17, ProjectedPaneId::Terminal(1)),
                    client(57, ProjectedPaneId::Terminal(2)),
                ],
                6,
                &host,
            );
            let _ = engine.on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":10}"#));
            assert!(engine.muted, "{label}");
            engine
        } else {
            muted_after_stale_rejections(config(), Some(2), &host)
        };

        let revived = engine.on_session_update(Some(1), 200, &host);
        let revived_reasons: Vec<String> =
            reasons(&revived).into_iter().map(str::to_owned).collect();
        let revived_withheld = run_commands(&revived)
            .first()
            .map(|argv| {
                let topology = topology_json(argv);
                topology["clients_withheld"] == true && topology.get("clients").is_none()
            })
            .unwrap_or(false);
        let revived_queried = revived.contains(&Effect::ListClients);
        let revived_rearmed = revived
            .iter()
            .any(|effect| matches!(effect, Effect::SetTimeout(_)));
        let unmuted = !engine.muted;

        // A stale-writer rejection of the withheld alive wake does not re-mute
        // because revival resets the rejection streak.
        let _ = engine.on_run_command_result(
            Some(wire::STALE_WRITER_EXIT_CODE),
            Some(200),
            205,
            &host,
            false,
        );
        let still_unmuted_after_one_rejection = !engine.muted;

        let fresh =
            engine.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(1))], 210, &host);
        let fresh_reasons: Vec<String> = reasons(&fresh).into_iter().map(str::to_owned).collect();
        let fresh_client_ids = run_commands(&fresh).first().map(|argv| {
            let topology = topology_json(argv);
            let cleared = topology.get("clients_withheld").is_none();
            let ids: Vec<u64> = topology["clients"]["views"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| entry["client_id"].as_u64())
                .collect();
            (cleared, ids)
        });

        outcomes.push((
            label,
            unmuted,
            revived_reasons,
            revived_withheld,
            revived_queried,
            revived_rearmed,
            still_unmuted_after_one_rejection,
            fresh_reasons,
            fresh_client_ids,
        ));
    }

    assert_eq!(
        outcomes,
        cases
            .map(|(label, _)| (
                label,
                true,
                vec!["alive".to_owned()],
                true,
                true,
                true,
                true,
                vec!["panes-changed".to_owned()],
                Some((true, vec![17])),
            ))
            .to_vec()
    );
}

#[test]
fn client_count_drop_with_in_flight_query_withholds_until_post_revival_reply() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 20, &host);
    let _ = engine.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(1))], 30, &host);
    let _ = engine.on_session_update(Some(2), 40, &host);
    // Keep the second query from `seed_manifest` in flight across the mute.
    for issued_at in [50, 60, 70] {
        let _ = engine.on_run_command_result(
            Some(wire::STALE_WRITER_EXIT_CODE),
            Some(issued_at),
            issued_at,
            &host,
            false,
        );
    }
    assert!(engine.muted);

    let revived = engine.on_session_update(Some(1), 200, &host);
    assert_eq!(reasons(&revived), vec!["alive"], "{revived:?}");
    assert_eq!(
        topology_json(run_commands(&revived)[0])["clients_withheld"],
        true
    );
    assert!(
        !revived.contains(&Effect::ListClients),
        "the pre-revival query is still in flight: {revived:?}",
    );

    let pre_revival_reply =
        engine.on_list_clients(vec![client(57, ProjectedPaneId::Terminal(1))], 210, &host);
    assert!(
        pre_revival_reply.contains(&Effect::ListClients),
        "pre-revival reply must issue the post-revival query: {pre_revival_reply:?}",
    );
    let mid = engine.on_dump_topology_pipe(220, &host);
    assert_eq!(
        topology_json(run_commands(&mid)[0])["clients_withheld"],
        true
    );

    let post_revival_reply =
        engine.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(1))], 350, &host);
    let topology = topology_json(run_commands(&post_revival_reply)[0]);
    assert!(topology.get("clients_withheld").is_none(), "{topology}");
    assert_eq!(topology["clients"]["views"][0]["client_id"], 17);
}

#[test]
fn non_dropping_session_updates_leave_muted_copy_muted() {
    let host = FakeHost::default();
    let cases = [
        ("count rise", Some(2), Some(3)),
        ("unchanged count", Some(2), Some(2)),
        ("absent session count", Some(2), None),
        ("first known count without prior", None, Some(1)),
        ("first known zero without prior", None, Some(0)),
    ];
    let mut outcomes = Vec::new();
    for (label, prior, next) in cases {
        let mut engine = muted_after_stale_rejections(config(), prior, &host);
        let effects = engine.on_session_update(next, 200, &host);
        outcomes.push((
            label,
            engine.muted,
            run_commands(&effects).is_empty(),
            !effects.contains(&Effect::ListClients),
        ));
    }
    assert_eq!(
        outcomes,
        cases
            .map(|(label, _, _)| (label, true, true, true))
            .to_vec()
    );

    // An absent session update preserves the prior count so a later drop still revives.
    let mut engine = muted_after_stale_rejections(config(), Some(2), &host);
    assert!(run_commands(&engine.on_session_update(None, 200, &host)).is_empty());
    let revived = engine.on_session_update(Some(1), 210, &host);
    assert!(!engine.muted, "{revived:?}");
    assert_eq!(reasons(&revived), vec!["alive"], "{revived:?}");
    assert!(revived.contains(&Effect::ListClients), "{revived:?}");

    // Attach replay on a count rise remains active without unmuting.
    let mut reconfigure = muted_after_stale_rejections(reconfigure_config(), Some(1), &host);
    let rise = reconfigure.on_session_update(Some(2), 200, &host);
    assert!(reconfigure.muted, "{rise:?}");
    assert!(
        rise.iter()
            .any(|effect| matches!(effect, Effect::Reconfigure(_))),
        "attach must still replay runtime configuration: {rise:?}",
    );
    assert!(run_commands(&rise).is_empty(), "{rise:?}");
    assert!(!rise.contains(&Effect::ListClients), "{rise:?}");
}

#[test]
fn client_count_drop_to_zero_while_muted_clears_viewed_tabs_and_revives_once() {
    let host = FakeHost::default();
    let mut engine = muted_after_stale_rejections(config(), Some(1), &host);
    let _ = engine.on_tab_update(
        Some(0),
        BTreeMap::new(),
        &BTreeMap::from([(0, 0)]),
        &BTreeSet::new(),
        0,
        50,
        &host,
    );
    assert!(engine.muted);

    let effects = engine.on_session_update(Some(0), 200, &host);
    assert!(!engine.muted, "{effects:?}");
    assert_eq!(reasons(&effects), vec!["alive"], "{effects:?}");
    assert!(effects.contains(&Effect::ListClients), "{effects:?}");
    assert!(
        !has_timeout(&effects, 0) && has_timeout(&effects, KEEPALIVE_MS - 200),
        "revival must consume the queued zero-client change instead of arming a second withheld publish: {effects:?}",
    );
    let topology = topology_json(run_commands(&effects)[0]);
    assert_eq!(topology["clients_withheld"], true, "{topology}");
    assert!(
        topology["panes"][0].get("tab_viewed").is_none(),
        "drop to zero must clear viewed-tab latches before publishing: {topology}",
    );
    assert!(
        run_commands(&engine.on_timer(200, &host)).is_empty(),
        "stepping the timer immediately after drop-to-zero revival must not publish a second withheld wake",
    );
    assert!(
        run_commands(&engine.on_timer(300, &host)).is_empty(),
        "no floor-deferred withheld publish may fire after drop-to-zero revival",
    );
    let settled = engine.on_list_clients(Vec::new(), 310, &host);
    assert_eq!(
        reasons(&settled),
        vec!["panes-changed"],
        "fresh empty client reply must publish immediately without floor delay: {settled:?}",
    );
    let settled_topology = topology_json(run_commands(&settled)[0]);
    assert!(
        settled_topology.get("clients_withheld").is_none(),
        "{settled_topology}"
    );
    assert!(
        settled_topology["panes"][0].get("tab_viewed").is_none(),
        "{settled_topology}"
    );
}

#[test]
fn client_count_drop_fences_pre_drop_rejections_for_unmuted_survivor() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1), pane(2)]), 2, &host);
    let _ = engine.on_list_clients(Vec::new(), 3, &host);
    let _ = engine.on_list_clients(Vec::new(), 4, &host);
    let _ = engine.on_session_update(Some(2), 110, &host);
    let _ = engine.on_list_clients(
        vec![
            client(17, ProjectedPaneId::Terminal(1)),
            client(57, ProjectedPaneId::Terminal(2)),
        ],
        115,
        &host,
    );

    for issued_at in [150, 180] {
        let _ = engine.on_run_command_result(
            Some(wire::STALE_WRITER_EXIT_CODE),
            Some(issued_at),
            issued_at,
            &host,
            false,
        );
    }
    assert!(!engine.muted);

    // P3 issued while the second client is still attached.
    let p3 = engine.on_dump_topology_pipe(200, &host);
    let p3_issued_at = p3.iter().find_map(|effect| match effect {
        Effect::RunCommand {
            topology_issued_at, ..
        } => *topology_issued_at,
        _ => None,
    });
    assert_eq!(p3_issued_at, Some(200), "{p3:?}");

    // Client 2 detaches before P3's exit 73 returns.
    let drop = engine.on_session_update(Some(1), 250, &host);
    assert!(drop.contains(&Effect::ListClients), "{drop:?}");
    let _ = engine.on_run_command_result(
        Some(wire::STALE_WRITER_EXIT_CODE),
        p3_issued_at,
        260,
        &host,
        false,
    );
    assert!(
        !engine.muted,
        "a pre-drop rejection arriving after a client-count drop must not mute the survivor",
    );

    let reply = engine.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(1))], 270, &host);
    assert_eq!(reasons(&reply), vec!["panes-changed"], "{reply:?}");
    let topology = topology_json(run_commands(&reply)[0]);
    let client_ids: Vec<u64> = topology["clients"]["views"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["client_id"].as_u64())
        .collect();
    assert_eq!(client_ids, vec![17], "{topology}");

    // Three genuine post-drop rejections still mute the copy.
    for issued_at in [271, 272, 273] {
        let _ = engine.on_run_command_result(
            Some(wire::STALE_WRITER_EXIT_CODE),
            Some(issued_at),
            issued_at,
            &host,
            false,
        );
    }
    assert!(engine.muted);
}

#[test]
fn revival_fences_pre_revival_and_withheld_alive_rejections() {
    let host = FakeHost::default();
    let cases = [("client-count drop", true), ("dump_topology pipe", false)];
    let mut outcomes = Vec::new();
    for (label, via_drop) in cases {
        let mut engine = muted_after_stale_rejections(config(), Some(2), &host);
        let revived = if via_drop {
            engine.on_session_update(Some(1), 200, &host)
        } else {
            engine.on_dump_topology_pipe(200, &host)
        };
        assert_eq!(reasons(&revived), vec!["alive"], "{label}: {revived:?}");

        // Two pre-revival rejections plus the withheld revival `alive` (issued at 200).
        for (issued_at, now) in [(180, 201), (190, 202), (200, 203)] {
            let _ = engine.on_run_command_result(
                Some(wire::STALE_WRITER_EXIT_CODE),
                Some(issued_at),
                now,
                &host,
                false,
            );
        }
        let unmuted_after_fenced = !engine.muted;
        let reply =
            engine.on_list_clients(vec![client(17, ProjectedPaneId::Terminal(1))], 210, &host);
        let published_clients = run_commands(&reply).first().map(|argv| {
            let topology = topology_json(argv);
            topology["clients"]["views"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| entry["client_id"].as_u64())
                .collect::<Vec<_>>()
        });

        // Three post-revival rejections still re-mute.
        for issued_at in [210, 220, 230] {
            let _ = engine.on_run_command_result(
                Some(wire::STALE_WRITER_EXIT_CODE),
                Some(issued_at),
                issued_at,
                &host,
                false,
            );
        }
        let remuted_after_post_revival = engine.muted;
        outcomes.push((
            label,
            unmuted_after_fenced,
            published_clients,
            remuted_after_post_revival,
        ));
    }
    assert_eq!(
        outcomes,
        cases
            .map(|(label, _)| (label, true, Some(vec![17]), true))
            .to_vec()
    );
}

#[test]
fn retire_pipe_ignores_equal_newer_and_invalid_generations() {
    let mut engine = Engine::new(10, config());

    assert!(
        engine
            .on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":10}"#))
            .is_empty()
    );
    assert!(
        engine
            .on_retire_pipe(Some(r#"{"plugin_id":8,"loaded_at_ms":10}"#))
            .is_empty()
    );
    assert!(engine.on_retire_pipe(Some("garbage")).is_empty());
    assert!(engine.on_retire_pipe(None).is_empty());
}

#[test]
fn timers_arm_once_supersede_earlier_deadlines_and_dispatch_due_pokes() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());

    assert_eq!(
        engine.on_load(0, &host),
        vec![Effect::SetTimeout(KEEPALIVE_MS)]
    );
    grant(&mut engine, 10, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1)]), 20, &host);

    let effects = engine.on_command_changed(
        ProjectedPaneId::Terminal(1),
        strings(&["vim"]),
        true,
        100,
        &host,
    );
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::SetTimeout(_))),
        "immediate publish arms no settle timer while keepalive is already armed: {effects:?}",
    );

    let effects = engine.on_command_changed(
        ProjectedPaneId::Terminal(1),
        strings(&["vim", "README.md"]),
        true,
        150,
        &host,
    );
    assert!(has_timeout(&effects, POKE_FLOOR_MS - 50));

    let effects = engine.on_timer(100 + POKE_FLOOR_MS, &host);
    assert_eq!(reasons(&effects), vec!["panes-changed"]);
    assert!(
        run_commands(&engine.on_timer(100 + POKE_FLOOR_MS + 250, &host)).is_empty(),
        "no follow-up settle poke fires after the floor-deferred publish",
    );
}

#[test]
fn topology_after_foreground_change_carries_overlaid_command() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 10, &host);
    let mut implicit = pane(1);
    implicit.terminal_command = None;
    seed_manifest(&mut engine, tabs(vec![implicit]), 20, &host);

    let effects = engine.on_command_changed(
        ProjectedPaneId::Terminal(1),
        strings(&["vim", "README.md"]),
        true,
        30,
        &host,
    );
    let argv = run_commands(&effects)
        .into_iter()
        .find(|argv| arg_after(argv, "--reason") == Some("panes-changed"))
        .expect("changed snapshot wake");
    let topology = topology_json(argv);

    assert_eq!(topology["panes"][0]["pane_command"], "vim README.md");
}

#[test]
fn focus_pane_pipe_requires_grant_and_ignores_missing_or_invalid_payload() {
    let host = FakeHost::default();
    let mut engine = Engine::new(0, config());
    let payload = Some(r#"{"target":"terminal_2","source":"terminal_1"}"#);

    assert!(
        engine
            .on_focus_pane_pipe(payload, Some(ProjectedPaneId::Terminal(1)), 10, &host)
            .is_empty(),
        "ungranted replica must ignore focus pipe",
    );

    grant(&mut engine, 20, &host);
    let _ = engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 25, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1), pane(2)]), 30, &host);

    assert!(
        engine
            .on_focus_pane_pipe(None, Some(ProjectedPaneId::Terminal(1)), 100, &host)
            .is_empty(),
        "None EOF payload must be ignored",
    );
    assert!(
        engine
            .on_focus_pane_pipe(
                Some("not-json"),
                Some(ProjectedPaneId::Terminal(1)),
                100,
                &host
            )
            .is_empty(),
        "invalid payload must be ignored",
    );
}

#[test]
fn focus_pane_pipe_focuses_only_when_own_focus_matches_source_and_bypasses_mute() {
    let host = FakeHost::default();
    let payload = Some(r#"{"target":"terminal_2","source":"terminal_1"}"#);

    // Unmuted replica focused on the source focuses the target and immediately
    // queues a post-focus ListClients after FocusPane.
    let mut acting = Engine::new(0, config());
    grant(&mut acting, 1, &host);
    let _ = acting.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 5, &host);
    seed_manifest(&mut acting, tabs(vec![pane(1), pane(2)]), 10, &host);
    let _ = acting.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 15, &host);

    let effects =
        acting.on_focus_pane_pipe(payload, Some(ProjectedPaneId::Terminal(1)), 100, &host);
    assert_eq!(
        effects.first(),
        Some(&Effect::FocusPane(ProjectedPaneId::Terminal(2))),
        "{effects:?}",
    );
    let focus_pos = effects
        .iter()
        .position(|effect| *effect == Effect::FocusPane(ProjectedPaneId::Terminal(2)))
        .expect("focus effect");
    let list_pos = effects
        .iter()
        .position(|effect| *effect == Effect::ListClients)
        .expect("post-focus ListClients");
    assert!(
        focus_pos < list_pos,
        "FocusPane must precede ListClients so Zellij executes focus first: {effects:?}",
    );

    // Muted replica focused on the source still focuses the target (bypassing
    // topology muting) without issuing ListClients.
    let mut muted_acting = Engine::new(0, config());
    grant(&mut muted_acting, 1, &host);
    let _ = muted_acting.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 5, &host);
    seed_manifest(&mut muted_acting, tabs(vec![pane(1), pane(2)]), 10, &host);
    assert!(
        muted_acting
            .on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":20}"#))
            .is_empty()
    );
    let effects =
        muted_acting.on_focus_pane_pipe(payload, Some(ProjectedPaneId::Terminal(1)), 100, &host);
    assert_eq!(
        effects,
        vec![Effect::FocusPane(ProjectedPaneId::Terminal(2))],
        "muted replica must still execute FocusPane without topology queries",
    );

    // Replica whose own client is on another pane or unknown does not focus.
    let mut bystander = Engine::new(0, config());
    grant(&mut bystander, 1, &host);
    let _ = bystander.on_list_clients(vec![client(2, ProjectedPaneId::Terminal(9))], 5, &host);
    seed_manifest(
        &mut bystander,
        tabs(vec![pane(1), pane(2), pane(9)]),
        10,
        &host,
    );
    for focus in [Some(ProjectedPaneId::Terminal(9)), None] {
        let effects = bystander.on_focus_pane_pipe(payload, focus, 200, &host);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::FocusPane(_))),
            "non-matching focus {focus:?} must not focus: {effects:?}",
        );
    }

    // Muted non-matching replica emits nothing at all.
    assert!(
        bystander
            .on_retire_pipe(Some(r#"{"plugin_id":9,"loaded_at_ms":20}"#))
            .is_empty()
    );
    assert!(
        bystander
            .on_focus_pane_pipe(payload, Some(ProjectedPaneId::Terminal(9)), 300, &host)
            .is_empty(),
    );
}

#[test]
fn focus_pane_pipe_forces_post_dispatch_sample_even_when_clients_stay_unchanged() {
    let host = FakeHost::default();
    let payload = Some(r#"{"target":"terminal_2","source":"terminal_1"}"#);

    // 1. Acting unmuted replica: even when ListClients returns the exact same ClientSample (e.g.,
    //    already-focused or missing target), the post-focus reply must still publish a fresh
    //    topology wake.
    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);
    seed_manifest(&mut engine, tabs(vec![pane(1), pane(2)]), 10, &host);
    let _ = engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 20, &host);
    let _ = engine.on_timer(20 + POKE_FLOOR_MS, &host);

    // Put an earlier ListClients in flight before the focus pipe arrives so we
    // also prove a pre-focus in-flight reply cannot satisfy the post-focus wake.
    let _ = engine.on_session_update(Some(2), 500, &host);
    let effects =
        engine.on_focus_pane_pipe(payload, Some(ProjectedPaneId::Terminal(1)), 510, &host);
    assert_eq!(
        effects.first(),
        Some(&Effect::FocusPane(ProjectedPaneId::Terminal(2))),
    );
    assert!(
        !effects.contains(&Effect::ListClients),
        "waits for the pre-focus in-flight query to finish before re-querying: {effects:?}",
    );

    // Pre-focus reply arrives unchanged: must NOT satisfy the post-focus publish,
    // and must immediately issue the fresh post-focus ListClients.
    let pre_reply =
        engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 520, &host);
    assert!(
        run_commands(&pre_reply).is_empty(),
        "pre-focus reply must not publish as post-focus observation: {pre_reply:?}",
    );
    assert!(
        pre_reply.contains(&Effect::ListClients),
        "must issue fresh post-focus ListClients after pre-focus reply: {pre_reply:?}",
    );

    // Post-focus reply returns the exact same sample: MUST still publish.
    let post_reply =
        engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 600, &host);
    assert_eq!(
        reasons(&post_reply),
        vec!["panes-changed"],
        "unchanged post-focus client sample must still publish: {post_reply:?}",
    );

    // 2. Unmuted non-acting replica (when a muted peer acted on another client): schedules a short
    //    settle ListClients and forces publication even if the client sample comes back unchanged.
    let mut writer = Engine::new(0, config());
    grant(&mut writer, 1, &host);
    let initial = vec![
        client(1, ProjectedPaneId::Terminal(1)),
        client(2, ProjectedPaneId::Terminal(9)),
    ];
    let _ = writer.on_list_clients(initial.clone(), 5, &host);
    seed_manifest(
        &mut writer,
        tabs(vec![pane(1), pane(2), pane(9)]),
        10,
        &host,
    );
    let _ = writer.on_list_clients(initial.clone(), 20, &host);
    let _ = writer.on_timer(20 + POKE_FLOOR_MS, &host);

    let peer_effects =
        writer.on_focus_pane_pipe(payload, Some(ProjectedPaneId::Terminal(9)), 500, &host);
    assert!(
        !peer_effects
            .iter()
            .any(|effect| matches!(effect, Effect::FocusPane(_))),
    );
    assert!(has_timeout(&peer_effects, policy::ACTION_FOCUS_SETTLE_MS));
    let timer_effects = writer.on_timer(500 + policy::ACTION_FOCUS_SETTLE_MS, &host);
    assert!(timer_effects.contains(&Effect::ListClients));
    let peer_reply = writer.on_list_clients(initial, 600, &host);
    assert_eq!(
        reasons(&peer_reply),
        vec!["panes-changed"],
        "unmuted writer observing a muted peer's focus must publish unchanged sample: {peer_reply:?}",
    );
}

#[test]
fn focus_invalidated_changed_reply_is_not_published_as_fresh_sample() {
    let host = FakeHost::default();
    let payload = Some(r#"{"target":"terminal_2","source":"terminal_1"}"#);

    let mut engine = Engine::new(0, config());
    grant(&mut engine, 1, &host);
    seed_manifest(
        &mut engine,
        tabs(vec![pane(1), pane(2), pane(3)]),
        10,
        &host,
    );
    let _ = engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(3))], 20, &host);
    let _ = engine.on_timer(20 + POKE_FLOOR_MS, &host);

    // Put a pre-focus ListClients in flight before the focus pipe arrives.
    let _ = engine.on_session_update(Some(2), 500, &host);
    let effects =
        engine.on_focus_pane_pipe(payload, Some(ProjectedPaneId::Terminal(1)), 510, &host);
    assert_eq!(
        effects.first(),
        Some(&Effect::FocusPane(ProjectedPaneId::Terminal(2))),
    );
    assert!(
        !effects.contains(&Effect::ListClients),
        "waits for the pre-focus in-flight query to finish: {effects:?}",
    );

    // Pre-focus reply arrives with a *changed* sample (e.g. click's focus on sidebar):
    // must not publish as a fresh post-focus observation and must issue the fresh query.
    let pre_reply =
        engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(1))], 520, &host);
    assert!(
        run_commands(&pre_reply).is_empty(),
        "focus-invalidated reply with changed sample must not publish: {pre_reply:?}",
    );
    assert!(
        pre_reply.contains(&Effect::ListClients),
        "must issue fresh post-focus ListClients after invalidated reply: {pre_reply:?}",
    );

    // An unrelated topology wake while the post-focus query is still in flight
    // must withhold the stale pre-focus client sample.
    let mid = engine.on_cwd_changed(
        ProjectedPaneId::Terminal(3),
        Some("/repo/work".to_owned()),
        525,
        &host,
    );
    let mid_argv = run_commands(&mid);
    assert_eq!(reasons(&mid), vec!["panes-changed"]);
    let mid_topology = topology_json(mid_argv[0]);
    assert_eq!(mid_topology["clients_withheld"], true, "{mid_topology}");
    assert!(mid_topology.get("clients").is_none(), "{mid_topology}");

    // The fresh post-focus reply clears the withhold and publishes even if it
    // matches the prior pre-focus client sample (`T == W`).
    let post_reply =
        engine.on_list_clients(vec![client(1, ProjectedPaneId::Terminal(3))], 650, &host);
    assert_eq!(
        reasons(&post_reply),
        vec!["panes-changed"],
        "fresh post-focus reply must publish: {post_reply:?}",
    );
    let post_topology = topology_json(run_commands(&post_reply)[0]);
    assert!(
        post_topology.get("clients_withheld").is_none(),
        "{post_topology}",
    );
    assert_eq!(
        post_topology["clients"]["views"][0]["pane_id"],
        serde_json::json!({"kind": "terminal", "id": 3}),
    );
}

#[test]
fn peer_focus_observation_ignores_pre_settle_queued_general_query() {
    let host = FakeHost::default();
    let payload = Some(r#"{"target":"terminal_2","source":"terminal_1"}"#);

    let mut writer = Engine::new(0, config());
    grant(&mut writer, 1, &host);
    let initial = vec![
        client(1, ProjectedPaneId::Terminal(1)),
        client(2, ProjectedPaneId::Terminal(9)),
    ];
    let manifest = tabs(vec![pane(1), pane(2), pane(9)]);
    let initial_focus = focus_sig_with_focused(&manifest, |_, p| p.id == 1);
    let shifted_focus = focus_sig_with_focused(&manifest, |_, p| p.id == 9);
    let _ = writer.on_pane_manifest(
        raw_hash(&manifest),
        initial_focus,
        |_| manifest.clone(),
        10,
        &host,
    );
    let _ = writer.on_list_clients(initial.clone(), 20, &host);
    let _ = writer.on_list_clients(initial.clone(), 30, &host);
    let _ = writer.on_timer(30 + POKE_FLOOR_MS, &host);

    // Put one ListClients in flight (at 490) and queue a General query behind it (at 495).
    let in_flight = writer.on_session_update(Some(2), 490, &host);
    assert!(in_flight.contains(&Effect::ListClients), "{in_flight:?}");
    let queued = writer.on_pane_manifest(
        raw_hash(&manifest),
        shifted_focus,
        |_| manifest.clone(),
        495,
        &host,
    );
    assert!(
        !queued.contains(&Effect::ListClients),
        "General query stays queued behind in-flight query: {queued:?}",
    );

    // At 500, focus pipe arrives on non-acting writer -> peer observation settles at 500 + 50.
    let pipe = writer.on_focus_pane_pipe(payload, Some(ProjectedPaneId::Terminal(9)), 500, &host);
    assert!(
        !pipe
            .iter()
            .any(|effect| matches!(effect, Effect::FocusPane(_))),
    );

    // At 501 (now + 1), the pre-pipe in-flight query completes and issues the already-queued
    // General query at issued_at = 501.
    let drain = writer.on_list_clients(initial.clone(), 501, &host);
    assert!(
        drain.contains(&Effect::ListClients),
        "queued General query issues at now + 1: {drain:?}",
    );

    // At 505, that General query (issued at 501 < 550) completes: must NOT satisfy
    // the peer focus observation!
    let early_reply = writer.on_list_clients(initial.clone(), 505, &host);
    assert!(
        run_commands(&early_reply).is_empty(),
        "pre-settle General query issued at now + 1 must not satisfy peer observation: {early_reply:?}",
    );

    // At 550 (now + ACTION_FOCUS_SETTLE_MS), the settle query fires and its reply publishes.
    let settle_timer = writer.on_timer(500 + policy::ACTION_FOCUS_SETTLE_MS, &host);
    assert!(
        settle_timer.contains(&Effect::ListClients),
        "settle timer must still issue ListClients: {settle_timer:?}",
    );
    let settle_reply = writer.on_list_clients(initial, 620, &host);
    assert_eq!(
        reasons(&settle_reply),
        vec!["panes-changed"],
        "post-settle peer query must publish unchanged sample: {settle_reply:?}",
    );
}
