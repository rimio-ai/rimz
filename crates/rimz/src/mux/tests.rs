use super::*;

#[test]
fn attended_until_uses_only_the_viewing_clients_clocks() {
    use crate::ids::MuxClientId;

    let pane = PaneId::from_parts(MuxName::Tmux, "%1");
    let other = PaneId::from_parts(MuxName::Tmux, "%2");
    let a = MuxClientId::Tmux("a".to_owned());
    let b = MuxClientId::Tmux("b".to_owned());
    let mut view = ClientView {
        clients: vec![
            ClientPaneView {
                client_id: a.clone(),
                pane_id: pane.clone(),
            },
            ClientPaneView {
                client_id: b.clone(),
                pane_id: other.clone(),
            },
        ],
        ..ClientView::default()
    };
    let hold = Duration::from_secs(30);
    let deadline = |view: &ClientView| {
        typing::InputSource::ClientClocks {
            clients: &view.clients,
            input_ms: &view.presence.client_input_ms,
        }
        .deadline(&pane, Some(hold))
    };
    let mut deadlines = vec![deadline(&view)];
    view.presence.client_input_ms.insert(b.clone(), 200_000);
    deadlines.push(deadline(&view));
    view.presence.client_input_ms.insert(a, 100_000);
    deadlines.push(deadline(&view));
    view.clients[1].pane_id = pane.clone();
    deadlines.push(deadline(&view));
    assert_eq!(deadlines, [None, None, Some(130_000), Some(230_000)]);
}

#[test]
fn capture_trim_keeps_last_requested_lines() {
    let (raw, lines) = capture_tail("a\nb\nc\nd\n".to_owned(), Some(2));
    assert_eq!(lines, vec!["c", "d"]);
    assert_eq!(raw, "c\nd\n");
}

#[test]
fn capture_tail_leaves_visible_screen_unchanged() {
    let text = "a\r\nb\n \t\n\n";
    let (raw, lines) = capture_tail(text.to_owned(), None);
    assert_eq!(raw, text);
    assert_eq!(lines, ["a", "b", " \t", ""]);
}

#[test]
fn capture_tail_counts_content_before_blank_padding() {
    let (raw, lines) = capture_tail("a\nb\nc\nd\n \t\n\n".to_owned(), Some(2));
    assert_eq!(lines, ["c", "d"]);
    assert_eq!(raw, "c\nd\n");
}

#[test]
fn capture_tail_ignores_sgr_only_padding() {
    let (raw, lines) = capture_tail(
        "\x1b[31ma\n\x1b[31mb\n\x1b[m\n \x1b[0m\t\n".to_owned(),
        Some(1),
    );
    assert_eq!(lines, ["\x1b[31mb"]);
    assert_eq!(raw, "\x1b[31mb\n");
}

#[test]
fn capture_tail_keeps_short_content_and_original_newline() {
    let (raw, lines) = capture_tail("a\nb\n\n".to_owned(), Some(500));
    assert_eq!(lines, ["a", "b"]);
    assert_eq!(raw, "a\nb\n");
    let (raw, lines) = capture_tail("a\nb".to_owned(), Some(500));
    assert_eq!(lines, ["a", "b"]);
    assert_eq!(raw, "a\nb");
}

#[test]
fn command_summary_omits_the_tmux_socket() {
    let summary = args_summary("-S /run/user/1000/rimz/tmux/server list-panes -s -t room");
    assert_eq!(summary, "list-panes room ...");
}

#[test]
fn pane_from_env_value_normalizes_per_mux() {
    assert_eq!(
        pane_from_env_value(MuxName::Zellij, "3"),
        PaneId::from_parts(MuxName::Zellij, "terminal_3"),
    );
    assert_eq!(
        pane_from_env_value(MuxName::Tmux, "%5"),
        PaneId::from_parts(MuxName::Tmux, "%5"),
    );
}

#[test]
fn pane_env_pair_renders_what_own_pane_id_reads_back() {
    for (pane, key, value) in [
        (
            PaneId::from_parts(MuxName::Zellij, "terminal_3"),
            "ZELLIJ_PANE_ID",
            "3",
        ),
        (PaneId::from_parts(MuxName::Tmux, "%5"), "TMUX_PANE", "%5"),
    ] {
        let pair = pane_env_pair(&pane);
        assert_eq!(pair, Some((key, value.to_owned())), "{pane}");
        assert_eq!(pane_from_env_value(pane.mux(), value), pane);
        let env = std::collections::BTreeMap::from([(key.to_owned(), value.to_owned())]);
        let read_back = crate::utils::env::with_frame(env, std::path::PathBuf::from("/"), || {
            own_pane_id(pane.mux())
        });
        assert_eq!(read_back, Some(pane));
    }
    assert_eq!(
        pane_env_pair(&PaneId::from_parts(MuxName::Zellij, "plugin_2")),
        None
    );
}

