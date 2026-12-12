#![allow(clippy::print_stdout, clippy::print_stderr)]

use super::support::*;
use rimz::mux::tab_name::TabNameIntent;

fn terminal_feature_count(stdout: &str, feature: &str) -> usize {
    stdout
        .lines()
        .filter(|line| {
            line.split_whitespace()
                .nth(1)
                .is_some_and(|value| value.trim_matches('"') == feature)
        })
        .count()
}

#[test]
fn tab_status_and_rest_only_rename_the_window() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-rename-tab";
    server.ensure_with_shell(session);
    let anchor = list_session_panes(&server, session)[0].pane_id.clone();
    assert_eq!(server.display(session, "#{automatic-rename}"), "1");

    server
        .backend
        .rename_tab(
            session,
            &anchor,
            "work ⢿",
            TabNameIntent::Status {
                observed: server.display(session, "#{window_name}"),
            },
        )
        .expect("rename pane's window");

    assert_eq!(server.display(session, "#{window_name}"), "work ⢿");
    assert_eq!(server.display(session, "#{automatic-rename}"), "0");

    server
        .backend
        .rename_tab(
            session,
            &anchor,
            "work",
            TabNameIntent::Rest {
                observed: "work ⢿".to_owned(),
            },
        )
        .expect("clear pane's window status");

    assert_eq!(server.display(session, "#{window_name}"), "work");
    assert_eq!(server.display(session, "#{automatic-rename}"), "0");
    assert_eq!(
        server.stdout(&[
            "show-options",
            "-wq",
            "-t",
            anchor.raw(),
            "automatic-rename",
        ]),
        "automatic-rename off",
        "Rest must leave the native rename-window naming policy alone",
    );
}

#[test]
fn tab_status_clear_preserves_an_intentionally_stable_name() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-stable-tab";
    server.output(&["new-session", "-d", "-s", session, "-n", "stable", "sh"]);
    assert!(!server.wait_for_panes(session, 1).is_empty());
    let anchor = list_session_panes(&server, session)[0].pane_id.clone();
    assert_eq!(server.display(session, "#{automatic-rename}"), "0");

    server
        .backend
        .rename_tab(
            session,
            &anchor,
            "stable ?",
            TabNameIntent::Status {
                observed: "stable".to_owned(),
            },
        )
        .expect("rename stable window");
    server
        .backend
        .rename_tab(
            session,
            &anchor,
            "stable",
            TabNameIntent::Rest {
                observed: "stable ?".to_owned(),
            },
        )
        .expect("clear stable window status");

    assert_eq!(server.display(session, "#{window_name}"), "stable");
    assert_eq!(server.display(session, "#{automatic-rename}"), "0");
}

#[test]
fn tab_release_restores_automatic_rename_and_clears_every_pane_pin() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-release-tab";
    server.ensure_with_shell(session);
    server.output(&["new-window", "-t", session, "-n", "opus", "sh"]);
    let anchor = PaneId::from_parts(MuxName::Tmux, server.display(session, "#{pane_id}"));
    server.output(&["split-window", "-d", "-t", anchor.raw(), "sh"]);
    let panes = list_session_panes(&server, session)
        .into_iter()
        .filter(|pane| server.display(pane.pane_id.raw(), "#{window_name}") == "opus")
        .collect::<Vec<_>>();
    assert_eq!(panes.len(), 2);
    for pane in &panes {
        server.output(&[
            "set-option",
            "-p",
            "-t",
            pane.pane_id.raw(),
            "@rimz_title",
            "opus",
        ]);
    }
    assert_eq!(server.display(anchor.raw(), "#{automatic-rename}"), "0");

    server
        .backend
        .rename_tab(
            session,
            &anchor,
            "sh",
            TabNameIntent::Release {
                observed: "opus".to_owned(),
            },
        )
        .expect("release launch name without a status marker");
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.display(anchor.raw(), "#{window_name}") != "sh" {
        assert!(
            Instant::now() < deadline,
            "released window did not become sh"
        );
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(server.display(anchor.raw(), "#{automatic-rename}"), "1");
    for option in ["automatic-rename", "@rimz_tab_base", "@rimz_tab_founders"] {
        assert_eq!(
            server.stdout(&["show-options", "-wq", "-t", anchor.raw(), option]),
            ""
        );
    }
    for pane in panes {
        assert_eq!(
            server.stdout(&[
                "show-options",
                "-pq",
                "-t",
                pane.pane_id.raw(),
                "@rimz_title"
            ]),
            ""
        );
    }
}

