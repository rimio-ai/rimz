use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rimz::ids::{MuxName, PaneId, WorkspaceId};
use rimz::mux::{MuxBackend, SessionHealth, SidebarPaneOptions, ZellijBackend};
use tempfile::TempDir;

use super::support::*;
use crate::common::CommandTimeoutExt;

fn session_socket_dir(namespace_root: &Path) -> PathBuf {
    let base = if cfg!(target_os = "linux") {
        namespace_root.join("zellij")
    } else {
        namespace_root.join(format!("zellij-{}", nix::unistd::Uid::current().as_raw()))
    };
    base.join("contract_version_1")
}

/// Every non-internal Unix socket in this private namespace's `contract_version_1`
/// directory. Zellij 0.46+ names sockets by a random 12-hex session ID and keeps
/// `.<id>.lock` files beside them; checking the private directory directly works
/// across 0.44..=0.46+ without reading Zellij's index.
fn session_sockets_in(namespace_root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(session_socket_dir(namespace_root)) else {
        return Vec::new();
    };
    let mut sockets: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            if name.starts_with('.') || name == "web_server_bus" {
                return None;
            }
            let path = entry.path();
            path.symlink_metadata()
                .ok()
                .is_some_and(|meta| meta.file_type().is_socket())
                .then_some(path)
        })
        .collect();
    sockets.sort();
    sockets
}

#[test]
fn managed_attach_to_a_missing_session_exits_without_creating_a_server() {
    require_zellij!();

    let room = LiveZellijSession::new("missing-attach");
    let mut client = AttachedClient::attach_with_lineage(&room, "0123456789abcdef", 120, 40);
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = client.exit_status() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        status.is_some_and(|status| !status.success()),
        "managed attach to a missing session must exit nonzero; output: {}",
        String::from_utf8_lossy(&client.output_bytes()),
    );
    let sockets = session_sockets_in(room.path());
    assert!(
        sockets.is_empty(),
        "managed attach must not create a session socket; found {sockets:?}",
    );
    assert_eq!(
        room.backend()
            .session_liveness(room.name())
            .expect("missing session liveness"),
        rimz::mux::SessionLiveness::Absent,
        "managed attach must not start a server",
    );
}

#[cfg(target_os = "linux")]
#[test]
fn session_liveness_distinguishes_a_live_server_from_its_leftover_socket() {
    use nix::sys::signal::{Signal, kill};
    use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
    use nix::unistd::Pid;
    use rimz::mux::SessionLiveness;
    use std::os::unix::net::UnixStream;

    require_zellij!();

    let room = LiveZellijSession::new("liveness");
    let config = room.path().join(".config/zellij/config.kdl");
    let mut contents = std::fs::read_to_string(&config).expect("read Zellij config");
    contents.push_str("session_serialization false\n");
    std::fs::write(config, contents).expect("disable session serialization");
    room.create_plain_background(room.path(), "600");
    let sockets = session_sockets_in(room.path());
    assert_eq!(
        sockets.len(),
        1,
        "expected one live Zellij session socket in {}; found {sockets:?}",
        session_socket_dir(room.path()).display(),
    );
    let socket = &sockets[0];
    let connection = UnixStream::connect(socket).expect("connect to live Zellij socket");
    let server = getsockopt(&connection, PeerCredentials).expect("Zellij server credentials");
    drop(connection);
    assert_eq!(
        room.backend()
            .session_liveness(room.name())
            .expect("live server"),
        SessionLiveness::Live,
    );

    kill(Pid::from_raw(server.pid()), Signal::SIGKILL).expect("kill Zellij server");
    poll_until(
        Duration::from_secs(10),
        || Ok(UnixStream::connect(socket).err().map(|error| error.kind())),
        |error| *error == Some(std::io::ErrorKind::ConnectionRefused),
        "killed Zellij server stops accepting connections",
    );
    assert!(
        socket
            .symlink_metadata()
            .expect("leftover socket")
            .file_type()
            .is_socket(),
        "SIGKILL must leave the socket file behind",
    );
    assert_eq!(
        room.backend()
            .session_liveness(room.name())
            .expect("dead server"),
        SessionLiveness::Absent,
    );
}