#[test]
fn pane_backend_mismatch_is_rejected_before_running_mux_command() {
    let pane = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let err = ensure_pane_backend(&pane, MuxName::Tmux).unwrap_err();
    assert!(matches!(
        err,
        MuxErr::PaneBackendMismatch {
            expected: MuxName::Tmux,
            actual: MuxName::Zellij,
            ..
        }
    ));
}

#[test]
fn mux_err_display_summarizes_args_and_stderr() {
    let args = [
        "attach",
        "--create-background",
        "rimz-room",
        "options",
        "--default-mode",
        "locked",
        "--show-startup-tips",
        "false",
    ]
    .join(" ");
    let cases = vec![
        (
            MuxErr::Command {
                program: "zellij".to_owned(),
                args: args.clone(),
                stderr: "one\ntwo\nthree\nfour\nfive\n".to_owned(),
            },
            vec!["zellij attach rimz-room ...", "one\ntwo\nthree\nfour\n..."],
            vec!["--default-mode"],
            Some(args.as_str()),
        ),
        (
            MuxErr::Timeout {
                program: "zellij".to_owned(),
                args: "attach --create rimz-room options --default-mode locked".to_owned(),
                timeout: Duration::from_secs(8),
            },
            vec!["zellij attach rimz-room ..."],
            vec!["--default-mode"],
            None,
        ),
        (
            MuxErr::Command {
                program: "zellij".to_owned(),
                args: "action list-panes".to_owned(),
                stderr: "€".repeat(200),
            },
            vec!["..."],
            Vec::new(),
            None,
        ),
        (
            MuxErr::Command {
                program: "zellij".to_owned(),
                args: "--session rimz-room action list-panes --all".to_owned(),
                stderr: "failed".to_owned(),
            },
            vec!["zellij action list-panes ..."],
            vec!["--session"],
            None,
        ),
    ];

    for (err, expected, absent, stored_args) in cases {
        let rendered = err.to_string();
        for needle in expected {
            assert!(rendered.contains(needle), "{rendered}");
        }
        for needle in absent {
            assert!(!rendered.contains(needle), "{rendered}");
        }
        if let Some(stored_args) = stored_args {
            assert!(matches!(err, MuxErr::Command { args, .. } if args == stored_args));
        }
    }

    let timeouts = [
        (Duration::from_millis(500), "500ms"),
        (Duration::from_millis(1500), "1500ms"),
        (Duration::from_secs(8), "8s"),
        (Duration::from_secs(60), "60s"),
        (Duration::from_nanos(137_482_913), "137ms"),
        (Duration::from_micros(400), "0ms"),
    ];
    let rendered: Vec<_> = timeouts
        .iter()
        .map(|(timeout, _)| {
            MuxErr::Timeout {
                program: "zellij".to_owned(),
                args: args.clone(),
                timeout: *timeout,
            }
            .to_string()
        })
        .collect();
    let expected: Vec<_> = timeouts
        .iter()
        .map(|(_, bound)| {
            format!(
                "multiplexer command `zellij attach rimz-room ...` did not finish within {bound}; killed"
            )
        })
        .collect();
    assert_eq!(rendered, expected);
    assert!(!rendered[0].contains("0s"), "{}", rendered[0]);
}