#[test]
fn ensure_session_applies_room_contract() {
    require_tmux!();
    let server = TmuxServer::new();
    assert_eq!(
        server.backend.list_sessions().expect("empty list_sessions"),
        Vec::<String>::new(),
        "a fresh private socket starts with no sessions",
    );
    let cwd = TempDir::new().expect("cwd tempdir");
    let workspace_id = WorkspaceId::from_project_root(cwd.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), &cwd.path().join("runtime"))
        .expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let shim_dir = TempDir::new().expect("shim tempdir");
    let marker = cwd.path().join("copilot-env.txt");
    let copilot = shim_dir.path().join("copilot");
    std::fs::write(
        &copilot,
        format!(
            "#!/bin/sh\nprintf '%s\\n%s\\n' \"$COPILOT_OTEL_FILE_EXPORTER_PATH\" \"$OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT\" > '{}'\n",
            marker.display()
        ),
    )
    .expect("write copilot shim");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&copilot, std::fs::Permissions::from_mode(0o755))
            .expect("chmod copilot shim");
    }
    let extra_env = BTreeMap::from([
        (
            "COPILOT_OTEL_FILE_EXPORTER_PATH".to_owned(),
            runtime.copilot_otel_path().to_string_lossy().into_owned(),
        ),
        (
            "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT".to_owned(),
            "false".to_owned(),
        ),
    ]);
    let opts = SessionOptions {
        truecolor: true,
        extra_env,
        ..session_opts(
            "rimz-options",
            workspace_id.clone(),
            cwd.path(),
            cwd.path(),
            None,
        )
    };
    server.backend.ensure_session(&opts).expect("ensure");
    assert_eq!(server.show_option(&["-s"], "escape-time"), "10");
    assert_eq!(server.show_option(&["-s"], "extended-keys"), "on");
    let terminal_features = server.show_option(&["-s"], "terminal-features");
    assert!(
        terminal_features.contains("extkeys"),
        "extkeys terminal-feature lets Alt+Enter reach agents as CSI-u",
    );
    assert!(
        terminal_features.contains("sync"),
        "sync terminal-feature lets tmux forward atomic redraws for flicker-free pets and TUIs",
    );
    assert!(
        terminal_features.contains("hyperlinks"),
        "hyperlinks terminal-feature lets tmux render OSC 8 links from the sidebar and panes",
    );
    let root_keys = server.list_keys("root");
    assert!(
        root_keys
            .lines()
            .any(|line| line.contains("S-Enter") && line.contains("[13;2u")),
        "S-Enter must inject CSI-u soft newline: {root_keys}"
    );
    assert!(
        root_keys
            .lines()
            .any(|line| line.contains("M-Enter") && line.contains("[13;3u")),
        "M-Enter must inject CSI-u soft newline: {root_keys}"
    );
    assert!(
        server
            .show_option(&["-s"], "user-keys[240]")
            .contains("27u"),
        "User240 must name modifier-less CSI-u Escape",
    );
    assert!(
        root_keys
            .lines()
            .any(|line| line.contains("User240") && line.contains("send-keys Escape")),
        "User240 must normalize modifier-less CSI-u to Escape: {root_keys}",
    );
    // Copy mode leaves User240 unbound, so tmux falls back to the root binding,
    // whose `send-keys Escape` runs copy mode's own Escape binding.
    server.tmux(&["set-option", "-gw", "mode-keys", "emacs"]);
    let mut client = AttachedTmuxClient::attach(&server.socket, "rimz-options", 80, 24);
    let deadline = Instant::now() + Duration::from_secs(10);
    while server.client_widths("rimz-options").is_empty() {
        assert!(Instant::now() < deadline, "client never attached");
        thread::sleep(Duration::from_millis(25));
    }
    server.tmux(&["copy-mode", "-t", "rimz-options"]);
    assert_eq!(server.display("rimz-options", "#{pane_in_mode}"), "1");
    client.send(b"\x1b[27u");
    let deadline = Instant::now() + Duration::from_secs(10);
    while server.display("rimz-options", "#{pane_in_mode}") != "0" {
        assert!(Instant::now() < deadline, "ESC[27u must leave copy mode");
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(server.show_option(&["-t", "rimz-options"], "mouse"), "on");
    assert_eq!(
        server.show_option(&["-w", "-t", "rimz-options"], "allow-passthrough"),
        "on",
    );
    let listed = server.backend.list_sessions().expect("list_sessions");
    assert!(
        listed.iter().any(|s| s == "rimz-options"),
        "expected `rimz-options` in {listed:?}",
    );
    let expected = cwd.path().display().to_string();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut current = server.pane_current_path("rimz-options");
    while current != expected && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
        current = server.pane_current_path("rimz-options");
    }
    assert_eq!(current, expected);
    let pin = show_session_environment(&server, "rimz-options", rimz::workspace::ENV_WORKSPACE_ID);
    assert_eq!(
        pin,
        format!("{}={}", rimz::workspace::ENV_WORKSPACE_ID, workspace_id,),
    );
    let root = show_session_environment(&server, "rimz-options", rimz::workspace::ENV_PROJECT_ROOT);
    assert_eq!(
        root,
        format!(
            "{}={}",
            rimz::workspace::ENV_PROJECT_ROOT,
            cwd.path().display(),
        ),
    );
    assert_eq!(
        show_session_environment(&server, "rimz-options", "COLORTERM"),
        "COLORTERM=truecolor",
    );
    assert_eq!(
        show_session_environment(&server, "rimz-options", "COPILOT_OTEL_FILE_EXPORTER_PATH"),
        format!(
            "COPILOT_OTEL_FILE_EXPORTER_PATH={}",
            runtime.copilot_otel_path().display()
        ),
    );
    assert_eq!(
        show_session_environment(
            &server,
            "rimz-options",
            "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT"
        ),
        "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT=false",
    );

    let work_pane = server
        .backend
        .list_panes(PaneListOptions {
            session_name: Some("rimz-options".to_owned()),
            ..Default::default()
        })
        .expect("list work pane")
        .panes[0]
        .pane_id
        .clone();
    server
        .backend
        .send_keys(&work_pane, ANY_SESSION, copilot.to_string_lossy().as_ref())
        .expect("type direct copilot shim");
    server
        .backend
        .send_key(&work_pane, ANY_SESSION, NamedKey::Enter)
        .expect("run direct copilot shim");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        std::fs::read_to_string(&marker).expect("direct copilot shim output"),
        format!("{}\nfalse\n", runtime.copilot_otel_path().display()),
    );

    server.tmux(&["set-option", "-sa", "terminal-features", "*:sync"]);
    let leaked_features = server.stdout(&["show-options", "-s", "terminal-features"]);
    assert_eq!(
        terminal_feature_count(&leaked_features, "*:sync"),
        2,
        "the fixture must contain the stale append entry: {leaked_features}",
    );
    let mut reasserted = opts;
    reasserted
        .extra_env
        .insert("RIMZ_TEST_REASSERT".to_owned(), "after-birth".to_owned());
    server
        .backend
        .ensure_session(&reasserted)
        .expect("reassert existing session env");
    let repaired_features = server.stdout(&["show-options", "-s", "terminal-features"]);
    assert_eq!(
        terminal_feature_count(&repaired_features, "*:sync"),
        1,
        "repeat ensure must purge stale sync entries: {repaired_features}",
    );
    assert_eq!(
        terminal_feature_count(&repaired_features, "*:extkeys"),
        1,
        "repeat ensure must keep one extkeys entry: {repaired_features}",
    );
    assert_eq!(
        terminal_feature_count(&repaired_features, "*:hyperlinks"),
        1,
        "repeat ensure must keep one hyperlinks entry: {repaired_features}",
    );
    assert_eq!(
        show_session_environment(&server, "rimz-options", "RIMZ_TEST_REASSERT"),
        "RIMZ_TEST_REASSERT=after-birth",
    );
}