/// Mouse mode is client-local: an explicit true cannot override config.kdl's
/// false. Use the namespace's mouse-silent config as the positive baseline.
#[test]
fn attach_command_keeps_terminal_mouse_reporting_enabled() {
    require_zellij!();

    for enabled in [true, false] {
        let room = LiveZellijSession::new("mouse");
        room.create_plain_background(room.path(), "600");
        let mut config = rimz::config::MultiplexerConfig::default();
        config.zellij.mouse_mode = Some(enabled);
        let spec = room.backend().attach_command(room.name(), &config);
        // Below 0.46, a recently removed CLI client's reused ID can drop the
        // attach liveness probe; mirror production's `run_attach_attempts`.
        let max_attempts = if room.backend().attach_may_drop_early() {
            3
        } else {
            1
        };
        let mut output = Vec::new();
        for attempt in 0..max_attempts {
            output = capture_pty_output_until(&spec, Duration::from_secs(5), |_| false);
            let dropped_early = output
                .windows(b"No session with the name".len())
                .any(|bytes| bytes == b"No session with the name");
            if !dropped_early || attempt + 1 == max_attempts {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            output
                .windows(b"\x1b[?1049h".len())
                .any(|bytes| bytes == b"\x1b[?1049h"),
            "client never entered its terminal UI: {output:?}",
        );
        for sequence in [
            b"\x1b[?1000h",
            b"\x1b[?1002h",
            b"\x1b[?1003h",
            b"\x1b[?1006h",
        ] {
            assert_eq!(
                output
                    .windows(sequence.len())
                    .any(|bytes| bytes == sequence),
                enabled,
                "mouse_mode={enabled}, sequence={sequence:?}, output={output:?}",
            );
        }
        eprintln!("live Zellij attach mouse_mode={enabled} verified");
    }
}

/// `open_sidebar` births the full Zellij room shape once: left sidebar, focused
/// right terminal, bottom bar, running command panes, and a default tab template
/// that gives future tabs the same sidebar + terminal pair.
#[test]
fn open_sidebar_births_native_layout_and_template() {
    require_zellij!();

    let room = LiveZellijSession::new("sidebar");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");

    let (_stub_dir, stub) = sidebar_stub_alive_for(600);
    let backend = ZellijBackend::with_runtime_dir(xdg);
    let mut opts = sidebar_opts(&name, cwd.path(), stub, 120);
    let runtime = rimz::RuntimePaths::under(opts.workspace_id.clone(), xdg).expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let shim_dir = TempDir::new().expect("shim tempdir");
    let marker = cwd.path().join("copilot-env.txt");
    let copilot = shim_dir.path().join("copilot");
    std::fs::write(
        &copilot,
        format!(
            "#!/bin/sh\nprintf '%s\\n%s\\n%s\\n%s\\nDONE\\n' \"$COPILOT_OTEL_FILE_EXPORTER_PATH\" \"$OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT\" \"$SHELL\" \"$1\" > '{}'\n",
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
    opts.extra_env = std::collections::BTreeMap::from([
        (
            "COPILOT_OTEL_FILE_EXPORTER_PATH".to_owned(),
            runtime.copilot_otel_path().to_string_lossy().into_owned(),
        ),
        (
            "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT".to_owned(),
            "false".to_owned(),
        ),
    ]);
    publish_room_bin(xdg, &opts);
    backend.open_sidebar(&opts, &[]).expect("open_sidebar");

    let panes = wait_for_pane_count(xdg, &name, 2);
    assert!(
        panes.len() >= 2,
        "layout should create a sidebar + terminal pane in {name}: {panes:?}",
    );
    assert_sidebar_is_left_thirty_percent(xdg, &name);
    assert_session_has_bottom_bar(xdg, &name);
    assert_sidebars_not_held(xdg, &name, "initial tab");

    let work_pane = panes
        .iter()
        .find(|pane| pane.spawn_command.is_none())
        .expect("ordinary work shell")
        .pane_id
        .clone();
    let initial_tab_id = expect_list_panes(xdg, &name)
        .panes
        .iter()
        .find(|pane| pane.pane_ref(&name).pane_id == work_pane)
        .map(|pane| pane.tab_id)
        .expect("initial work tab");
    let mut client = AttachedClient::attach(&room, 120, 40);
    client.wait_until_focused(&work_pane, "birth work pane");
    client.assert_input_reaches(&work_pane, "birth work pane");
    backend
        .send_keys(&work_pane, &name, &format!("{} \"$0\"", copilot.display()))
        .expect("type direct copilot shim");
    backend
        .send_key(&work_pane, &name, rimz::pane::keys::NamedKey::Enter)
        .expect("run direct copilot shim");
    let marker_text = poll_until(
        Duration::from_secs(15),
        || std::fs::read_to_string(&marker).map_err(|err| err.to_string()),
        |text| text.ends_with("DONE\n"),
        "direct copilot shim marker",
    );
    let capture = backend
        .capture_pane(&work_pane, &name, Some(20), false)
        .expect("capture direct copilot pane");
    assert!(
        marker.exists(),
        "direct copilot shim did not run; panes={panes:#?}; capture={capture:#?}",
    );
    let lines: Vec<&str> = marker_text.lines().collect();
    let expected_otel = runtime.copilot_otel_path().to_string_lossy().into_owned();
    assert_eq!(
        lines.get(..2),
        Some(&[expected_otel.as_str(), "false"][..]),
        "direct copilot shim output: {marker_text:?}",
    );
    assert_eq!(
        lines.get(2).copied(),
        Some("/bin/sh"),
        "open_sidebar-born Zellij pane must have SHELL=/bin/sh: {marker_text:?}",
    );
    assert!(
        matches!(lines.get(3).copied(), Some("/bin/sh" | "sh" | "-sh")),
        "open_sidebar-born Zellij pane must run /bin/sh: {marker_text:?}",
    );

    let template = new_tab_template_dump(xdg, &name);
    assert!(
        template.contains("rimz-sidebar"),
        "new tab template should carry the sidebar pane:\n{template}",
    );
    let shell = rimz::proc::shell_pane_name();
    assert!(
        template.contains(&format!(r#"pane name="{shell}" focus=true"#)),
        "new tab template should carry a named, focused right terminal:\n{template}",
    );

    open_new_tab(xdg, &name);
    wait_for_tab_count(xdg, &name, 2);
    assert_sidebars_not_held(xdg, &name, "new tab");

    let tabs = tab_ids(xdg, &name);
    for tab in &tabs {
        let terminals = nonplugin_titles_in_tab(xdg, &name, *tab);
        let has_sidebar = terminals.iter().any(|t| t == "rimz-sidebar");
        let has_terminal = terminals.iter().any(|t| t != "rimz-sidebar");
        assert!(
            has_sidebar && has_terminal,
            "tab {tab} should carry the sidebar and a right terminal, got {terminals:?}",
        );
    }
    let new_tab_id = tabs
        .into_iter()
        .find(|tab| *tab != initial_tab_id)
        .expect("new tab id");
    let new_work = expect_list_panes(xdg, &name)
        .panes
        .iter()
        .find(|pane| pane.tab_id == new_tab_id && pane.is_live_terminal() && !pane.is_sidebar())
        .map(|pane| pane.id)
        .expect("new tab work pane");
    let new_work = PaneId::from_parts(MuxName::Zellij, format!("terminal_{new_work}"));
    client.go_to_tab_until(2, &new_work, "new-tab template work pane");
    client.assert_input_reaches(&new_work, "new-tab template work pane");

    wait_for_pane_count(xdg, &name, 4);
}

#[test]
fn status_bar_off_births_barless_template_and_rimz_tabs() {
    require_zellij!();

    let room = LiveZellijSession::new("barless");
    let xdg = room.path();
    let name = room.name();
    let cwd = TempDir::new().expect("cwd tempdir");
    let (_stub_dir, stub) = sidebar_stub_alive_for(600);
    let mut opts = sidebar_opts(name, cwd.path(), stub, 120);
    opts.config.status_bar = rimz::config::MuxStatusBar::Off;
    publish_room_bin(xdg, &opts);
    room.backend()
        .open_sidebar(&opts, &[])
        .expect("barless birth");
    wait_for_pane_count(xdg, name, 2);
    assert_session_has_no_bottom_bar(xdg, name);

    let mut client = AttachedClient::attach(&room, 120, 40);
    let before = poll_until(
        Duration::from_secs(10),
        || list_panes(xdg, name),
        |snapshot| {
            snapshot
                .sidebar()
                .is_some_and(|pane| pane.pane_columns == 30 && pane.pane_rows == 40)
        },
        "barless birth sidebar at client size",
    );
    assert_sidebar_is_left_thirty_percent(xdg, name);
    let sidebar = before.sidebar().expect("birth sidebar");
    assert_eq!(sidebar.pane_columns, 30, "{before:#?}");
    let initial_tab = sidebar.tab_id;
    let template = new_tab_template_dump(xdg, name);
    assert!(!template.contains("compact-bar"), "{template}");
    assert!(template.contains("rimz-sidebar"), "{template}");

    open_new_tab(xdg, name);
    wait_for_pane_count(xdg, name, 4);
    let template_tab = expect_list_panes(xdg, name);
    let work = template_tab
        .panes
        .iter()
        .find(|pane| pane.tab_id != initial_tab && pane.is_live_terminal() && !pane.is_sidebar())
        .expect("template work pane");
    let work = work.pane_ref(name).pane_id;
    client.go_to_tab_until(2, &work, "barless template work pane");
    client.assert_input_reaches(&work, "barless template work pane");
    assert_session_has_no_bottom_bar(xdg, name);

    room.backend()
        .open_tab(&rimz::mux::TabOptions {
            env: Default::default(),
            title: "barless-rimz".to_owned(),
            panes: rimz::mux::LayoutPanes {
                columns: vec![tiled_column(vec![rimz::mux::PaneCmd {
                    argv: vec!["sleep".to_owned(), "600".to_owned()],
                    name: None,
                }])],
                focused_pane: 0,
            },
            focus: true,
            after: None,
            sidebar: opts,
        })
        .expect("open barless RimZ tab");
    let after = expect_list_panes(xdg, name);
    let sidebar = after
        .panes
        .iter()
        .find(|pane| !template_tab.tab_ids().contains(&pane.tab_id) && pane.is_sidebar())
        .expect("RimZ tab sidebar");
    assert_eq!(sidebar.pane_x, 0, "{after:#?}");
    assert_eq!(sidebar.pane_rows, 40, "{after:#?}");
    assert_session_has_no_bottom_bar(xdg, name);
}

/// The pre-attach health gate: an absent room is born clean and RUNNING
/// (`Reborn`), a probe of the resulting live room reports `Healthy`, and a second
/// gate call leaves the working panes untouched (`Healthy`, no rebirth). This is
/// the un-bypassable check that replaces the old "attach and hope" path.
#[test]
fn ensure_clean_session_births_running_then_is_idempotent() {
    require_zellij!();

    let room = LiveZellijSession::new("cleanroom");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let (_stub_dir, stub) = sidebar_command_stub();
    let opts = SidebarPaneOptions {
        runtime: rimz::RuntimePaths::for_state_under(
            &rimz::StatePaths::under(
                WorkspaceId::from_project_root(Path::new("/tmp/rimz-cleanroom")),
                cwd.path(),
            )
            .expect("fixture state"),
            cwd.path(),
        ),
        session_name: name.clone(),
        workspace_id: WorkspaceId::from_project_root(Path::new("/tmp/rimz-cleanroom")),
        project_root: cwd.path().to_path_buf(),
        extra_env: Default::default(),
        cwd: cwd.path().to_path_buf(),
        target: rimz::mux::SidebarTarget {
            share: rimz::mux::WidthPermille::from_percent(25),
            max_cols: std::num::NonZeroU16::new(30).expect("nonzero test width"),
            pinned: false,
        },
        max_percent: 50,
        detected_view_size: None,
        rimz_bin: stub,
        pristine_birth: false,
        config: rimz::config::MultiplexerConfig::default(),
        resume_tabs: Vec::new(),
        refresh_ms: None,
    };
    let backend = ZellijBackend::with_runtime_dir(xdg);
    publish_room_bin(xdg, &opts);

    // Absent → born clean and running.
    assert_eq!(
        backend
            .ensure_clean_session(&opts, &[])
            .expect("ensure_clean_session births the absent room"),
        SessionHealth::Reborn,
    );
    let born = wait_for_pane_count(xdg, &name, 2);
    assert!(
        born.len() >= 2,
        "the gate should birth a sidebar + terminal pane: {born:?}",
    );
    // No pane is held at a "Waiting to run" prompt — the room came up running.
    assert_sidebars_not_held(xdg, &name, "reborn room");

    // A read-only probe of the now-live, clean room reports healthy.
    assert_eq!(
        backend
            .probe_session_health(&name)
            .expect("probe a live clean room"),
        SessionHealth::Healthy,
    );

    // A clean live room is left untouched — the gate never rebirths working panes.
    assert_eq!(
        backend
            .ensure_clean_session(&opts, &[])
            .expect("ensure_clean_session on a clean live room"),
        SessionHealth::Healthy,
    );
    let again = wait_for_pane_count(xdg, &name, 2);
    assert_eq!(
        again.len(),
        born.len(),
        "the gate must not add or drop panes on a clean room: {again:?}",
    );
}

/// A layout-born room seeds its resume tabs with the pane identity pin: every
/// reborn pane starts with the tab's worktree path and channel in its env.
#[test]
fn ensure_clean_session_births_resume_panes_under_the_pane_pin() {
    require_zellij!();

    let room = LiveZellijSession::new("resumepin");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let work = TempDir::new().expect("resume cwd");
    let (_stub_dir, stub) = sidebar_command_stub();
    let tab = super::super::identity_marker_tab(work.path(), "feature", &[2, 1]);
    let opts = SidebarPaneOptions {
        runtime: rimz::RuntimePaths::for_state_under(
            &rimz::StatePaths::under(
                WorkspaceId::from_project_root(Path::new("/tmp/rimz-resumepin")),
                cwd.path(),
            )
            .expect("fixture state"),
            cwd.path(),
        ),
        session_name: name.clone(),
        workspace_id: WorkspaceId::from_project_root(Path::new("/tmp/rimz-resumepin")),
        project_root: cwd.path().to_path_buf(),
        extra_env: Default::default(),
        cwd: cwd.path().to_path_buf(),
        target: rimz::mux::SidebarTarget {
            share: rimz::mux::WidthPermille::from_percent(25),
            max_cols: std::num::NonZeroU16::new(30).expect("nonzero test width"),
            pinned: false,
        },
        max_percent: 50,
        detected_view_size: None,
        rimz_bin: stub,
        pristine_birth: false,
        config: rimz::config::MultiplexerConfig::default(),
        resume_tabs: vec![tab.clone()],
        refresh_ms: None,
    };
    let backend = ZellijBackend::with_runtime_dir(xdg);
    publish_room_bin(xdg, &opts);

    assert_eq!(
        backend
            .ensure_clean_session(&opts, &[])
            .expect("ensure_clean_session births the room with its resume tab"),
        SessionHealth::Reborn,
    );
    super::super::assert_identity_markers(&tab, "feature");
}

/// Resume confirmation observes a session no client ever attached to: a
/// planned tab is open only when its own tab holds its panes beside the sidebar,
/// and same-named tabs confirm all-or-nothing per name group while recording
/// owners for every confirmed tab and focusing the first planned tab on attach.
#[test]
fn confirm_resume_tabs_reports_each_planned_tab_of_a_clientless_birth() {
    use rimz::mux::ResumeTabUnconfirmed;
    use std::collections::{BTreeMap, BTreeSet};

    require_zellij!();

    let room = LiveZellijSession::new("resumeconfirm");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let work = TempDir::new().expect("resume cwd");
    let (_stub_dir, stub) = sidebar_stub_alive_for(600);
    let coders: Vec<_> = (0..4)
        .map(|index| {
            super::super::one_pane_resume_tab(work.path(), "coder", &format!("coder-{index}"))
        })
        .collect();
    let seeded = super::super::identity_marker_tab(work.path(), "seeded", &[2]);
    let thin = super::super::identity_marker_tab(work.path(), "thin", &[1]);
    let mut planned = coders.clone();
    planned.push(seeded.clone());
    planned.push(thin.clone());
    let workspace_id = WorkspaceId::from_project_root(Path::new("/tmp/rimz-resumeconfirm"));
    let opts = SidebarPaneOptions {
        runtime: rimz::RuntimePaths::for_state_under(
            &rimz::StatePaths::under(workspace_id.clone(), cwd.path()).expect("fixture state"),
            cwd.path(),
        ),
        session_name: name.clone(),
        workspace_id,
        project_root: cwd.path().to_path_buf(),
        extra_env: Default::default(),
        cwd: cwd.path().to_path_buf(),
        target: rimz::mux::SidebarTarget {
            share: rimz::mux::WidthPermille::from_percent(25),
            max_cols: std::num::NonZeroU16::new(30).expect("nonzero test width"),
            pinned: false,
        },
        max_percent: 50,
        detected_view_size: None,
        rimz_bin: stub,
        pristine_birth: false,
        config: rimz::config::MultiplexerConfig::default(),
        resume_tabs: planned.clone(),
        refresh_ms: None,
    };
    let backend = ZellijBackend::with_runtime_dir(xdg);
    publish_room_bin(xdg, &opts);
    let runtime = rimz::RuntimePaths::under(opts.workspace_id.clone(), xdg).unwrap();
    runtime.ensure_dirs().unwrap();
    std::fs::write(
        runtime.lane_path("tab-owners.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "session_name": name, "tabs": {"999": {"base": "stale", "founders": []}},
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        backend
            .ensure_clean_session(&opts, &[])
            .expect("ensure_clean_session births the room with its resume tabs"),
        SessionHealth::Reborn,
    );

    let file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(runtime.lane_path("tab-owners.json")).unwrap())
            .unwrap();
    assert!(
        file["tabs"].get("999").is_none(),
        "session birth clears old ids"
    );
    let panes = expect_list_panes(xdg, &name);
    let mut coder_tabs: BTreeMap<u64, Vec<_>> = BTreeMap::new();
    for pane in panes
        .panes
        .iter()
        .filter(|pane| pane.is_live_terminal() && pane.tab_name.as_deref() == Some("coder"))
    {
        coder_tabs.entry(pane.tab_id).or_default().push(pane);
    }
    assert_eq!(
        coder_tabs.len(),
        4,
        "expected four distinct coder tabs, got {panes:#?}",
    );
    let mut observed_titles = BTreeSet::new();
    let mut first_coder_pane = None;
    for (tab_id, tab_panes) in &coder_tabs {
        assert_eq!(
            tab_panes.iter().filter(|pane| pane.is_sidebar()).count(),
            1,
            "coder tab {tab_id} should carry one sidebar: {tab_panes:#?}",
        );
        let work_panes: Vec<_> = tab_panes.iter().filter(|pane| !pane.is_sidebar()).collect();
        assert_eq!(
            work_panes.len(),
            1,
            "coder tab {tab_id} should carry one work pane: {tab_panes:#?}",
        );
        let work_pane = work_panes[0];
        let pane_id = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", work_pane.id));
        if work_pane.title.as_deref() == Some("coder-0") {
            first_coder_pane = Some(pane_id.clone());
        }
        if let Some(title) = work_pane.title.as_deref() {
            observed_titles.insert(title.to_owned());
        }
        assert_eq!(
            file["tabs"][tab_id.to_string()]["base"],
            "coder",
            "coder tab {tab_id} owner base in {file}",
        );
        assert_eq!(
            file["tabs"][tab_id.to_string()]["founders"],
            serde_json::json!([pane_id]),
            "coder tab {tab_id} owner founders in {file}",
        );
    }
    assert_eq!(
        observed_titles,
        ["coder-0", "coder-1", "coder-2", "coder-3"]
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>(),
        "every planned namesake opened its own distinct pane",
    );
    for (tab, count) in [(&seeded, 2), (&thin, 1)] {
        let label = tab.label.as_str();
        let tab = panes
            .panes
            .iter()
            .find(|pane| pane.tab_name.as_deref() == Some(label))
            .unwrap()
            .tab_id;
        assert_eq!(file["tabs"][tab.to_string()]["base"], label);
        assert_eq!(
            file["tabs"][tab.to_string()]["founders"]
                .as_array()
                .map(Vec::len),
            Some(count)
        );
    }

    assert_eq!(
        backend.confirm_resume_tabs(&name, &planned),
        vec![Ok(()); planned.len()],
        "every seeded namesake, seeded, and thin tab confirms",
    );
    let mut five_coders = coders;
    five_coders.push(super::super::one_pane_resume_tab(
        work.path(),
        "coder",
        "coder-4",
    ));
    assert_eq!(
        backend.confirm_resume_tabs(&name, &five_coders),
        vec![
            Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                opened: 4,
                planned: 5
            });
            5
        ],
        "a short namesake group leaves every plan of that name unconfirmed",
    );
    let absent = super::super::identity_marker_tab(work.path(), "absent", &[1]);
    let wider = super::super::identity_marker_tab(work.path(), "thin", &[2]);
    assert_eq!(
        backend.confirm_resume_tabs(&name, &[seeded.clone(), absent, seeded, wider]),
        [
            Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                opened: 1,
                planned: 2
            }),
            Err(ResumeTabUnconfirmed::Absent),
            // One live tab cannot confirm a two-plan name group.
            Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                opened: 1,
                planned: 2
            }),
            Err(ResumeTabUnconfirmed::ShortOfPanes {
                found: 1,
                planned: 2
            }),
        ]
    );

    let first_coder_pane = first_coder_pane.expect("first planned coder-0 work pane");
    let client = AttachedClient::attach(&room, 160, 40);
    client.wait_until_focused(&first_coder_pane, "first planned namesake resume tab");
}

