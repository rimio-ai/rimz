#[cfg(feature = "testkit")]
#[test]
fn play_options_are_typed_and_validated_before_dispatch() {
    use clap::Parser;
    use clap::error::ErrorKind;
    use std::time::Duration;

    let parse = |args: &[&str]| {
        crate::cli::Cli::try_parse_from(
            ["rimz", "sidebar", "play", "pilot.scn"]
                .into_iter()
                .chain(args.iter().copied()),
        )
    };
    let cli = parse(&[
        "--at",
        "1m30s",
        "--theme-mode",
        "256",
        "--width",
        "54",
        "--pixel",
        "auto",
    ])
    .unwrap();
    let Some(crate::cli::Subcmd::Sidebar(super::SidebarArgs {
        command:
            super::SidebarSubcmd::Play {
                at,
                theme_mode,
                pixel,
                ..
            },
    })) = cli.subcommand
    else {
        panic!("expected play command");
    };
    assert_eq!(at, Some(Duration::from_secs(90)));
    assert_eq!(theme_mode, Some(rimz::config::ThemeMode::Indexed));
    assert_eq!(pixel, Some(rimz::config::PixelMode::Auto));

    let cli = parse(&[
        "--frames",
        "out",
        "--motion",
        "500ms..1.5s",
        "--pixel",
        "off",
    ])
    .unwrap();
    let Some(crate::cli::Subcmd::Sidebar(super::SidebarArgs {
        command: super::SidebarSubcmd::Play { motion, pixel, .. },
    })) = cli.subcommand
    else {
        panic!("expected play command");
    };
    assert_eq!(
        motion,
        Some(Duration::from_millis(500)..Duration::from_millis(1500))
    );
    assert_eq!(pixel, Some(rimz::config::PixelMode::Off));

    let cli = parse(&["--at", "0s"]).unwrap();
    let Some(crate::cli::Subcmd::Sidebar(super::SidebarArgs {
        command: super::SidebarSubcmd::Play { pixel, .. },
    })) = cli.subcommand
    else {
        panic!("expected play command");
    };
    assert_eq!(pixel, None);

    for (args, kind) in [
        (vec!["--at", "later"], ErrorKind::ValueValidation),
        (
            vec!["--frames", "out", "--motion", "1s"],
            ErrorKind::ValueValidation,
        ),
        (
            vec!["--frames", "out", "--motion", "9s..6s"],
            ErrorKind::ValueValidation,
        ),
        (
            vec!["--at", "0s", "--theme-mode", "rgb"],
            ErrorKind::InvalidValue,
        ),
        (
            vec!["--at", "0s", "--pixel", "kitty"],
            ErrorKind::InvalidValue,
        ),
        (vec!["--height", "34"], ErrorKind::MissingRequiredArgument),
        (vec!["--width", "54"], ErrorKind::MissingRequiredArgument),
        (
            vec!["--theme-mode", "auto"],
            ErrorKind::MissingRequiredArgument,
        ),
        (
            vec!["--theme-scheme", "dark"],
            ErrorKind::MissingRequiredArgument,
        ),
        (vec!["--pixel", "auto"], ErrorKind::MissingRequiredArgument),
        (
            vec!["--check", "--pixel", "auto"],
            ErrorKind::ArgumentConflict,
        ),
    ] {
        assert_eq!(parse(&args).unwrap_err().kind(), kind, "{args:?}");
    }
}

fn parse_wake(argv: &[&str]) -> Box<super::WakeArgs> {
    use clap::Parser;

    let cli = crate::cli::Cli::try_parse_from(argv.iter().copied()).expect("wake argv parses");
    let Some(crate::cli::Subcmd::Sidebar(super::SidebarArgs {
        command: super::SidebarSubcmd::Wake(args),
    })) = cli.subcommand
    else {
        panic!("expected sidebar wake command");
    };
    args
}

#[test]
fn input_wake_requires_session_client_and_action_stamp() {
    use clap::Parser;
    let base = ["rimz", "sidebar", "wake", "--reason", "input"];
    let cases: &[&[&str]] = &[
        &[
            "--session-name",
            "s",
            "--client-id",
            "7",
            "--last-input-ms",
            "1234",
        ],
        &["--client-id", "7", "--last-input-ms", "1234"],
        &["--session-name", "s", "--last-input-ms", "1234"],
        &["--session-name", "s", "--client-id", "7"],
    ];
    let accepted = cases
        .iter()
        .map(|args| {
            crate::cli::Cli::try_parse_from(base.iter().copied().chain(args.iter().copied()))
                .is_ok()
        })
        .collect::<Vec<_>>();
    assert_eq!(accepted, [true, false, false, false]);
}