#[test]
fn live_session_shares_pid_namespace_verifies_pane_and_server_processes() {
    let ws = crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/ns-check"));
    let session = "rimz-ns-check";
    let zellij_proc = crate::proc::ProcInfo {
        pid: 500,
        ppid: 1,
        real_uid: 1000,
        cmdline: format!("zellij --server /tmp/zellij-1000/0.41/{session}"),
    };
    let sidebar_proc = crate::proc::ProcInfo {
        pid: 600,
        ppid: 1,
        real_uid: 1000,
        cmdline: format!("rimz sidebar host --workspace {ws} --session {session}"),
    };
    let unrelated = crate::proc::ProcInfo {
        pid: 700,
        ppid: 1,
        real_uid: 1000,
        cmdline: "sleep 60".into(),
    };

    assert!(live_session_shares_pid_namespace_with(
        false,
        true,
        None,
        &[],
        &[],
        session,
        None,
        &ws,
        Some(1000),
        |_| false,
    ));
    assert!(!live_session_shares_pid_namespace_with(
        true,
        true,
        Some("4026531836"),
        &[42],
        std::slice::from_ref(&zellij_proc),
        session,
        None,
        &ws,
        Some(1000),
        |_| true,
    ));
    assert!(live_session_shares_pid_namespace_with(
        true,
        false,
        Some("4026531836"),
        &[42],
        &[],
        session,
        None,
        &ws,
        Some(1000),
        |pid| pid == 42,
    ));
    assert!(!live_session_shares_pid_namespace_with(
        true,
        false,
        Some("4026531836"),
        &[42],
        &[],
        session,
        None,
        &ws,
        Some(1000),
        |_| false,
    ));
    assert!(live_session_shares_pid_namespace_with(
        true,
        false,
        Some("4026531836"),
        &[],
        &[unrelated.clone(), zellij_proc],
        session,
        None,
        &ws,
        Some(1000),
        |pid| pid == 500,
    ));
    let id_server = crate::proc::ProcInfo {
        pid: 800,
        ppid: 1,
        real_uid: 1000,
        cmdline: "zellij --server /tmp/zellij-1000/contract_version_1/aa9d9abeffa7".into(),
    };
    for (server_socket_name, proven) in [(Some("aa9d9abeffa7"), true), (None, false)] {
        assert_eq!(
            live_session_shares_pid_namespace_with(
                true,
                false,
                Some("4026531836"),
                &[],
                std::slice::from_ref(&id_server),
                session,
                server_socket_name,
                &ws,
                Some(1000),
                |pid| pid == 800,
            ),
            proven,
        );
    }
    assert!(live_session_shares_pid_namespace_with(
        true,
        false,
        Some("4026531836"),
        &[],
        &[unrelated.clone(), sidebar_proc],
        session,
        None,
        &ws,
        Some(1000),
        |pid| pid == 600,
    ));
    assert!(!live_session_shares_pid_namespace_with(
        true,
        false,
        Some("4026531836"),
        &[],
        &[unrelated],
        session,
        None,
        &ws,
        Some(1000),
        |_| true,
    ));
}