#[test]
fn ensure_session_reapplies_options_to_every_open_window() {
    require_tmux!();
    let server = TmuxServer::new();
    let cwd = TempDir::new().expect("cwd tempdir");
    let session = "rimz-window-options";
    let mut opts = session_opts(
        session,
        WorkspaceId::from_project_root(cwd.path()),
        cwd.path(),
        cwd.path(),
        None,
    );
    server.backend.ensure_session(&opts).expect("birth");
    let first = server.display(session, "#{window_id}");
    let second = server.stdout(&[
        "new-window",
        "-P",
        "-F",
        "#{window_id}",
        "-t",
        session,
        "sh",
    ]);
    assert_ne!(first, second);
    server.tmux(&["select-window", "-t", &first]);
    assert_eq!(server.display(session, "#{window_id}"), first);

    opts.config.tmux = toml::from_str("pane_border_status = 'top'\nallow_passthrough = false")
        .expect("room options");
    server.backend.ensure_session(&opts).expect("reapply");
    for window in [&first, &second] {
        for (key, expected) in [("pane-border-status", "top"), ("allow-passthrough", "off")] {
            assert_eq!(
                server.stdout(&["show-options", "-wvA", "-t", window, key]),
                expected,
                "{key} on window {window}",
            );
        }
    }
    eprintln!(
        "live tmux: both open windows report pane-border-status top and allow-passthrough off"
    );
}