#[test]
fn mode_wake_requires_session_client_mode_and_stamp() {
    use clap::Parser;
    let flags = [
        "--session-name",
        "s",
        "--client-id",
        "7",
        "--mode",
        "tmux",
        "--at-ms",
        "1234",
    ];
    let accepted = (0..=4)
        .map(|missing| {
            let args = flags
                .chunks_exact(2)
                .enumerate()
                .filter(|(i, _)| *i != missing)
                .flat_map(|(_, pair)| pair.iter().copied());
            crate::cli::Cli::try_parse_from(
                ["rimz", "sidebar", "wake", "--reason", "mode"]
                    .into_iter()
                    .chain(args),
            )
            .is_ok()
        })
        .collect::<Vec<_>>();
    assert_eq!(accepted, [false, false, false, false, true]);
}

#[test]
fn plugin_focus_argv_parses_without_workspace_id() {
    use clap::Parser;

    crate::cli::Cli::try_parse_from([
        "rimz",
        "sidebar",
        "focus",
        "--toggle",
        "--session-name",
        "s",
        "--mux",
        "zellij",
    ])
    .expect("plugin focus argv must parse");

    assert!(
        crate::cli::Cli::try_parse_from([
            "rimz",
            "sidebar",
            "focus",
            "--toggle",
            "--workspace-id",
            "ws_0123456789abcdef01234567",
            "--session-name",
            "s",
            "--mux",
            "zellij",
        ])
        .is_err(),
        "sidebar focus intentionally accepts no workspace id",
    );
}

#[test]
fn legacy_zellij_wake_shape_remains_parseable() {
    use clap::Parser;

    crate::cli::Cli::try_parse_from([
        "rimz",
        "sidebar",
        "wake",
        "--reason",
        "pane-opened",
        "--command-arg",
        "codex",
        "--focused-pane-id",
        "terminal_7",
        "--unfocused-pane-id",
        "terminal_6",
        "--topology",
        r#"{"session_name":"rimz-test","produced_at_ms":1,"panes":[]}"#,
    ])
    .expect("legacy Zellij wake parses after a host upgrade");
}

#[test]
fn plugin_wake_argv_accepts_repeated_topology_chunks() {
    use clap::Parser;

    crate::cli::Cli::try_parse_from([
        "rimz",
        "sidebar",
        "wake",
        "--reason",
        "alive",
        "--topology",
        "{\"panes\":",
        "--topology",
        "--a-chunk-may-start-with-hyphens}",
    ])
    .expect("plugin topology chunks must append in order");
}

#[test]
fn settled_switch_wake_argv_parses() {
    use clap::Parser;

    crate::cli::Cli::try_parse_from([
        "rimz",
        "sidebar",
        "wake",
        "--reason",
        "switch-settled",
        "--session-name",
        "rimz-test",
        "--active-tab",
        "1",
        "--focus-generation",
        "8",
        "--focus-clients",
        r#"[{"client_id":1,"pane_id":{"kind":"terminal","id":10}}]"#,
    ])
    .expect("settled switch wake parses");
}

#[test]
fn plugin_telemetry_decodes_structured_and_legacy_argv() {
    let structured = parse_wake(&[
        "rimz",
        "sidebar",
        "wake",
        "--reason",
        "alive",
        "--plugin-telemetry",
        r#"{"plugin_id":9,"plugin_build":"wasm-build","loaded_at_ms":1000,"mem_pages":12,"uptime_ms":34,"commands_completed":56,"commands_succeeded":49,"commands_failed":7,"stale_writer_rejections":3,"topology_failures":2,"other_failures":2,"zellij_version":"0.44.3","last_failure":{"exit_code":1,"detail":"Error: could not publish accepted topology"}}"#,
        "--plugin-mem-pages",
        "999",
    ]);
    assert_eq!(
        structured.telemetry(),
        Some(rimz::sidebar::presence::ZellijPluginTelemetry {
            plugin_id: Some(9),
            build: Some("wasm-build".to_owned()),
            loaded_at_ms: 1_000,
            pages: 12,
            uptime_ms: 34,
            commands: 56,
            commands_succeeded: Some(49),
            stale_writer_rejections: Some(3),
            topology_failures: Some(2),
            other_failures: Some(2),
            zellij_version: Some("0.44.3".to_owned()),
            last_failure: Some(rimz::diag::plugin_presence::PluginCommandFailure {
                exit_code: Some(1),
                detail: "Error: could not publish accepted topology".to_owned(),
                // This payload predates the stamp, as a plugin loaded before it
                // still sends; the cause survives without a time.
                at_ms: None,
            }),
        }),
        "structured telemetry supersedes legacy flags",
    );

    let stamped = parse_wake(&[
        "rimz",
        "sidebar",
        "wake",
        "--reason",
        "alive",
        "--plugin-telemetry",
        r#"{"plugin_id":9,"loaded_at_ms":1000,"mem_pages":12,"uptime_ms":34,"commands_completed":56,"last_failure":{"exit_code":2,"detail":"No such file or directory (os error 2)","at_ms":4242}}"#,
    ]);
    assert_eq!(
        stamped
            .telemetry()
            .and_then(|telemetry| telemetry.last_failure)
            .and_then(|failure| failure.at_ms),
        Some(4_242),
        "a stamped cause carries the time the host judges it by",
    );

    let legacy = parse_wake(&[
        "rimz",
        "sidebar",
        "wake",
        "--reason",
        "alive",
        "--plugin-id",
        "8",
        "--plugin-build",
        "old-build",
        "--plugin-loaded-at-ms",
        "900",
        "--plugin-mem-pages",
        "10",
        "--plugin-uptime-ms",
        "30",
        "--plugin-commands",
        "40",
        "--plugin-commands-failed",
        "5",
        "--plugin-zellij-version",
        "0.43.1",
    ]);
    assert_eq!(
        legacy.telemetry(),
        Some(rimz::sidebar::presence::ZellijPluginTelemetry {
            plugin_id: Some(8),
            build: Some("old-build".to_owned()),
            loaded_at_ms: 900,
            pages: 10,
            uptime_ms: 30,
            commands: 40,
            commands_succeeded: None,
            stale_writer_rejections: None,
            topology_failures: None,
            other_failures: None,
            zellij_version: Some("0.43.1".to_owned()),
            last_failure: None,
        }),
    );
}