#[test]
fn birth_records_tab_owners_for_surviving_namesakes_in_a_short_group() {
    use rimz::mux::{LayoutColumn, LayoutPanes, PaneCmd, ResumeTab, ResumeTabUnconfirmed};
    use std::collections::{BTreeMap, BTreeSet};

    require_zellij!();

    let room = LiveZellijSession::new("shortowner");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let work = TempDir::new().expect("resume cwd");

    let (_stub_dir, stub) = sidebar_stub_alive_for(600);
    let mut planned: Vec<_> = (0..2)
        .map(|index| {
            super::super::one_pane_resume_tab(work.path(), "coder", &format!("coder-{index}"))
        })
        .collect();
    // Third namesake writes a byte and exits nonzero so `close_on_exit true`
    // wakes Zellij's PTY reader and removes the pane before confirmation runs,
    // leaving the `"coder"` group short while the other two tabs open whole.
    planned.push(ResumeTab {
        label: "coder".to_owned(),
        cwd: work.path().to_path_buf(),
        env: BTreeMap::new(),
        layout: LayoutPanes {
            columns: vec![LayoutColumn {
                panes: vec![PaneCmd {
                    argv: vec![
                        "sh".to_owned(),
                        "-c".to_owned(),
                        "echo bye; exit 7".to_owned(),
                    ],
                    name: Some("coder-exited".to_owned().into()),
                }],
                stacked: false,
            }],
            focused_pane: 0,
        },
    });
    let workspace_id = WorkspaceId::from_project_root(Path::new("/tmp/rimz-shortowner"));
    let opts = SidebarPaneOptions {
        runtime: rimz::RuntimePaths::for_state_under(
            &rimz::StatePaths::under(workspace_id.clone(), cwd.path()).expect("fixture state"),
            cwd.path(),
        ),
        session_name: name.clone(),
        workspace_id,
        project_root: cwd.path().to_path_buf(),
        extra_env: Default::default(),
        cwd: cwd.path().to_path_buf(),
        target: rimz::mux::SidebarTarget {
            share: rimz::mux::WidthPermille::from_percent(25),
            max_cols: std::num::NonZeroU16::new(30).expect("nonzero test width"),
            pinned: false,
        },
        max_percent: 50,
        detected_view_size: None,
        rimz_bin: stub,
        pristine_birth: false,
        config: rimz::config::MultiplexerConfig::default(),
        resume_tabs: planned.clone(),
        refresh_ms: None,
    };
    let backend = ZellijBackend::with_runtime_dir(xdg);
    publish_room_bin(xdg, &opts);
    let runtime = rimz::RuntimePaths::under(opts.workspace_id.clone(), xdg).unwrap();
    runtime.ensure_dirs().unwrap();
    assert_eq!(
        backend
            .ensure_clean_session(&opts, &[])
            .expect("ensure_clean_session births the room with a short namesake group"),
        SessionHealth::Reborn,
    );

    let panes = expect_list_panes(xdg, &name);
    assert_eq!(
        backend.confirm_resume_tabs(&name, &planned),
        vec![
            Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                opened: 2,
                planned: 3
            });
            3
        ],
        "short namesake group must remain unconfirmed for pending recovery; panes: {panes:#?}",
    );
    let mut surviving: BTreeMap<u64, Vec<_>> = BTreeMap::new();
    for pane in panes.panes.iter().filter(|pane| {
        pane.is_live_terminal() && !pane.is_sidebar() && pane.tab_name.as_deref() == Some("coder")
    }) {
        surviving.entry(pane.tab_id).or_default().push(pane);
    }
    assert_eq!(
        surviving.len(),
        2,
        "expected two surviving coder tabs with live work panes, got {panes:#?}",
    );

    let owner_path = runtime.lane_path("tab-owners.json");
    let file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&owner_path).unwrap_or_else(|err| {
            panic!(
                "expected tab-owners.json at {}: {err}",
                owner_path.display()
            )
        }))
        .expect("tab-owners JSON");
    let mut observed_titles = BTreeSet::new();
    for (tab_id, tab_panes) in &surviving {
        assert_eq!(tab_panes.len(), 1, "tab {tab_id}: {tab_panes:#?}");
        let work_pane = tab_panes[0];
        let pane_id = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", work_pane.id));
        if let Some(title) = work_pane.title.as_deref() {
            observed_titles.insert(title.to_owned());
        }
        assert_eq!(
            file["tabs"][tab_id.to_string()]["base"],
            "coder",
            "surviving coder tab {tab_id} must carry an owner record in {file}",
        );
        assert_eq!(
            file["tabs"][tab_id.to_string()]["founders"],
            serde_json::json!([pane_id]),
            "surviving coder tab {tab_id} must record its work pane as founder in {file}",
        );
    }
    assert_eq!(
        observed_titles,
        ["coder-0", "coder-1"]
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>(),
    );
}