#[test]
fn ensure_session_diffs_window_options_at_250_windows() {
    require_tmux!();
    let server = TmuxServer::new();
    let cwd = TempDir::new().expect("cwd tempdir");
    let session = "rimz-many-window-options";
    server.output(&["new-session", "-d", "-s", session, "sleep", "120"]);
    for _ in 1..250 {
        server.output(&["new-window", "-d", "-t", session, "sleep", "120"]);
    }
    let mut opts = session_opts(
        session,
        WorkspaceId::from_project_root(cwd.path()),
        cwd.path(),
        cwd.path(),
        None,
    );
    opts.config.tmux = toml::from_str(
        "pane_border_status = 'top'\npane_border_lines = 'double'\nallow_passthrough = true\naggressive_resize = true",
    ).expect("room options");
    server
        .backend
        .ensure_session(&opts)
        .expect("apply to 250 windows");
    let windows = server.stdout(&[
        "list-windows",
        "-t",
        session,
        "-F",
        concat!(
            "#{window_id}|#{allow-passthrough}|#{aggressive-resize}|#{pane-border-status}|",
            "#{pane-border-lines}|#{@rimz_borders}|#{pane-border-format}",
        ),
    ]);
    assert_eq!(windows.lines().count(), 250);
    for window in windows.lines() {
        let (_, values) = window.split_once('|').unwrap();
        assert!(values.starts_with("on|1|top|double|1|"), "{window}");
        assert!(
            values.contains("#[fg=") && values.contains(" #{@rimz_title}} ,"),
            "{window}",
        );
    }
    let before = rimz::testkit::spawn_count();
    server
        .backend
        .ensure_session(&opts)
        .expect("unchanged ensure before pane overrides");
    let read_only_spawns = rimz::testkit::spawn_count() - before;
    for window in windows.lines().step_by(50) {
        let window = window.split_once('|').unwrap().0;
        let pane = server.display(window, "#{pane_id}");
        server.output(&["set-option", "-p", "-t", &pane, "allow-passthrough", "all"]);
        server.output(&[
            "set-option",
            "-p",
            "-t",
            &pane,
            "pane-border-format",
            "pane|format",
        ]);
    }
    let before = rimz::testkit::spawn_count();
    server
        .backend
        .ensure_session(&opts)
        .expect("unchanged ensure with pane-local overrides");
    let unchanged_spawns = rimz::testkit::spawn_count() - before;
    assert_eq!(
        unchanged_spawns, read_only_spawns,
        "active pane overrides must not add a window-option write script"
    );
    let window = windows.lines().last().unwrap().split_once('|').unwrap().0;
    server.output(&[
        "set-window-option",
        "-t",
        window,
        "aggressive-resize",
        "off",
    ]);
    let before = rimz::testkit::spawn_count();
    server
        .backend
        .ensure_session(&opts)
        .expect("repair one key");
    let repair_spawns = rimz::testkit::spawn_count() - before;
    assert_eq!(
        repair_spawns,
        unchanged_spawns + 1,
        "one changed window adds exactly one script invocation"
    );
    assert_eq!(server.display(window, "#{aggressive-resize}"), "1");
    let window = windows.lines().next().unwrap().split_once('|').unwrap().0;
    server.output(&[
        "set-window-option",
        "-t",
        window,
        "allow-passthrough",
        "all",
    ]);
    let before = rimz::testkit::spawn_count();
    server
        .backend
        .ensure_session(&opts)
        .expect("repair window-level all without changing the pane override");
    assert_eq!(
        rimz::testkit::spawn_count() - before,
        unchanged_spawns + 1,
        "window-level all differs from on even when the pane also has all"
    );
    assert_eq!(
        server.stdout(&["show-options", "-wAv", "-t", window, "allow-passthrough"]),
        "on"
    );
    assert_eq!(server.display(window, "#{allow-passthrough}"), "all");
}