#[test]
fn focus_repair_writer_argv_parses_structured_record() {
    use clap::Parser;
    use rimz::diag::focus_repair::{FocusRepairOutcome, FocusRepairRecord};

    let record = FocusRepairRecord {
        at: jiff::Timestamp::from_second(20).expect("timestamp"),
        nonce: Some("nonce-1".to_owned()),
        workspace_id: rimz::WorkspaceId::parse("ws_0123456789abcdef01234567").expect("workspace"),
        session_name: "room".to_owned(),
        generation: 1,
        evidence: Vec::new(),
        observed: Vec::new(),
        attempts: 1,
        target: rimz::PaneId::from_parts(rimz::MuxName::Zellij, "terminal_1"),
        outcome: FocusRepairOutcome::AcceptedUnconfirmed,
        error: None,
    };
    let record_json = serde_json::to_string(&record).expect("serialize");
    crate::cli::Cli::try_parse_from([
        "rimz",
        "sidebar",
        "record-focus-repair",
        "--record-json",
        &record_json,
    ])
    .expect("focus repair writer argv must parse");
}

#[test]
fn repair_reports_reopened_tabs_without_a_healthy_line() {
    for (count, noun) in [(1, "session"), (2, "sessions")] {
        let mut out = Vec::new();
        super::repair_report(
            &mut out,
            &rimz::reload::ReloadOutcome {
                sessions: count,
                daemon_reopened: count,
                ..Default::default()
            },
        )
        .unwrap();
        let report = anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string();
        assert!(
            report.contains(&format!(
                "Reopened the dashboard or daemons tab in {count} {noun}."
            )),
            "{report}"
        );
        assert!(!report.contains("healthy"), "{report}");
    }
}

#[test]
fn repair_reports_deferred_reopens_separately_and_returns_failure() {
    for (count, noun) in [(1, "session"), (2, "sessions")] {
        let mut out = Vec::new();
        let result = super::repair_report(
            &mut out,
            &rimz::reload::ReloadOutcome {
                sessions: count,
                daemon_reopen_deferred: count,
                ..Default::default()
            },
        );
        let report = anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string();
        assert!(
            report.contains(&format!(
                "Deferred reopening the dashboard or daemons tab in {count} {noun} (no attached client); attach and re-run `rimz sidebar repair`."
            )),
            "{report}",
        );
        assert!(
            !report.contains("sidebar repair (no attached client)"),
            "{report}"
        );
        assert!(!report.contains("healthy"), "{report}");
        assert!(result.is_err(), "a deferred reopen must exit with failure");
    }
}

#[test]
fn repair_reports_failed_reopens_and_returns_failure() {
    let mut out = Vec::new();
    let result = super::repair_report(
        &mut out,
        &rimz::reload::ReloadOutcome {
            sessions: 2,
            daemon_reopen_failed: 2,
            ..Default::default()
        },
    );
    let report = anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string();
    assert!(
        report.contains(
            "Could not reopen the dashboard or daemons tab in 2 sessions; re-run `rimz sidebar repair`."
        ),
        "{report}",
    );
    assert!(!report.contains("healthy"), "{report}");
    assert!(
        result.is_err(),
        "an incomplete reopen must exit with failure"
    );
}

#[test]
fn sidebar_close_help_names_both_background_views() {
    use clap::CommandFactory;

    let cmd = crate::cli::Cli::command();
    let close = cmd
        .find_subcommand("sidebar")
        .unwrap()
        .find_subcommand("close")
        .unwrap();
    for id in ["pane", "from_pane"] {
        let help = close
            .get_arguments()
            .find(|arg| arg.get_id() == id)
            .and_then(|arg| arg.get_help())
            .map(|help| help.to_string())
            .unwrap_or_default();
        assert!(
            help.contains("dashboard") && help.contains("rimzd"),
            "--{id} help must name both dashboard and rimzd: {help:?}",
        );
    }
}