#[test]
fn live_session_shares_pid_namespace_rejects_prefix_and_unrelated_sidebar_matches() {
    let ws = crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/ns-check"));
    let session = "rimz-ns-check";
    let check = |cmdline: String| {
        let proc = crate::proc::ProcInfo {
            pid: 600,
            ppid: 1,
            real_uid: 1000,
            cmdline,
        };
        live_session_shares_pid_namespace_with(
            true,
            false,
            Some("4026531836"),
            &[],
            std::slice::from_ref(&proc),
            session,
            None,
            &ws,
            Some(1000),
            |pid| pid == 600,
        )
    };

    for matching in [
        format!("rimz sidebar serve --workspace-id {ws} --session-name {session}"),
        format!("rimz sidebar host --workspace-id={ws} --session-name={session}"),
        format!("/usr/local/bin/rimz sidebar host --workspace {ws} --session {session}"),
    ] {
        assert!(check(matching.clone()), "{matching}");
    }
    for non_matching in [
        format!("rimz sidebar serve --workspace-id {ws}extra --session-name {session}"),
        format!("rimz sidebar serve --workspace-id {ws} --session-name {session}-2"),
        format!("rimz sidebar serve --workspace-id ws_other --session-name {session}"),
        format!("rimz sidebar serve --workspace-id {ws} --session-name other-room"),
        format!("cat /tmp/sidebar/{session} {ws}"),
        format!("rg sidebar {session} {ws}"),
    ] {
        assert!(!check(non_matching.clone()), "{non_matching}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn bwrap_private_pid_namespace_cannot_prove_host_session_and_preserves_host_pid_ns() {
    const CHILD_ENV: &str = "RIMZ_TEST_IN_BWRAP_PID_NS";
    if std::env::var_os(CHILD_ENV).is_some() {
        let host_ns = std::env::var("RIMZ_TEST_HOST_NS").expect("host ns");
        let host_pid: u32 = std::env::var("RIMZ_TEST_HOST_PID")
            .expect("host pid")
            .parse()
            .expect("numeric host pid");
        let dir = std::path::PathBuf::from(std::env::var("RIMZ_TEST_DIR").expect("dir"));
        let project = dir.join("project");
        let bin = dir.join("rimz-bin");
        let child_ns = crate::proc::pid_namespace_id().expect("child ns");
        assert_ne!(child_ns, host_ns, "bwrap must run in a distinct PID ns");

        let workspace = crate::workspace::WorkspaceResolver::resolve(&project, None).unwrap();
        let paths =
            crate::disk::paths::StatePaths::under(workspace.workspace_id.clone(), &dir).unwrap();
        let runtime =
            crate::disk::paths::RuntimePaths::under(workspace.workspace_id.clone(), &dir).unwrap();
        let shares_ns = live_session_shares_pid_namespace_for_panes(
            &[host_pid],
            &workspace.session_name,
            None,
            &workspace.workspace_id,
        );
        assert!(
            !shares_ns,
            "private PID namespace must not see host pane pid as sharing its namespace"
        );
        let store = crate::store::Store::open(paths.clone(), runtime).unwrap();
        store
            .record_room_bin_with_host_ns(&workspace, bin, "build-bwrap".into(), shares_ns)
            .expect("record room bin");
        let updated = crate::workspace::record::read(&paths.workspace_record).unwrap();
        assert_eq!(
            updated.host_pid_ns.as_deref(),
            Some(host_ns.as_str()),
            "re-recording from a private PID namespace must preserve host_pid_ns"
        );
        return;
    }

    let probe = std::process::Command::new("bwrap")
        .args([
            "--dev-bind",
            "/",
            "/",
            "--unshare-pid",
            "--proc",
            "/proc",
            "/bin/true",
        ])
        .status();
    if !matches!(probe, Ok(status) if status.success()) {
        return;
    }

    let host_ns = crate::proc::pid_namespace_id().expect("host ns");
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let bin = dir.path().join("rimz-bin");
    std::fs::write(&bin, b"rimz").unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(&project, None).unwrap();
    let paths =
        crate::disk::paths::StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime =
        crate::disk::paths::RuntimePaths::under(workspace.workspace_id.clone(), dir.path())
            .unwrap();
    let store = crate::store::Store::open(paths.clone(), runtime).unwrap();
    store
        .record_room_bin(&workspace, bin, "build-host".into())
        .unwrap();
    assert_eq!(
        crate::workspace::record::read(&paths.workspace_record)
            .unwrap()
            .host_pid_ns
            .as_deref(),
        Some(host_ns)
    );

    let output = std::process::Command::new("bwrap")
        .args([
            "--dev-bind",
            "/",
            "/",
            "--unshare-pid",
            "--proc",
            "/proc",
        ])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "mux::tests::bwrap_private_pid_namespace_cannot_prove_host_session_and_preserves_host_pid_ns",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .env("RIMZ_TEST_HOST_NS", host_ns)
        .env("RIMZ_TEST_HOST_PID", std::process::id().to_string())
        .env("RIMZ_TEST_DIR", dir.path())
        .output()
        .expect("run bwrap child test");
    assert!(
        output.status.success(),
        "bwrap child test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let after = crate::workspace::record::read(&paths.workspace_record).unwrap();
    assert_eq!(after.host_pid_ns.as_deref(), Some(host_ns));
    assert_eq!(after.rimz_build.as_deref(), Some("build-bwrap"));
}

#[test]
fn unique_live_focus_prefers_rows_and_ignores_dead_ids() {
    use crate::ids::MuxClientId;
    use std::collections::HashSet;

    let live_a = PaneId::from_parts(MuxName::Tmux, "%1");
    let dead_b = PaneId::from_parts(MuxName::Tmux, "%2");
    let live_c = PaneId::from_parts(MuxName::Tmux, "%3");
    let live = HashSet::from([live_a.clone(), live_c.clone()]);
    let row = |client: &str, pane: &PaneId| ClientPaneView {
        client_id: MuxClientId::Tmux(client.to_owned()),
        pane_id: pane.clone(),
    };

    assert_eq!(
        ClientView::unique_live_focus(
            &[row("c1", &live_a), row("c2", &dead_b)],
            std::slice::from_ref(&live_a),
            &live,
        ),
        None
    );
    assert_eq!(
        ClientView::unique_live_focus(&[], &[dead_b.clone(), live_a.clone()], &live),
        Some(live_a.clone())
    );
    assert_eq!(
        ClientView::unique_live_focus(
            &[row("c1", &live_a), row("c2", &live_a)],
            std::slice::from_ref(&live_c),
            &live,
        ),
        Some(live_a.clone())
    );
    assert_eq!(
        ClientView::unique_live_focus(&[row("c1", &live_a), row("c2", &live_c)], &[], &live),
        None
    );
}

#[test]
fn zellij_pane_env_beats_tmux_pane_env() {
    let lookup = |pairs: &[(&str, &str)]| {
        let map: BTreeMap<&str, &str> = pairs.iter().copied().collect();
        ambient_pane_id_from(|key| map.get(key).map(|value| (*value).to_owned()))
    };

    assert_eq!(
        lookup(&[("ZELLIJ_PANE_ID", "7"), ("TMUX_PANE", "%3")]),
        Some(PaneId::from_parts(MuxName::Zellij, "terminal_7"))
    );
    assert_eq!(
        lookup(&[("ZELLIJ_PANE_ID", ""), ("TMUX_PANE", "%3")]),
        Some(PaneId::from_parts(MuxName::Tmux, "%3"))
    );
    assert_eq!(
        lookup(&[("TMUX_PANE", "%3")]),
        Some(PaneId::from_parts(MuxName::Tmux, "%3"))
    );
    assert_eq!(lookup(&[("ZELLIJ_PANE_ID", ""), ("TMUX_PANE", "")]), None);
    assert_eq!(lookup(&[]), None);
}

#[test]
fn focus_index_past_the_last_pane_falls_to_the_leading_pane() {
    let pane = |cmd: &str| PaneCmd {
        argv: vec![cmd.to_owned()],
        name: None,
    };
    let layout = |focused_pane| LayoutPanes {
        columns: vec![
            LayoutColumn {
                panes: vec![pane("a"), pane("b")],
                stacked: false,
            },
            LayoutColumn {
                panes: vec![pane("c")],
                stacked: false,
            },
        ],
        focused_pane,
    };

    assert_eq!(layout(0).focus_position(), 0);
    assert_eq!(layout(2).focus_position(), 2);
    assert_eq!(layout(3).focus_position(), 0);
    assert_eq!(layout(9).focus_position(), 0);
    assert_eq!(
        LayoutPanes {
            columns: Vec::new(),
            focused_pane: 0,
        }
        .focus_position(),
        0
    );
}

#[cfg(unix)]
#[test]
fn memoized_version_counts_spawn_and_reads_nonzero_stdout() {
    let lane = crate::lane::WorkLane::Other;
    crate::lane::set(lane);
    let cache = OnceLock::new();
    let proc_before = crate::proc::testkit::spawn_count();
    let lane_before = crate::lane::spawn_count(lane);

    let first = memoized_version(
        &cache,
        &CommandSpec::new("/bin/sh").args(["-c", "printf 'zellij 0.46.0\\n'; exit 1"]),
    )
    .expect("version probe reads stdout even on nonzero exit");
    assert_eq!(first, "zellij 0.46.0");
    assert_eq!(crate::proc::testkit::spawn_count(), proc_before + 1);
    assert_eq!(crate::lane::spawn_count(lane), lane_before + 1);

    let cached = memoized_version(
        &cache,
        &CommandSpec::new("/bin/sh").args(["-c", "printf 'other\\n'"]),
    )
    .expect("cached version probe does not re-run");
    assert_eq!(cached, "zellij 0.46.0");
    assert_eq!(crate::proc::testkit::spawn_count(), proc_before + 1);
    assert_eq!(crate::lane::spawn_count(lane), lane_before + 1);
}

#[cfg(unix)]
#[test]
fn memoized_version_enforces_timeout_without_caching_failure() {
    let cache = OnceLock::new();
    let err = memoized_version_with_timeout(
        &cache,
        &CommandSpec::new("/bin/sh").args(["-c", "sleep 1"]),
        Duration::from_millis(50),
    )
    .unwrap_err();
    assert!(
        matches!(err, MuxErr::Timeout { .. }),
        "expected Timeout error, got {err:?}"
    );
    assert!(cache.get().is_none(), "timeout must not populate cache");

    let ok = memoized_version_with_timeout(
        &cache,
        &CommandSpec::new("/bin/sh").args(["-c", "printf 'tmux 3.5a\\n'"]),
        Duration::from_secs(2),
    )
    .expect("subsequent probe succeeds after timeout");
    assert_eq!(ok, "tmux 3.5a");
}