#[test]
fn inherit_restores_marked_borders_and_preserves_unmarked_windows() {
    require_tmux!();
    let server = TmuxServer::new();
    let cwd = TempDir::new().expect("cwd tempdir");
    let session = "rimz-border-inheritance";
    server.ensure_with_shell(session);
    server.tmux(&["set-window-option", "-g", "pane-border-status", "bottom"]);
    server.tmux(&[
        "set-window-option",
        "-g",
        "pane-border-format",
        "user | #{pane_index}",
    ]);
    let first = server.display(session, "#{window_id}");
    let second = server.stdout(&[
        "new-window",
        "-P",
        "-F",
        "#{window_id}",
        "-t",
        session,
        "sh",
    ]);
    assert_ne!(first, second);
    server.tmux(&["select-window", "-t", &first]);
    let mut opts = session_opts(
        session,
        WorkspaceId::from_project_root(cwd.path()),
        cwd.path(),
        cwd.path(),
        None,
    );
    opts.config.tmux = toml::from_str("pane_border_status = 'top'\npane_border_lines = 'double'")
        .expect("border options");
    server.backend.ensure_session(&opts).expect("set borders");
    for window in [&first, &second] {
        for (key, expected) in [
            ("pane-border-status", "top"),
            ("pane-border-lines", "double"),
        ] {
            assert_eq!(
                server.stdout(&["show-options", "-wqv", "-t", window, key]),
                expected,
                "{key} on window {window} before removal",
            );
        }
        assert!(
            !server
                .stdout(&["show-options", "-wv", "-t", window, "pane-border-format"])
                .is_empty()
        );
    }

    let untouched = server.stdout(&[
        "new-window",
        "-d",
        "-P",
        "-F",
        "#{window_id}",
        "-t",
        session,
        "sh",
    ]);
    server.tmux(&[
        "set-window-option",
        "-t",
        &untouched,
        "pane-border-status",
        "off",
    ]);
    let legacy = server.stdout(&[
        "new-window",
        "-d",
        "-P",
        "-F",
        "#{window_id}",
        "-t",
        session,
        "sh",
    ]);
    server.tmux(&[
        "set-window-option",
        "-t",
        &legacy,
        "pane-border-status",
        "top",
    ]);
    server.tmux(&[
        "set-window-option",
        "-t",
        &legacy,
        "pane-border-format",
        "old stack",
    ]);
    server.tmux(&[
        "set-window-option",
        "-t",
        &legacy,
        "@rimz_stack_borders_owned",
        "1",
    ]);
    opts.config.tmux =
        toml::from_str("pane_border_status = 'inherit'").expect("inherit is a border policy");
    opts.config.tmux.pane_border_lines = None;
    server
        .backend
        .ensure_session(&opts)
        .expect("hand borders back");
    for window in [&first, &second, &legacy] {
        for key in [
            "pane-border-status",
            "pane-border-format",
            "pane-border-lines",
            "@rimz_borders",
            "@rimz_stack_borders_owned",
        ] {
            assert_eq!(
                server.stdout(&["show-options", "-wqv", "-t", window, key]),
                "",
                "{key} on window {window} must no longer have a local value",
            );
        }
        assert_eq!(
            server.stdout(&["show-options", "-wvA", "-t", window, "pane-border-status"]),
            "bottom",
            "window {window} must inherit the global border status",
        );
        assert_eq!(
            server.display(window, "#{E:pane-border-format}"),
            format!("user | {}", server.display(window, "#{pane_index}"))
        );
    }
    server
        .backend
        .ensure_session(&opts)
        .expect("inherit reapply");
    assert_eq!(server.display(&untouched, "#{pane-border-status}"), "off");
    assert_eq!(server.display(session, "#{window_id}"), first);
}