/// `open_sidebar` and detached `launch_sidebar_if_needed` never delete or
/// rebirth a live Zellij session to add a missing sidebar; the same session
/// socket, work pane, and running work process survive untouched.
#[test]
fn open_sidebar_refuses_live_session_missing_sidebar_and_keeps_work_process() {
    require_zellij!();

    let room = LiveZellijSession::new("nosb");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let pid_file = cwd.path().join("work-pane.pid");
    let layout = cwd.path().join(format!("{name}.kdl"));
    std::fs::write(
        &layout,
        format!(
            "layout {{\n    pane command=\"sh\" {{\n        args \"-c\" \"printf '%s\\n' \\\"$$\\\" > '{pid}'; exec sleep 60\"\n    }}\n}}\n",
            pid = pid_file.display(),
        ),
    )
    .expect("write plain layout");
    let created = room
        .command()
        .args(["attach", "--create-background", room.name(), "options"])
        .arg("--default-cwd")
        .arg(cwd.path())
        .arg("--default-layout")
        .arg(&layout)
        .bounded_status()
        .expect("create plain session");
    assert!(created.success(), "create-background failed for {name}");
    room.wait_until_ready();
    wait_for_human_client_count(room.backend(), room.name(), 0);

    let plain = wait_for_pane_count(xdg, &name, 1);
    let work_pane = plain
        .iter()
        .find(|pane| !pane.is_rimz_sidebar())
        .expect("plain work pane")
        .pane_id
        .clone();
    let deadline = Instant::now() + Duration::from_secs(10);
    let work_pid: i32 = loop {
        if let Ok(raw) = std::fs::read_to_string(&pid_file)
            && let Ok(pid) = raw.trim().parse::<i32>()
        {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "work pane never wrote its pid file at {}",
            pid_file.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(work_pid), None).is_ok(),
        "work process {work_pid} must be alive before open_sidebar"
    );
    let sockets_before = session_sockets_in(xdg);
    assert!(
        !sockets_before.is_empty(),
        "live session must have a socket before open_sidebar"
    );

    let (_stub_dir, stub) = sidebar_command_stub();
    let opts = sidebar_opts(&name, cwd.path(), stub, 120);
    publish_room_bin(xdg, &opts);
    write_topology_cache_from_list_panes(xdg, &opts.workspace_id, &name);

    let backend = ZellijBackend::with_runtime_dir(xdg);
    let err = backend
        .open_sidebar(&opts, &[])
        .expect_err("open_sidebar must refuse a live session rather than replacing it");
    assert!(
        err.to_string().contains("already live"),
        "unexpected open_sidebar error: {err}"
    );

    let outcome = rimz::sidebar::launch_sidebar_if_needed(&backend, &opts.runtime, &opts, &[]);
    assert_eq!(
        outcome,
        rimz::sidebar::SidebarLaunchOutcome::Deferred(1),
        "detached existing room launch must keep missing sidebar deferred"
    );

    assert_eq!(
        session_sockets_in(xdg),
        sockets_before,
        "live session socket must stay the same"
    );
    let after = expect_list_panes(xdg, &name);
    assert!(
        after
            .panes
            .iter()
            .any(|pane| pane.pane_ref(&name).pane_id == work_pane),
        "original work pane {work_pane} must survive: {after:?}"
    );
    assert_eq!(
        after.panes.iter().filter(|pane| pane.is_sidebar()).count(),
        0,
        "detached launch must not replace the room or mount a sidebar: {after:?}"
    );
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(work_pid), None).is_ok(),
        "work process {work_pid} must survive open_sidebar and detached launch_sidebar_if_needed"
    );
}