/// `focus_pane` lands cross-window: tmux's `select-pane` activates within its
/// window only, so the backend batches it before `select-window` to show the
/// destination with the target pane already active. A pane id resolves as a
/// window target to the window holding it. The session's current window must
/// follow the jump.

#[test]
fn list_panes_metadata_and_cross_window_focus_round_trip() {
    require_tmux!();
    let server = TmuxServer::new();
    server.ensure_with_shell("rimz-jump");
    // A second window, opened without focus so the first stays current.
    server.tmux(&["new-window", "-d", "-t", "rimz-jump", "-n", "second", "sh"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    let target = loop {
        let pane = server
            .backend
            .list_panes(PaneListOptions {
                session_name: Some("rimz-jump".to_owned()),
                ..Default::default()
            })
            .expect("list_panes")
            .panes
            .into_iter()
            .find(|pane| pane.view_name.as_deref() == Some("second"))
            .expect("the second window's pane");
        if pane.command.as_deref() == Some("sh") || Instant::now() >= deadline {
            break pane;
        }
        thread::sleep(Duration::from_millis(25));
    };
    let window = target
        .view_id
        .clone()
        .expect("tmux panes carry a window id");
    assert_eq!(target.pane_id.mux(), MuxName::Tmux);
    assert!(target.pane_id.raw().starts_with('%'));
    assert_eq!(target.session_name, "rimz-jump");
    assert_eq!(target.view_name.as_deref(), Some("second"));
    assert_eq!(target.command.as_deref(), Some("sh"));
    assert!(target.cwd.as_deref().is_some_and(|cwd| !cwd.is_empty()));
    assert_ne!(
        server.display("rimz-jump", "#{window_id}"),
        window,
        "the second window must start out not current",
    );
    server
        .backend
        .focus_pane(&target.pane_id, None)
        .expect("focus_pane");
    assert_eq!(
        server.display("rimz-jump", "#{window_id}"),
        window,
        "a cross-window jump must switch the session's current window",
    );
    assert_eq!(
        server.display("rimz-jump", "#{pane_id}"),
        target.pane_id.raw(),
        "and land on the target pane",
    );
}

#[test]
fn client_view_tracks_attached_client() {
    require_tmux!();
    let server = TmuxServer::new();
    server.ensure_with_shell("focus");
    let pane_id = server
        .backend
        .list_panes(PaneListOptions {
            session_name: Some("focus".to_owned()),
            ..Default::default()
        })
        .expect("list_panes")
        .panes[0]
        .pane_id
        .clone();
    // No client attached: list-clients is empty, so the focus set is too.
    let detached = server
        .backend
        .client_view(ClientFocusOptions {
            session_name: Some("focus".to_owned()),
            ..Default::default()
        })
        .map(|view| view.viewed_panes)
        .expect("client_view detached");
    assert!(
        detached.is_empty(),
        "a detached session focuses no client panes: {detached:?}",
    );
    // Attach a client; its focused pane is the session's lone pane.
    let _client = AttachedTmuxControlClient::attach(&server.socket, "focus");
    let deadline = Instant::now() + Duration::from_secs(10);
    let focused = loop {
        let panes = server
            .backend
            .client_view(ClientFocusOptions {
                session_name: Some("focus".to_owned()),
                ..Default::default()
            })
            .map(|view| view.viewed_panes)
            .expect("client_view attached");
        if !panes.is_empty() || Instant::now() >= deadline {
            break panes;
        }
        thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(
        focused,
        vec![pane_id],
        "an attached client focuses the session's lone pane: {focused:?}",
    );
}

#[test]
fn doctor_reads_managed_tmux_server_log_and_ignores_other_servers() {
    require_tmux!();
    let env = Env::new();
    let other_dir = TempDir::new().expect("other log dir");
    let other_server = TmuxServer::new();
    let other_start = Command::new("tmux")
        .scrub_session_env()
        .current_dir(other_dir.path())
        .args([
            "-v",
            "-S",
            other_server.socket.to_str().expect("other socket"),
            "new-session",
            "-d",
            "-s",
            "other-log",
            "sleep",
            "60",
        ])
        .output()
        .expect("start unrelated logged tmux server");
    assert!(
        other_start.status.success(),
        "unrelated logged tmux server failed: {}",
        String::from_utf8_lossy(&other_start.stderr),
    );
    let other_pid = other_server.display("other-log", "#{pid}");
    let other_log = other_dir
        .path()
        .join(format!("tmux-server-{other_pid}.log"));
    assert!(other_log.is_file(), "unrelated server wrote {other_log:?}");

    let managed_server = TmuxServer::in_runtime_root(&env.runtime_root);
    managed_server.ensure_with_shell("managed-unlogged");
    let unlogged = env
        .rimz()
        .args(["--mux", "tmux", "doctor", "--json"])
        .output()
        .expect("run doctor without managed log");
    assert!(
        unlogged.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&unlogged.stderr),
    );
    let unlogged_json: serde_json::Value =
        serde_json::from_slice(&unlogged.stdout).expect("doctor json");
    assert_eq!(
        unlogged_json["mux"]["ready"]["log"]["state"],
        serde_json::json!("disabled"),
        "doctor must not read an unrelated tmux server log: {unlogged_json}",
    );
    let _ = managed_server.output(&["kill-server"]);

    let managed_dir = TempDir::new().expect("managed log dir");
    let canonical_managed_dir =
        std::fs::canonicalize(managed_dir.path()).expect("canonical managed dir");
    let managed_start = Command::new("tmux")
        .scrub_session_env()
        .current_dir(&canonical_managed_dir)
        .args([
            "-v",
            "-S",
            managed_server.socket.to_str().expect("managed socket"),
            "new-session",
            "-d",
            "-s",
            "managed-logged",
            "sleep",
            "60",
        ])
        .output()
        .expect("start managed logged tmux server");
    assert!(
        managed_start.status.success(),
        "managed logged tmux server failed: {}",
        String::from_utf8_lossy(&managed_start.stderr),
    );
    let managed_pid = managed_server.display("managed-logged", "#{pid}");
    let expected_log = canonical_managed_dir.join(format!("tmux-server-{managed_pid}.log"));
    assert!(
        expected_log.is_file(),
        "managed server wrote {expected_log:?}",
    );

    let logged = env
        .rimz()
        .args(["--mux", "tmux", "doctor", "--json"])
        .output()
        .expect("run doctor with managed log");
    assert!(
        logged.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&logged.stderr),
    );
    let logged_json: serde_json::Value =
        serde_json::from_slice(&logged.stdout).expect("doctor json");
    assert_eq!(
        logged_json["mux"]["ready"]["log"]["state"],
        serde_json::json!("ready"),
        "doctor must find the managed tmux server log: {}",
        logged_json["mux"]["ready"]["log"],
    );
    assert_eq!(
        logged_json["mux"]["ready"]["log"]["path"],
        serde_json::json!(expected_log.display().to_string()),
    );
}

#[test]
fn extended_enter_bindings_skip_copy_mode_and_deliver_in_normal_mode() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-ext-enter";
    let dir = TempDir::new().expect("tempdir");
    let ready = dir.path().join("ready");
    let out = dir.path().join("out");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let opts = session_opts(session, workspace_id, dir.path(), dir.path(), None);
    server.backend.ensure_session(&opts).expect("ensure");
    server.tmux(&[
        "respawn-pane",
        "-k",
        "-t",
        session,
        "sh",
        "-c",
        r#"exec > "$2"; stty raw -echo; printf ready > "$1"; exec cat"#,
        "_",
        ready.to_str().expect("ready utf8"),
        out.to_str().expect("out utf8"),
    ]);

    let mut client = AttachedTmuxClient::attach(&server.socket, session, 80, 24);
    let deadline = Instant::now() + Duration::from_secs(10);
    while server.client_widths(session).is_empty()
        || std::fs::read(&ready).ok().as_deref() != Some(b"ready".as_slice())
    {
        assert!(
            Instant::now() < deadline,
            "client or sink never became ready"
        );
        thread::sleep(Duration::from_millis(25));
    }

    let send_after_paste_window = |client: &mut AttachedTmuxClient, bytes: &[u8]| {
        thread::sleep(Duration::from_millis(20));
        client.send(bytes);
    };

    server.tmux(&["set-option", "-gw", "mode-keys", "emacs"]);
    server.tmux(&["copy-mode", "-t", session]);
    assert_eq!(server.display(session, "#{pane_in_mode}"), "1");
    for (sequence, expected_rect, label) in [
        (b"\x1b[13;2uR".as_slice(), "1", "S-Enter"),
        (b"\x1b[13;3uR".as_slice(), "0", "M-Enter"),
    ] {
        send_after_paste_window(&mut client, sequence);
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.display(session, "#{pane_in_mode}") == "1"
            && server.display(session, "#{rectangle_toggle}") != expected_rect
        {
            assert!(
                Instant::now() < deadline,
                "emacs copy-mode never processed barrier key after {label}",
            );
            thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(
            server.display(session, "#{pane_in_mode}"),
            "1",
            "{label} must not exit emacs copy-mode",
        );
        assert_eq!(
            server.display(session, "#{rectangle_toggle}"),
            expected_rect,
            "emacs copy-mode barrier key after {label} must take effect",
        );
        assert!(
            std::fs::read(&out).expect("read out").is_empty(),
            "copy-mode {label} must not leak to pane",
        );
    }
    send_after_paste_window(&mut client, b"\x1b[27u");
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.display(session, "#{pane_in_mode}") != "0" {
        assert!(
            Instant::now() < deadline,
            "ESC[27u must exit emacs copy-mode"
        );
        thread::sleep(Duration::from_millis(25));
    }

    server.tmux(&["set-option", "-gw", "mode-keys", "vi"]);
    server.tmux(&["copy-mode", "-t", session]);
    assert_eq!(server.display(session, "#{pane_in_mode}"), "1");
    send_after_paste_window(&mut client, b" ");
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.display(session, "#{selection_active}") != "1" {
        assert!(
            Instant::now() < deadline,
            "vi copy-mode selection never started",
        );
        thread::sleep(Duration::from_millis(25));
    }
    for (sequence, expected_rect, label) in [
        (b"\x1b[13;2u\x16".as_slice(), "1", "S-Enter"),
        (b"\x1b[13;3u\x16".as_slice(), "0", "M-Enter"),
    ] {
        send_after_paste_window(&mut client, sequence);
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.display(session, "#{pane_in_mode}") == "1"
            && server.display(session, "#{rectangle_toggle}") != expected_rect
        {
            assert!(
                Instant::now() < deadline,
                "vi copy-mode never processed rectangle-toggle barrier after {label}",
            );
            thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(
            server.display(session, "#{pane_in_mode}"),
            "1",
            "{label} must not exit vi copy-mode",
        );
        assert_eq!(
            server.display(session, "#{selection_active}"),
            "1",
            "{label} must not clear vi copy-mode selection",
        );
        assert!(
            std::fs::read(&out).expect("read out").is_empty(),
            "vi copy-mode {label} must not leak to pane",
        );
    }
    send_after_paste_window(&mut client, b"q");
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.display(session, "#{pane_in_mode}") != "0" {
        assert!(Instant::now() < deadline, "q must exit vi copy-mode");
        thread::sleep(Duration::from_millis(25));
    }

    for (sequence, expected, label) in [
        (
            b"\x1b[13;2u".as_slice(),
            b"\x1b[13;2u".as_slice(),
            "S-Enter",
        ),
        (
            b"\x1b[13;3u".as_slice(),
            b"\x1b[13;2u\x1b[13;3u".as_slice(),
            "M-Enter",
        ),
    ] {
        send_after_paste_window(&mut client, sequence);
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::fs::read(&out).expect("read out").as_slice() != expected {
            if Instant::now() >= deadline {
                panic!(
                    "normal-mode {label} did not deliver CSI-u bytes: {:?}",
                    std::fs::read(&out).expect("read out"),
                );
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}
