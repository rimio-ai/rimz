#![allow(clippy::print_stdout)]

use super::support::*;

#[test]
fn close_pane_on_exit_overrides_only_the_target_pane() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-pane-retention";
    ensure_rimz_session(&server, session, Some((120, 40)));
    server.tmux(&["set-option", "-g", "remain-on-exit", "on"]);
    server.tmux(&["set-option", "-w", "-t", session, "remain-on-exit", "on"]);
    let mut panes = Vec::new();
    for cue in ["pinned-exit", "retained-exit"] {
        let command = shlex::try_join([
            "tmux",
            "-S",
            server.socket.to_str().expect("socket path"),
            "wait-for",
            cue,
        ])
        .expect("quote exit cue");
        panes.push(server.stdout(&[
            "split-window",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            session,
            &command,
        ]));
    }
    let pinned = &panes[0];
    let retained = &panes[1];
    server.tmux(&["set-option", "-p", "-t", pinned, "remain-on-exit", "on"]);
    server
        .backend
        .close_pane_on_exit(&PaneId::from_parts(MuxName::Tmux, pinned))
        .unwrap();
    server.tmux(&["wait-for", "-S", "pinned-exit"]);
    server.tmux(&["wait-for", "-S", "retained-exit"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining =
            server.stdout(&["list-panes", "-t", session, "-F", "#{pane_id} #{pane_dead}"]);
        if !remaining
            .lines()
            .any(|line| line.starts_with(&format!("{pinned} ")))
            && remaining
                .lines()
                .any(|line| line == format!("{retained} 1"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pinned pane must close, sibling must stay dead: {remaining}"
        );
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        server.stdout(&["show-options", "-gv", "remain-on-exit"]),
        "on"
    );
    assert_eq!(
        server.stdout(&["show-options", "-wv", "-t", session, "remain-on-exit"]),
        "on"
    );
}

#[test]
fn tab_injects_env_into_every_column_and_row() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-tab-env";
    ensure_rimz_session(&server, session, Some((200, 60)));
    let cwd = TempDir::new().unwrap();
    let (_stub_dir, stub) = delayed_sidebar_title_command_stub();
    let mut sidebar = sidebar_opts(server._tempdir.path(), session, stub, Some(200));
    sidebar.cwd = cwd.path().to_owned();
    let columns = (0..2)
        .map(|column| {
            tiled_column(
                (0..2)
                    .map(|row| PaneCmd {
                        argv: vec![
                            "sh".into(),
                            "-c".into(),
                            "printf '%s' \"$RIMZ_TEST_VAR\" > \"$1\"; exec sleep 60".into(),
                            "marker".into(),
                            format!("marker-{column}-{row}"),
                        ],
                        name: None,
                    })
                    .collect(),
            )
        })
        .collect();
    server
        .backend
        .open_tab(&TabOptions {
            env: BTreeMap::from([("RIMZ_TEST_VAR".into(), "marker with spaces".into())]),
            title: "env".into(),
            panes: LayoutPanes {
                columns,
                focused_pane: 0,
            },
            focus: false,
            dock_sidebar: false,
            after: None,
            sidebar,
        })
        .unwrap();
    for column in 0..2 {
        for row in 0..2 {
            let marker = cwd.path().join(format!("marker-{column}-{row}"));
            let deadline = Instant::now() + Duration::from_secs(10);
            while !std::fs::read_to_string(&marker).is_ok_and(|text| !text.is_empty()) {
                assert!(Instant::now() < deadline, "missing {}", marker.display());
                thread::sleep(Duration::from_millis(50));
            }
            assert_eq!(
                std::fs::read_to_string(marker).unwrap(),
                "marker with spaces"
            );
        }
    }
}

#[test]
fn companion_stack_preserves_processes_sidebar_and_focus_until_full() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-companion-stack";
    ensure_rimz_session(&server, session, Some((200, 45)));
    // Recognize hook-born chrome before it publishes its sidebar title.
    let (_stub_dir, stub) = delayed_sidebar_title_command_stub();
    let sidebar = sidebar_opts(server._tempdir.path(), session, stub, Some(200));
    server.backend.open_sidebar(&sidebar, &[]).expect("sidebar");
    let original_focus = server.display(session, "#{window_id}:#{pane_id}");
    server
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "children".to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![PaneCmd {
                    argv: vec!["sleep".to_owned(), "600".to_owned()],
                    name: None,
                }])],
                focused_pane: 0,
            },
            focus: false,
            dock_sidebar: true,
            after: None,
            sidebar,
        })
        .expect("child tab");
    let tab = format!("{session}:children");
    let initial = server.wait_for_panes(&tab, 2);
    let sidebar = initial.iter().find(|pane| pane.left == 0).expect("sidebar");
    let anchor = initial
        .iter()
        .find(|pane| pane.left > 0)
        .expect("work pane");
    let mut pids = BTreeMap::new();
    for count in 1_usize..=64 {
        let panes = server.wait_for_panes(&tab, count + 1);
        assert_eq!(panes.len(), count + 1);
        let live_sidebar = panes
            .iter()
            .find(|pane| pane.id == sidebar.id)
            .expect("sidebar survives");
        assert_eq!(
            (live_sidebar.left, live_sidebar.width),
            (sidebar.left, sidebar.width),
        );
        assert_eq!(live_sidebar.top, sidebar.top);
        assert_eq!(live_sidebar.height, sidebar.height);
        let mut work = panes
            .iter()
            .filter(|pane| pane.id != sidebar.id)
            .collect::<Vec<_>>();
        work.sort_by_key(|pane| pane.top);
        assert!(
            work.iter()
                .all(|pane| (pane.left, pane.width) == (anchor.left, anchor.width)),
            "one stack column: {work:?}"
        );
        if count > 1 {
            assert_stack(
                &server,
                &work.iter().map(|pane| pane.id.clone()).collect::<Vec<_>>(),
                &anchor.id,
            );
        }
        for pane in &panes {
            let pid = server.display(&pane.id, "#{pane_pid}");
            if let Some(previous) = pids.insert(pane.id.clone(), pid.clone()) {
                assert_eq!(previous, pid, "process preserved in {}", pane.id);
            }
        }
        assert_eq!(pids.len(), panes.len(), "no pane was replaced");
        assert_eq!(
            server.display(session, "#{window_id}:#{pane_id}"),
            original_focus
        );
        assert_eq!(server.display(&tab, "#{pane_id}"), anchor.id);
        if count == 6 {
            let held = work
                .iter()
                .find(|pane| pane.id != anchor.id)
                .expect("held child");
            server.tmux(&["set-option", "-p", "-t", &held.id, "remain-on-exit", "on"]);
            server.tmux(&["respawn-pane", "-k", "-t", &held.id, "true"]);
            let deadline = Instant::now() + Duration::from_secs(3);
            while server.display(&held.id, "#{pane_dead}") != "1" {
                assert!(Instant::now() < deadline, "child must become held");
                thread::sleep(Duration::from_millis(10));
            }
            pids.insert(held.id.clone(), server.display(&held.id, "#{pane_pid}"));
        }
        let outcome = server
            .backend
            .append_companion_pane(SplitPaneOptions {
                target: SplitTarget::SessionPane {
                    session_name: session.to_owned(),
                    pane_id: PaneId::from_parts(MuxName::Tmux, &sidebar.id),
                },
                cwd: Some(std::env::temp_dir().display().to_string()),
                command: Some(vec!["sleep".to_owned(), "600".to_owned()]),
                title: Some(format!("child-{}", count + 1).into()),
                close_on_exit: true,
                env: Default::default(),
                placement: SplitPlacement::Directional(rimz::mux::SplitDirection::Right),
                focus: true,
            })
            .expect("append companion");
        if outcome == rimz::mux::CompanionPaneAppend::Full {
            assert!(count > 8, "no fixed eight-pane cap");
            assert_eq!(
                server.wait_for_panes(&tab, count + 1).len(),
                count + 1,
                "Full does not spawn"
            );
            let open_rows: u64 = server
                .display(&anchor.id, "#{pane_height}")
                .parse()
                .unwrap();
            assert!(open_rows >= 10);
            println!(
                "companion stack: {count} children before Full, {open_rows} open content rows"
            );
            return;
        }
        assert_eq!(outcome, rimz::mux::CompanionPaneAppend::Opened);
        let after = server.wait_for_panes(&tab, count + 2);
        let newest = after
            .iter()
            .filter(|pane| !pids.contains_key(&pane.id))
            .collect::<Vec<_>>();
        assert_eq!(newest.len(), 1);
        assert_eq!(
            after
                .iter()
                .filter(|pane| pane.id != sidebar.id)
                .max_by_key(|pane| pane.top)
                .unwrap()
                .id,
            newest[0].id,
            "new child is the last member"
        );
    }
    panic!("a short companion window must fill");
}

fn held_managed_pane(stub_dir: &Path, program: &str, args: &[&str]) -> rimz::mux::HostPane {
    use std::os::unix::fs::PermissionsExt;

    let path = stub_dir.join(program);
    if !path.exists() {
        std::fs::write(&path, "#!/bin/sh\nexec sleep 600\n").expect("write held pane stub");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod held pane stub");
    }
    let mut argv = vec![path.to_string_lossy().into_owned()];
    argv.extend(args.iter().map(|arg| (*arg).to_owned()));
    rimz::mux::HostPane {
        argv,
        cwd: std::env::temp_dir(),
    }
}

fn pane_has_marker(pane: &PaneRef, marker: &str) -> bool {
    [
        pane.spawn_command.as_deref(),
        pane.command.as_deref(),
        pane.title.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|command| command.contains(marker))
}

fn retention_view(sidebar: SidebarPaneOptions) -> rimz::mux::BackgroundViewOptions {
    let stub_dir = sidebar
        .rimz_bin
        .parent()
        .expect("sidebar stub directory")
        .to_path_buf();
    rimz::mux::BackgroundViewOptions {
        view: rimz::mux::DaemonView {
            name: rimz::pane::DAEMONS_VIEW_NAME.to_owned(),
            panes: vec![
                held_managed_pane(&stub_dir, "rimz", &["codex", "app-server", "serve"]),
                held_managed_pane(
                    &stub_dir,
                    "rimz",
                    &[
                        "daemon",
                        "host",
                        "--workspace-id",
                        sidebar.workspace_id.as_str(),
                        "--",
                        "claude",
                        "remote-control",
                        "--spawn",
                        "worktree",
                    ],
                ),
            ],
            lead: false,
        },
        sidebar,
    }
}

fn end_pane_command(server: &TmuxServer, pane: &str) {
    let pid = server.display(pane, "#{pane_pid}").parse().unwrap();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    )
    .expect("end pane command");
}

fn wait_for_pane_exit(server: &TmuxServer, window: &str, pane: &str, retained: bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let panes = server.stdout(&["list-panes", "-t", window, "-F", "#{pane_id} #{pane_dead}"]);
        let state = panes
            .lines()
            .filter_map(|line| line.split_once(' '))
            .find_map(|(id, dead)| (id == pane).then_some(dead));
        if state == retained.then_some("1") {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "exited pane {pane} must be retained={retained}: {panes}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn daemon_panes_close_under_retention_and_repair_restores_a_live_command() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-bg-retention";
    ensure_rimz_session(&server, session, Some((160, 50)));
    server.tmux(&["set-option", "-g", "remain-on-exit", "on"]);
    let ordinary = server.display(session, "#{window_id}");
    let ordinary_pane = server.display(session, "#{pane_id}");
    server.tmux(&["set-option", "-w", "-t", &ordinary, "remain-on-exit", "on"]);
    let (_stub_dir, stub) = sidebar_command_stub();
    let sidebar = sidebar_opts(server._tempdir.path(), session, stub, Some(160));
    server.backend.open_sidebar(&sidebar, &[]).unwrap();
    let opts = retention_view(sidebar);
    server.backend.open_background_view(&opts).unwrap();
    let panes = list_session_panes(&server, session);
    let broker = panes
        .iter()
        .find(|pane| pane_has_marker(pane, "app-server"))
        .unwrap();
    let claude = panes
        .iter()
        .find(|pane| pane_has_marker(pane, "remote-control"))
        .unwrap();
    let window = broker.view_id.as_deref().unwrap();

    end_pane_command(&server, broker.pane_id.raw());
    wait_for_pane_exit(&server, window, broker.pane_id.raw(), false);
    assert_eq!(
        rimz::daemon_view::repair_daemon_view(&server.backend, &opts.sidebar, &opts.view),
        rimz::daemon_view::RepairOutcome::Converged,
    );
    let repaired = list_session_panes(&server, session);
    let broker = repaired
        .iter()
        .find(|pane| pane_has_marker(pane, "app-server"))
        .unwrap();
    assert_eq!(server.display(broker.pane_id.raw(), "#{pane_dead}"), "0");
    end_pane_command(&server, broker.pane_id.raw());
    wait_for_pane_exit(&server, window, broker.pane_id.raw(), false);
    end_pane_command(&server, claude.pane_id.raw());
    wait_for_pane_exit(&server, window, claude.pane_id.raw(), false);

    end_pane_command(&server, &ordinary_pane);
    wait_for_pane_exit(&server, &ordinary, &ordinary_pane, true);
    assert_eq!(server.show_option(&["-g"], "remain-on-exit"), "on");
    assert_eq!(
        server.show_option(&["-w", "-t", &ordinary], "remain-on-exit"),
        "on"
    );
}

#[test]
fn existing_daemon_view_is_repinned_and_dead_panes_are_repaired() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-bg-old-retention";
    ensure_rimz_session(&server, session, Some((160, 50)));
    server.tmux(&["set-option", "-g", "remain-on-exit", "on"]);
    let (_stub_dir, stub) = sidebar_command_stub();
    let sidebar = sidebar_opts(server._tempdir.path(), session, stub, Some(160));
    server.backend.open_sidebar(&sidebar, &[]).unwrap();
    let opts = retention_view(sidebar);
    server.backend.open_background_view(&opts).unwrap();
    let panes = list_session_panes(&server, session);
    let broker = panes
        .iter()
        .find(|pane| pane_has_marker(pane, "app-server"))
        .unwrap();
    let window = broker.view_id.as_deref().unwrap();
    server.tmux(&["set-option", "-wu", "-t", window, "remain-on-exit"]);
    end_pane_command(&server, broker.pane_id.raw());
    wait_for_pane_exit(&server, window, broker.pane_id.raw(), true);

    assert_eq!(
        server.backend.open_background_view(&opts).unwrap(),
        rimz::mux::BackgroundViewLaunch::AlreadyRunning,
    );
    wait_for_pane_exit(&server, window, broker.pane_id.raw(), false);
    assert_eq!(
        server.show_option(&["-w", "-t", window], "remain-on-exit"),
        "off"
    );
    assert_eq!(
        rimz::daemon_view::repair_daemon_view(&server.backend, &opts.sidebar, &opts.view),
        rimz::daemon_view::RepairOutcome::Converged,
    );
    let repaired = list_session_panes(&server, session);
    let broker = repaired
        .iter()
        .find(|pane| pane_has_marker(pane, "app-server"))
        .unwrap();
    assert_eq!(server.display(broker.pane_id.raw(), "#{pane_dead}"), "0");
}

#[test]
fn all_dead_daemon_view_is_reborn_without_losing_the_only_window_session() {
    require_tmux!();
    for dock_sidebar in [false, true] {
        assert_dead_daemon_view_reborn(dock_sidebar);
    }
}

fn assert_dead_daemon_view_reborn(dock_sidebar: bool) {
    let server = TmuxServer::new();
    let session = "rimz-bg-all-dead";
    ensure_rimz_session(&server, session, Some((160, 50)));
    let ordinary = server.display(session, "#{window_id}");
    let session_id = server.display(session, "#{session_id}");
    server.tmux(&["set-option", "-g", "remain-on-exit", "on"]);
    let (_stub_dir, stub) = sidebar_command_stub();
    let sidebar = sidebar_opts(server._tempdir.path(), session, stub, Some(160));
    if dock_sidebar {
        server.backend.open_sidebar(&sidebar, &[]).unwrap();
    }
    let opts = retention_view(sidebar);
    server.backend.open_background_view(&opts).unwrap();
    let panes = list_session_panes(&server, session);
    let window = panes
        .iter()
        .find(|pane| pane_has_marker(pane, "app-server"))
        .unwrap()
        .view_id
        .as_deref()
        .unwrap();
    server.tmux(&["kill-window", "-t", &ordinary]);
    assert_eq!(
        server.stdout(&["list-windows", "-t", session, "-F", "#{window_id}"]),
        window
    );
    server.tmux(&["set-option", "-wu", "-t", window, "remain-on-exit"]);
    let pane_count = 2 + usize::from(dock_sidebar);
    let panes = server.wait_for_panes(window, pane_count);
    assert_eq!(panes.len(), pane_count);
    let sidebars = sidebar_pane_ids(&server, session, Some(window));
    assert_eq!(sidebars.len(), usize::from(dock_sidebar));
    for pane in &panes {
        if sidebars
            .iter()
            .any(|sidebar| sidebar.raw() == pane.id.as_str())
        {
            continue;
        }
        end_pane_command(&server, &pane.id);
        wait_for_pane_exit(&server, window, &pane.id, true);
    }
    for sidebar in &sidebars {
        assert_eq!(server.display(sidebar.raw(), "#{pane_dead}"), "0");
    }

    assert_eq!(
        server.backend.open_background_view(&opts).unwrap(),
        rimz::mux::BackgroundViewLaunch::Launched,
    );
    assert_eq!(server.display(session, "#{session_id}"), session_id);
    let replacement = server.stdout(&["list-windows", "-t", session, "-F", "#{window_id}"]);
    assert_ne!(replacement, window);
    assert_eq!(replacement.lines().count(), 1);
    let panes = server.stdout(&["list-panes", "-t", &replacement, "-F", "#{pane_dead}"]);
    assert_eq!(panes.lines().count(), pane_count);
    assert!(
        panes.lines().all(|dead| dead == "0"),
        "replacement must be live: {panes}"
    );
    assert_eq!(
        server.show_option(&["-w", "-t", &replacement], "remain-on-exit"),
        "off"
    );
    assert_eq!(
        sidebar_pane_ids(&server, session, Some(&replacement)).len(),
        usize::from(dock_sidebar),
    );
}

#[test]
fn split_close_on_exit_overrides_retention_without_changing_siblings() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-split-retention";
    ensure_rimz_session(&server, session, Some((160, 50)));
    server.tmux(&["set-option", "-g", "remain-on-exit", "on"]);
    let window = server.display(session, "#{window_id}");
    server.tmux(&["set-option", "-w", "-t", &window, "remain-on-exit", "on"]);
    let mut panes = Vec::new();
    for close_on_exit in [true, false] {
        panes.push(
            server
                .backend
                .split_pane(SplitPaneOptions {
                    target: SplitTarget::Session(session.to_owned()),
                    command: Some(vec!["sleep".to_owned(), "120".to_owned()]),
                    close_on_exit,
                    ..Default::default()
                })
                .unwrap()
                .unwrap(),
        );
    }
    for (pane, retained) in panes.iter().zip([false, true]) {
        end_pane_command(&server, pane.raw());
        wait_for_pane_exit(&server, &window, pane.raw(), retained);
    }
    assert_eq!(server.show_option(&["-g"], "remain-on-exit"), "on");
    assert_eq!(
        server.show_option(&["-w", "-t", &window], "remain-on-exit"),
        "on"
    );
}

#[test]
fn open_background_view_births_dashboard_leading_and_daemons_side_by_side() {
    require_tmux!();
    let server = TmuxServer::new();
    server.ensure_with_shell("rimz-bgview");
    let (_stub_dir, stub) = sidebar_command_stub();
    let sidebar = sidebar_opts(server._tempdir.path(), "rimz-bgview", stub, Some(120));
    // Install the `after-new-window` sidebar hook the way `rimz start` does
    // before launching the background views.
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("open_sidebar");
    let working_window = server.display("rimz-bgview", "#{window_id}");
    let dashboard_opts = rimz::mux::BackgroundViewOptions {
        view: rimz::mux::DaemonView {
            name: rimz::pane::DASHBOARD_VIEW_NAME.to_owned(),
            panes: vec![sleep_host()],
            lead: true,
        },
        sidebar: sidebar.clone(),
    };
    let first = server
        .backend
        .open_background_view(&dashboard_opts)
        .expect("first dashboard launch");
    assert_eq!(first, rimz::mux::BackgroundViewLaunch::Launched);
    assert_eq!(
        server
            .window_names("rimz-bgview")
            .first()
            .map(String::as_str),
        Some(rimz::pane::DASHBOARD_VIEW_NAME),
        "dashboard window must lead the session, got {:?}",
        server.window_names("rimz-bgview"),
    );
    assert_eq!(
        server.display("rimz-bgview", "#{window_id}"),
        working_window,
        "launch must leave focus on the pre-existing working window",
    );
    let dashboard_panes = server.wait_for_panes("rimz-bgview:dashboard", 2);
    assert_eq!(
        dashboard_panes.len(),
        2,
        "dashboard window should be born sidebar | stats: {dashboard_panes:?}"
    );
    assert_eq!(
        server
            .backend
            .open_background_view(&dashboard_opts)
            .expect("second dashboard launch"),
        rimz::mux::BackgroundViewLaunch::AlreadyRunning,
    );

    let daemons_opts = rimz::mux::BackgroundViewOptions {
        view: rimz::mux::DaemonView {
            name: rimz::pane::DAEMONS_VIEW_NAME.to_owned(),
            panes: vec![sleep_host(), sleep_host()],
            lead: false,
        },
        sidebar: sidebar.clone(),
    };
    assert_eq!(
        server
            .backend
            .open_background_view(&daemons_opts)
            .expect("first daemons launch"),
        rimz::mux::BackgroundViewLaunch::Launched,
    );
    let names = server.window_names("rimz-bgview");
    assert_eq!(
        names.first().map(String::as_str),
        Some(rimz::pane::DASHBOARD_VIEW_NAME),
        "dashboard stays leftmost after rimzd opens: {names:?}",
    );
    assert_eq!(
        names.last().map(String::as_str),
        Some(rimz::pane::DAEMONS_VIEW_NAME),
        "rimzd must trail, never lead: {names:?}",
    );
    assert_eq!(
        server.display("rimz-bgview", "#{window_id}"),
        working_window,
        "rimzd launch must leave focus on the working window",
    );
    let panes = server.wait_for_panes("rimz-bgview:rimzd", 3);
    assert_eq!(panes.len(), 3, "expected three rimzd panes, got {panes:?}");
    assert!(
        panes
            .iter()
            .all(|pane| pane.top == panes[0].top && pane.height == panes[0].height),
        "rimzd panes must tile side by side: {panes:?}",
    );
    let mut sorted = panes.clone();
    sorted.sort_by_key(|pane| pane.left);
    assert!(
        sorted[0].left < sorted[1].left && sorted[1].left < sorted[2].left,
        "sidebar and both daemons must occupy distinct columns: {sorted:?}",
    );
    let host_widths = [sorted[1].width, sorted[2].width];
    assert!(
        host_widths[0].abs_diff(host_widths[1]) <= 1,
        "daemon host widths should be equal within rounding, got {sorted:?}",
    );
    assert_eq!(
        server
            .backend
            .open_background_view(&daemons_opts)
            .expect("second daemons launch"),
        rimz::mux::BackgroundViewLaunch::AlreadyRunning,
    );
}

#[test]
fn repair_daemon_view_recreates_missing_daemons_side_by_side() {
    require_tmux!();
    let server = TmuxServer::new();
    server.ensure_with_shell("rimz-bg-repair");
    let (stub_dir, stub) = sidebar_command_stub();
    let sidebar = sidebar_opts(server._tempdir.path(), "rimz-bg-repair", stub, Some(120));
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("open_sidebar");
    let view = rimz::mux::DaemonView {
        name: rimz::pane::DAEMONS_VIEW_NAME.to_owned(),
        panes: vec![
            held_managed_pane(stub_dir.path(), "rimz", &["codex", "app-server", "serve"]),
            held_managed_pane(
                stub_dir.path(),
                "rimz",
                &[
                    "daemon",
                    "host",
                    "--workspace-id",
                    sidebar.workspace_id.as_str(),
                    "--",
                    "claude",
                    "remote-control",
                    "--spawn",
                    "worktree",
                ],
            ),
        ],
        lead: false,
    };
    server
        .backend
        .open_background_view(&rimz::mux::BackgroundViewOptions {
            view: view.clone(),
            sidebar: sidebar.clone(),
        })
        .expect("open daemon view");
    let listing = server
        .backend
        .list_panes(PaneListOptions {
            session_name: Some("rimz-bg-repair".to_owned()),
            consistency: PaneReadConsistency::PreferAuthoritative,
            ..Default::default()
        })
        .expect("list panes");
    let broker = listing
        .panes
        .iter()
        .find(|pane| pane_has_marker(pane, "app-server"))
        .expect("Codex broker")
        .pane_id
        .clone();
    let claude = listing
        .panes
        .iter()
        .find(|pane| pane_has_marker(pane, "remote-control"))
        .expect("Claude host")
        .pane_id
        .clone();
    server.tmux(&["kill-pane", "-t", claude.raw()]);
    server.tmux(&["kill-pane", "-t", broker.raw()]);

    assert_eq!(
        rimz::daemon_view::repair_daemon_view(&server.backend, &sidebar, &view),
        rimz::daemon_view::RepairOutcome::Converged,
    );

    let panes = server.wait_for_panes("rimz-bg-repair:rimzd", 3);
    assert_eq!(
        panes.len(),
        3,
        "repair should restore both daemon panes side by side: {panes:?}"
    );
    assert!(
        panes
            .iter()
            .all(|pane| pane.top == panes[0].top && pane.height == panes[0].height),
        "repaired daemon panes must tile side by side: {panes:?}"
    );
    let listing = server
        .backend
        .list_panes(PaneListOptions {
            session_name: Some("rimz-bg-repair".to_owned()),
            consistency: PaneReadConsistency::PreferAuthoritative,
            ..Default::default()
        })
        .expect("list repaired panes");
    let broker = listing
        .panes
        .iter()
        .find(|pane| pane_has_marker(pane, "app-server"))
        .expect("repaired Codex broker");
    let claude = listing
        .panes
        .iter()
        .find(|pane| pane_has_marker(pane, "remote-control"))
        .expect("repaired Claude host");
    let broker_left = panes
        .iter()
        .find(|pane| pane.id == broker.pane_id.raw())
        .expect("broker geometry")
        .left;
    let claude_left = panes
        .iter()
        .find(|pane| pane.id == claude.pane_id.raw())
        .expect("claude geometry")
        .left;
    assert!(
        broker_left < claude_left,
        "Codex broker must stay to the left of Claude host: {panes:?}"
    );
}

#[test]
fn repair_restores_missing_leading_broker_left_of_surviving_claude() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-bg-lead-repair";
    server.ensure_with_shell(session);
    let (stub_dir, stub) = sidebar_command_stub();
    let sidebar = sidebar_opts(server._tempdir.path(), session, stub, Some(120));
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("open_sidebar");
    let view = rimz::mux::DaemonView {
        name: rimz::pane::DAEMONS_VIEW_NAME.to_owned(),
        panes: vec![
            held_managed_pane(stub_dir.path(), "rimz", &["codex", "app-server", "serve"]),
            held_managed_pane(
                stub_dir.path(),
                "rimz",
                &[
                    "daemon",
                    "host",
                    "--workspace-id",
                    sidebar.workspace_id.as_str(),
                    "--",
                    "claude",
                    "remote-control",
                    "--spawn",
                    "worktree",
                ],
            ),
        ],
        lead: false,
    };
    server
        .backend
        .open_background_view(&rimz::mux::BackgroundViewOptions {
            view: view.clone(),
            sidebar: sidebar.clone(),
        })
        .expect("open daemon view");
    let target = format!("{session}:rimzd");
    server.wait_for_panes(&target, 3);
    let list = || {
        server
            .backend
            .list_panes(PaneListOptions {
                session_name: Some(session.to_owned()),
                consistency: PaneReadConsistency::RequireAuthoritative,
                ..Default::default()
            })
            .expect("list panes")
    };
    let listing = list();
    let sidebar_id = listing
        .panes
        .iter()
        .find(|pane| {
            pane.view_name.as_deref() == Some(rimz::pane::DAEMONS_VIEW_NAME)
                && !pane_has_marker(pane, "app-server")
                && !pane_has_marker(pane, "remote-control")
        })
        .expect("sidebar pane")
        .pane_id
        .clone();
    let broker_id = listing
        .panes
        .iter()
        .find(|pane| pane_has_marker(pane, "app-server"))
        .expect("initial Codex broker")
        .pane_id
        .clone();
    let claude_id = listing
        .panes
        .iter()
        .find(|pane| pane_has_marker(pane, "remote-control"))
        .expect("initial Claude host")
        .pane_id
        .clone();

    // Case 1: sidebar present, only the leading Codex broker dies.
    server.tmux(&["kill-pane", "-t", broker_id.raw()]);
    let pre_repair = server.wait_for_panes(&target, 2);
    let pre_repair_sidebar = pre_repair
        .iter()
        .find(|pane| pane.id == sidebar_id.raw())
        .expect("pre-repair sidebar geom");
    let pre_repair_claude = pre_repair
        .iter()
        .find(|pane| pane.id == claude_id.raw())
        .expect("pre-repair claude geom");
    assert_eq!(
        rimz::daemon_view::repair_daemon_view(&server.backend, &sidebar, &view),
        rimz::daemon_view::RepairOutcome::Converged,
    );
    let panes = server.wait_for_panes(&target, 3);
    assert!(
        panes
            .iter()
            .all(|pane| pane.top == panes[0].top && pane.height == panes[0].height),
        "repaired panes must stay full height: {panes:?}",
    );
    let after = list();
    let repaired_broker = after
        .panes
        .iter()
        .find(|pane| pane_has_marker(pane, "app-server"))
        .expect("repaired Codex broker")
        .pane_id
        .clone();
    let surviving_claude = after
        .panes
        .iter()
        .find(|pane| pane_has_marker(pane, "remote-control"))
        .expect("surviving Claude host")
        .pane_id
        .clone();
    assert_eq!(
        surviving_claude, claude_id,
        "repair must preserve the surviving Claude host without restarting it",
    );
    let sidebar_geom = panes
        .iter()
        .find(|pane| pane.id == sidebar_id.raw())
        .expect("sidebar geom");
    let broker_geom = panes
        .iter()
        .find(|pane| pane.id == repaired_broker.raw())
        .expect("broker geom");
    let claude_geom = panes
        .iter()
        .find(|pane| pane.id == surviving_claude.raw())
        .expect("claude geom");
    assert!(
        sidebar_geom.left < broker_geom.left && broker_geom.left < claude_geom.left,
        "expected sidebar < broker < claude order: {panes:?}",
    );
    // tmux 3.5..=3.7c gives a killed middle pane's columns to its left
    // neighbour (the stub sidebar), whereas 3.8 gives them to the right
    // (Claude). Assert repair's own effect against the post-kill geometry:
    // sidebar untouched, and broker + Claude halving Claude's region.
    assert_eq!(
        (sidebar_geom.left, sidebar_geom.width),
        (pre_repair_sidebar.left, pre_repair_sidebar.width),
        "repair must not split the sidebar when restoring the broker: \
         before={pre_repair:?} after={panes:?}",
    );
    assert_eq!(
        broker_geom.left, pre_repair_claude.left,
        "broker must occupy the leading edge of Claude's pre-repair region: \
         before={pre_repair:?} after={panes:?}",
    );
    assert!(
        broker_geom.width + claude_geom.width + 1 == pre_repair_claude.width
            && broker_geom.width.abs_diff(claude_geom.width) <= 1,
        "broker and Claude must halve Claude's pre-repair width: \
         before={pre_repair:?} after={panes:?}",
    );

    // Case 2: sidebar is also missing while Claude survives.
    server.tmux(&["kill-pane", "-t", sidebar_id.raw()]);
    server.tmux(&["kill-pane", "-t", repaired_broker.raw()]);
    let pre_repair = server.wait_for_panes(&target, 1);
    let pre_repair_claude = pre_repair
        .iter()
        .find(|pane| pane.id == claude_id.raw())
        .expect("pre-repair claude geom without sidebar");
    assert_eq!(
        rimz::daemon_view::repair_daemon_view(&server.backend, &sidebar, &view),
        rimz::daemon_view::RepairOutcome::Converged,
    );
    let panes = server.wait_for_panes(&target, 2);
    assert!(
        panes
            .iter()
            .all(|pane| pane.top == panes[0].top && pane.height == panes[0].height),
        "repaired panes without sidebar must stay full height: {panes:?}",
    );
    let after = list();
    let repaired_broker = after
        .panes
        .iter()
        .find(|pane| pane_has_marker(pane, "app-server"))
        .expect("repaired Codex broker without sidebar")
        .pane_id
        .clone();
    let surviving_claude = after
        .panes
        .iter()
        .find(|pane| pane_has_marker(pane, "remote-control"))
        .expect("surviving Claude host without sidebar")
        .pane_id
        .clone();
    assert_eq!(surviving_claude, claude_id);
    let broker_geom = panes
        .iter()
        .find(|pane| pane.id == repaired_broker.raw())
        .expect("broker geom");
    let claude_geom = panes
        .iter()
        .find(|pane| pane.id == surviving_claude.raw())
        .expect("claude geom");
    assert_eq!(
        broker_geom.left, pre_repair_claude.left,
        "broker must occupy the leading edge of Claude's pre-repair region without a sidebar: \
         before={pre_repair:?} after={panes:?}",
    );
    assert!(
        broker_geom.left < claude_geom.left,
        "broker must land left of surviving Claude even without a sidebar: {panes:?}",
    );
    assert!(
        broker_geom.width + claude_geom.width + 1 == pre_repair_claude.width
            && broker_geom.width.abs_diff(claude_geom.width) <= 1,
        "broker must split Claude evenly: before={pre_repair:?} after={panes:?}",
    );
}

#[test]
fn open_background_view_appends_daemons_after_last_window_when_index_zero_is_free() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-bg-renumber-off";
    server.ensure_with_shell(session);
    let (stub_dir, stub) = sidebar_command_stub();
    let sidebar = sidebar_opts(server._tempdir.path(), session, stub, Some(120));
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("open_sidebar");
    server.tmux(&["set-option", "-t", session, "base-index", "0"]);
    server.tmux(&["set-option", "-t", session, "renumber-windows", "off"]);

    let dashboard = rimz::mux::DaemonView {
        name: rimz::pane::DASHBOARD_VIEW_NAME.to_owned(),
        panes: vec![held_managed_pane(
            stub_dir.path(),
            "rimz",
            &[
                "daemon",
                "content",
                "--workspace-id",
                sidebar.workspace_id.as_str(),
            ],
        )],
        lead: true,
    };
    server
        .backend
        .open_background_view(&rimz::mux::BackgroundViewOptions {
            view: dashboard,
            sidebar: sidebar.clone(),
        })
        .expect("open dashboard");
    // Close dashboard while renumber-windows is off so slot 0 is vacated.
    server.tmux(&["kill-window", "-t", &format!("{session}:dashboard")]);

    let daemons = rimz::mux::DaemonView {
        name: rimz::pane::DAEMONS_VIEW_NAME.to_owned(),
        panes: vec![held_managed_pane(
            stub_dir.path(),
            "rimz",
            &["codex", "app-server", "serve"],
        )],
        lead: false,
    };
    assert_eq!(
        server
            .backend
            .open_background_view(&rimz::mux::BackgroundViewOptions {
                view: daemons,
                sidebar,
            })
            .expect("open trailing rimzd"),
        rimz::mux::BackgroundViewLaunch::Launched,
    );
    let windows: Vec<(u64, String)> = server
        .stdout(&[
            "list-windows",
            "-t",
            session,
            "-F",
            "#{window_index}\t#{window_name}",
        ])
        .lines()
        .map(|line| {
            let (idx, name) = line.split_once('\t').expect("window index and name");
            (idx.parse::<u64>().expect("window index"), name.to_owned())
        })
        .collect();
    assert_eq!(windows.len(), 2, "expected work + rimzd: {windows:?}");
    let (work_idx, work_name) = &windows[0];
    let (rimzd_idx, rimzd_name) = &windows[1];
    assert_ne!(work_name, rimz::pane::DAEMONS_VIEW_NAME, "{windows:?}");
    assert_eq!(rimzd_name, rimz::pane::DAEMONS_VIEW_NAME, "{windows:?}");
    assert!(
        rimzd_idx > work_idx,
        "rimzd must open after the last window even when index 0 is free: {windows:?}",
    );
}

#[test]
fn repair_opens_absent_daemons_tab_when_a_host_is_scheduled_and_leaves_dashboard_closed() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-bg-autoopen";
    server.ensure_with_shell(session);
    let (stub_dir, stub) = sidebar_command_stub();
    let sidebar = sidebar_opts(server._tempdir.path(), session, stub, Some(120));
    server.backend.open_sidebar(&sidebar, &[]).unwrap();
    let focused = server.display(session, "#{window_id}");

    // A wholly closed dashboard stays closed under automatic repair.
    let dashboard = rimz::mux::DaemonView {
        name: rimz::pane::DASHBOARD_VIEW_NAME.to_owned(),
        panes: vec![held_managed_pane(
            stub_dir.path(),
            "rimz",
            &[
                "daemon",
                "content",
                "--workspace-id",
                sidebar.workspace_id.as_str(),
            ],
        )],
        lead: true,
    };
    assert_eq!(
        rimz::daemon_view::repair_daemon_view(&server.backend, &sidebar, &dashboard),
        rimz::daemon_view::RepairOutcome::Converged,
    );
    assert!(
        !server
            .window_names(session)
            .iter()
            .any(|name| name == rimz::pane::DASHBOARD_VIEW_NAME),
        "closed dashboard must stay closed on auto-repair",
    );

    // An absent daemons tab opens trailing when a host is scheduled under automatic repair.
    let daemons = rimz::mux::DaemonView {
        name: rimz::pane::DAEMONS_VIEW_NAME.to_owned(),
        panes: vec![held_managed_pane(
            stub_dir.path(),
            "rimz",
            &[
                "daemon",
                "host",
                "--workspace-id",
                sidebar.workspace_id.as_str(),
                "--",
                "claude",
                "remote-control",
                "--spawn",
                "worktree",
            ],
        )],
        lead: false,
    };
    assert_eq!(
        rimz::daemon_view::repair_daemon_view(&server.backend, &sidebar, &daemons),
        rimz::daemon_view::RepairOutcome::Converged,
    );
    let names = server.window_names(session);
    assert_eq!(
        names.last().map(String::as_str),
        Some(rimz::pane::DAEMONS_VIEW_NAME),
        "auto-opened rimzd must trail the working window: {names:?}",
    );
    assert_ne!(
        names.first().map(String::as_str),
        Some(rimz::pane::DAEMONS_VIEW_NAME),
        "auto-opened rimzd must not lead: {names:?}",
    );
    assert_eq!(server.display(session, "#{window_id}"), focused);
    let panes = server.wait_for_panes(&format!("{session}:rimzd"), 2);
    assert_eq!(panes.len(), 2, "sidebar + Claude host: {panes:?}");

    // Retiring the sole Claude host closes its pane.
    let empty_daemons = rimz::mux::DaemonView {
        name: rimz::pane::DAEMONS_VIEW_NAME.to_owned(),
        panes: Vec::new(),
        lead: false,
    };
    assert_eq!(
        rimz::daemon_view::repair_daemon_view(&server.backend, &sidebar, &empty_daemons),
        rimz::daemon_view::RepairOutcome::Converged,
    );
    let remaining = server.wait_for_panes(&format!("{session}:rimzd"), 1);
    assert_eq!(
        remaining.len(),
        1,
        "only the sidebar should remain after closing the disabled Claude host: {remaining:?}"
    );
}

#[test]
fn explicit_repair_reopens_a_closed_dashboard_without_moving_focus() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-bg-reopen";
    server.ensure_with_shell(session);
    let (_stub_dir, stub) = sidebar_command_stub();
    let sidebar = sidebar_opts(server._tempdir.path(), session, stub, Some(120));
    server.backend.open_sidebar(&sidebar, &[]).unwrap();
    let opts = rimz::mux::BackgroundViewOptions {
        view: rimz::mux::DaemonView {
            name: rimz::pane::DASHBOARD_VIEW_NAME.to_owned(),
            panes: vec![sleep_host()],
            lead: true,
        },
        sidebar: sidebar.clone(),
    };
    server.backend.open_background_view(&opts).unwrap();
    server.tmux(&["kill-window", "-t", &format!("{session}:dashboard")]);
    assert!(
        !server
            .window_names(session)
            .iter()
            .any(|name| name == rimz::pane::DASHBOARD_VIEW_NAME)
    );
    let focused = server.display(session, "#{window_id}");
    let record: rimz::workspace::record::WorkspaceRecord =
        serde_json::from_value(serde_json::json!({
            "layout": 2,
            "workspace_id": sidebar.workspace_id,
            "session_name": session,
            "project_root": sidebar.project_root,
            "updated_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
    assert_eq!(
        rimz::daemon_view::reopen_daemon_view(
            &server.backend,
            &sidebar,
            rimz::daemon_view::ReopenTarget::Dashboard,
            || Some((record.clone(), sidebar.rimz_bin.clone())),
            &rimz::config::MachineConfig::default(),
        ),
        rimz::daemon_view::ReopenOutcome::Reopened,
        "explicit repair must reopen a wholly closed dashboard",
    );
    let panes = server.wait_for_panes(&format!("{session}:dashboard"), 2);
    assert_eq!(
        panes.len(),
        2,
        "sidebar and stats must be present: {panes:?}"
    );
    assert_eq!(server.display(session, "#{window_id}"), focused);
    assert_eq!(
        server.window_names(session).first().map(String::as_str),
        Some(rimz::pane::DASHBOARD_VIEW_NAME)
    );
}

#[test]
fn open_tab_builds_multi_column_layout() {
    require_tmux!();
    let server = TmuxServer::new();
    let cwd = TempDir::new().expect("cwd tempdir");
    server
        .backend
        .ensure_session(&session_opts(
            "rimz-tab",
            WorkspaceId::from_project_root(cwd.path()),
            cwd.path(),
            cwd.path(),
            Some((300, 50)),
        ))
        .expect("ensure_session");
    let (_stub_dir, stub) = sidebar_command_stub();
    let sidebar = SidebarPaneOptions {
        runtime: rimz::RuntimePaths::for_state_under(
            &rimz::StatePaths::under(WorkspaceId::from_project_root(cwd.path()), cwd.path())
                .expect("fixture state"),
            cwd.path(),
        ),
        workspace_id: WorkspaceId::from_project_root(cwd.path()),
        project_root: cwd.path().to_path_buf(),
        cwd: cwd.path().to_path_buf(),
        ..sidebar_opts(server._tempdir.path(), "rimz-tab", stub, Some(300))
    };
    // Installs the `after-new-window` hook so the new tab is born with a sidebar.
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("open_sidebar");
    let work_pane = || PaneCmd {
        argv: vec!["sleep".to_owned(), "600".to_owned()],
        name: None,
    };
    let sidebar_width = u64::from(
        sidebar
            .target
            .cols(sidebar.detected_view_size.map(|(cols, _)| cols))
            .get(),
    );
    let want_cwd = cwd.path().canonicalize().expect("canonicalize cwd");
    // Each shape is born as full-height columns of even rows: the reported
    // two-by-two team layout, a ragged pair, and a three-column mix.
    for (title, rows_per_column) in [
        ("work", &[2_usize, 2][..]),
        ("ragged", &[2, 1][..]),
        ("mixed", &[1, 2, 3][..]),
    ] {
        server
            .backend
            .open_tab(&TabOptions {
                env: Default::default(),
                title: title.to_owned(),
                panes: LayoutPanes {
                    columns: rows_per_column
                        .iter()
                        .map(|rows| tiled_column((0..*rows).map(|_| work_pane()).collect()))
                        .collect(),
                    focused_pane: rows_per_column.iter().sum::<usize>() - 1,
                },
                focus: true,
                dock_sidebar: true,
                after: None,
                sidebar: sidebar.clone(),
            })
            .expect("open_tab");
        let target = format!("rimz-tab:{title}");
        let panes = server.wait_for_panes(&target, rows_per_column.iter().sum::<usize>() + 1);
        let window_height: u64 = server
            .display(&target, "#{window_height}")
            .parse()
            .expect("window height");
        assert_grid(&panes, window_height, sidebar_width, rows_per_column);
        let last_pane = panes
            .iter()
            .max_by_key(|pane| (pane.left, pane.top))
            .expect("a work pane");
        assert_eq!(
            server.display(&target, "#{pane_left},#{pane_top}"),
            format!("{},{}", last_pane.left, last_pane.top),
            "focused_pane selects the last layout pane: {panes:?}",
        );
        // Every work pane runs in the requested cwd.
        for pane in panes.iter().filter(|pane| pane.left > 0) {
            assert_eq!(
                Path::new(&pane.path).canonicalize().ok().as_deref(),
                Some(want_cwd.as_path()),
                "each work pane runs in the tab cwd: {pane:?}",
            );
        }
        // `focus: true` made the new tab the session's current window.
        assert_eq!(
            server.display("rimz-tab", "#{window_name}"),
            title,
            "focus: true should select the new window",
        );
    }
    server
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "solo".to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![work_pane()])],
                focused_pane: 0,
            },
            focus: false,
            dock_sidebar: true,
            after: None,
            sidebar,
        })
        .expect("open solo tab");
    let panes = server.wait_for_panes("rimz-tab:solo", 2);
    assert_eq!(
        panes.len(),
        2,
        "a single-pane layout is born `sidebar | work`: {panes:?}",
    );
    assert_eq!(
        panes.iter().filter(|p| p.left == 0).count(),
        1,
        "the sidebar docks at the left edge: {panes:?}",
    );
    let work = panes
        .iter()
        .find(|p| p.left > 0)
        .expect("a work pane to the right of the sidebar");
    assert_eq!(
        Path::new(&work.path).canonicalize().ok().as_deref(),
        Some(want_cwd.as_path()),
        "the work pane runs in the tab cwd: {work:?}",
    );
    assert_eq!(
        server.display("rimz-tab", "#{window_name}"),
        "mixed",
        "focus: false should leave the session on its previous window",
    );
}

#[test]
fn stacked_splits_collapse_the_column() {
    require_tmux!();
    let server = TmuxServer::new();
    let cwd = TempDir::new().expect("cwd tempdir");
    server
        .backend
        .ensure_session(&session_opts(
            "rimz-stacked",
            WorkspaceId::from_project_root(cwd.path()),
            cwd.path(),
            cwd.path(),
            Some((120, 50)),
        ))
        .expect("ensure_session");
    let (_stub_dir, stub) = sidebar_command_stub();
    let sidebar = SidebarPaneOptions {
        runtime: rimz::RuntimePaths::for_state_under(
            &rimz::StatePaths::under(WorkspaceId::from_project_root(cwd.path()), cwd.path())
                .expect("fixture state"),
            cwd.path(),
        ),
        workspace_id: WorkspaceId::from_project_root(cwd.path()),
        project_root: cwd.path().to_path_buf(),
        cwd: cwd.path().to_path_buf(),
        ..sidebar_opts(server._tempdir.path(), "rimz-stacked", stub, Some(120))
    };
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("open_sidebar");
    server
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "stacked".to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![PaneCmd {
                    argv: vec!["sleep".to_owned(), "600".to_owned()],
                    name: None,
                }])],
                focused_pane: 0,
            },
            focus: true,
            dock_sidebar: true,
            after: None,
            sidebar,
        })
        .expect("open_tab");

    let initial = server.wait_for_panes("rimz-stacked:stacked", 2);
    let sidebar_width = initial
        .iter()
        .find(|pane| pane.left == 0)
        .expect("sidebar pane")
        .width;
    let work_width = initial
        .iter()
        .find(|pane| pane.left > 0)
        .expect("work pane")
        .width;
    let mut target = PaneId::from_parts(
        MuxName::Tmux,
        initial
            .iter()
            .find(|pane| pane.left > 0)
            .expect("work pane")
            .id
            .clone(),
    );
    let mut known = initial
        .iter()
        .map(|pane| pane.id.clone())
        .collect::<std::collections::BTreeSet<_>>();

    server.tmux(&["select-pane", "-t", &initial[0].id]);

    for _ in 0..2 {
        server
            .backend
            .split_pane(SplitPaneOptions {
                target: SplitTarget::Pane(target),
                cwd: Some(cwd.path().display().to_string()),
                command: Some(vec!["sleep".to_owned(), "600".to_owned()]),
                title: None,
                close_on_exit: true,
                env: Default::default(),
                placement: SplitPlacement::Stacked,
                focus: false,
            })
            .expect("stacked split");
        let panes = server.wait_for_panes("rimz-stacked:stacked", known.len() + 1);
        let new_id = panes
            .iter()
            .map(|pane| pane.id.clone())
            .find(|id| !known.contains(id))
            .expect("new split pane");
        known.insert(new_id.clone());
        target = PaneId::from_parts(MuxName::Tmux, new_id);
    }

    let panes = server.wait_for_panes("rimz-stacked:stacked", 4);
    assert_eq!(
        panes
            .iter()
            .find(|pane| pane.left == 0)
            .expect("sidebar pane")
            .width,
        sidebar_width,
        "stacked splits must not resize the sidebar: {panes:?}",
    );
    let work = panes
        .iter()
        .filter(|pane| pane.left > 0)
        .collect::<Vec<_>>();
    assert_eq!(work.len(), 3, "expected three work panes: {panes:?}");
    assert!(
        work.iter().all(|pane| pane.width == work_width),
        "stacked splits must preserve the target column width: {panes:?}",
    );
    assert_stack(
        &server,
        &work.iter().map(|pane| pane.id.clone()).collect::<Vec<_>>(),
        target.raw(),
    );
}

fn stack_split(server: &TmuxServer, target: &str, placement: SplitPlacement) -> PaneId {
    server
        .backend
        .split_pane(SplitPaneOptions {
            target: SplitTarget::Pane(PaneId::from_parts(MuxName::Tmux, target)),
            cwd: Some(std::env::temp_dir().display().to_string()),
            command: Some(vec!["sleep".into(), "600".into()]),
            title: Some("stack member".into()),
            close_on_exit: true,
            env: Default::default(),
            placement,
            focus: false,
        })
        .unwrap()
        .unwrap()
}

fn stack_fixture(server: &TmuxServer) -> (String, Vec<String>) {
    ensure_rimz_session(server, "stacks", Some((160, 60)));
    let caller = server.display("stacks", "#{pane_id}");
    let first = stack_split(
        server,
        &caller,
        SplitPlacement::Directional(rimz::mux::SplitDirection::Right),
    );
    let second = stack_split(server, first.raw(), SplitPlacement::Stacked);
    let third = stack_split(server, second.raw(), SplitPlacement::Stacked);
    (
        caller,
        vec![first.raw().into(), second.raw().into(), third.raw().into()],
    )
}

fn assert_stack(server: &TmuxServer, members: &[String], open: &str) {
    let marks = members
        .iter()
        .map(|pane| server.display(pane, "#{@rimz_stack}"))
        .collect::<Vec<_>>();
    assert!(!marks[0].is_empty(), "members must be marked: {marks:?}");
    assert!(
        marks.iter().all(|mark| *mark == marks[0]),
        "one stack id: {marks:?}"
    );
    for pane in members {
        assert_eq!(
            server.display(pane, "#{@rimz_stack_open}"),
            if pane == open { "1" } else { "" },
            "open flag on {pane}; {}",
            server.stdout(&[
                "list-panes",
                "-t",
                pane,
                "-F",
                "#{pane_id}|#{@rimz_stack}|#{@rimz_stack_open}|#{pane_height}|#{pane_active}"
            ])
        );
        let height: u64 = server.display(pane, "#{pane_height}").parse().unwrap();
        assert!(
            if pane == open {
                height > 1
            } else {
                height == 1
            },
            "{pane} height {height}, open {open}"
        );
    }
}

#[test]
fn stack_focus_resize_close_and_zoom_restore_the_open_member() {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, mut members) = stack_fixture(&server);
    server.tmux(&["select-pane", "-t", &members[0]]);
    assert_stack(&server, &members, &members[0]);
    server.tmux(&["select-pane", "-D"]);
    assert_stack(&server, &members, &members[1]);
    server.tmux(&["select-pane", "-U"]);
    assert_stack(&server, &members, &members[0]);
    server.tmux(&["select-pane", "-t", &caller]);
    server.tmux(&["resize-window", "-t", &caller, "-y", "80"]);
    assert_stack(&server, &members, &members[0]);
    server.tmux(&["kill-pane", "-t", &members.pop().unwrap()]);
    assert_stack(&server, &members, &members[0]);
    server.tmux(&["select-pane", "-t", &members[0]]);
    server.tmux(&["resize-pane", "-Z", "-t", &members[0]]);
    server.tmux(&["select-pane", "-Z", "-t", &members[1]]);
    server.tmux(&["resize-window", "-t", &members[1], "-y", "90"]);
    assert_eq!(server.display(&members[1], "#{window_zoomed_flag}"), "1");
    server.tmux(&["resize-pane", "-Z", "-t", &members[1]]);
    assert_stack(&server, &members, &members[1]);
    server.tmux(&["kill-pane", "-t", &members.pop().unwrap()]);
    assert_stack(&server, &members, &members[0]);
}

fn pane_shapes(
    server: &TmuxServer,
    anchor: &str,
    count: usize,
) -> BTreeMap<String, (u64, u64, u64, u64)> {
    server
        .wait_for_panes(anchor, count)
        .into_iter()
        .map(|pane| (pane.id, (pane.left, pane.top, pane.width, pane.height)))
        .collect()
}

fn assert_directional_beside(
    server: &TmuxServer,
    members: &[String],
    foreign: &[String],
    direction: rimz::mux::SplitDirection,
    focus: bool,
) {
    let count = members.len() + foreign.len();
    let before = pane_shapes(server, &members[0], count);
    let window = server.display(&members[0], "#{window_id}");
    let active = server.display(&window, "#{pane_id}");
    let open = members
        .iter()
        .find(|id| server.display(id, "#{@rimz_stack_open}") == "1")
        .unwrap();
    let left = before[&members[0]].0;
    let width = before[&members[0]].2;
    let top = members.iter().map(|id| before[id].1).min().unwrap();
    let bottom = members
        .iter()
        .map(|id| before[id].1 + before[id].3)
        .max()
        .unwrap();
    let created = server
        .backend
        .split_pane(SplitPaneOptions {
            target: SplitTarget::Pane(PaneId::from_parts(MuxName::Tmux, &members[0])),
            placement: SplitPlacement::Directional(direction),
            focus,
            command: Some(vec!["sleep".into(), "600".into()]),
            ..Default::default()
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        server.display(created.raw(), "#{@rimz_stack}"),
        "",
        "a beside pane is not a stack member"
    );
    assert_stack(server, members, open);
    let after = pane_shapes(server, &members[0], count + 1);
    let new = after[created.raw()];
    match direction {
        rimz::mux::SplitDirection::Left => {
            assert_eq!((new.1, new.3), (top, bottom - top));
            assert!(new.2.abs_diff(width / 2) <= 1, "{before:?}; {after:?}");
            for id in members {
                let member = after[id];
                assert!(new.0 + new.2 < member.0, "{after:?}");
                assert_eq!((member.1, member.3), (before[id].1, before[id].3));
            }
        }
        rimz::mux::SplitDirection::Right => {
            assert_eq!((new.1, new.3), (top, bottom - top));
            assert!(new.2.abs_diff(width / 2) <= 1, "{before:?}; {after:?}");
            for id in members {
                let member = after[id];
                assert!(member.0 + member.2 < new.0, "{after:?}");
                assert_eq!((member.1, member.3), (before[id].1, before[id].3));
            }
        }
        rimz::mux::SplitDirection::Down => {
            assert_eq!((new.0, new.2), (left, width));
            assert!(
                new.3.abs_diff((bottom - top) / 2) <= 1,
                "{before:?}; {after:?}"
            );
            for id in members {
                assert!(after[id].1 + after[id].3 < new.1, "{after:?}");
            }
        }
    }
    for id in foreign {
        assert_eq!(after[id], before[id], "foreign pane {id}");
    }
    assert_eq!(
        server.display(&window, "#{pane_id}"),
        if focus { created.raw() } else { &active }
    );
    let mut ordered = members.to_vec();
    ordered.sort_by_key(|id| after[id].1);
    assert_eq!(&ordered, members);
    server.tmux(&["select-pane", "-t", &members[1]]);
    assert_stack(server, members, &members[1]);
    let restored = pane_shapes(server, &members[0], count + 1);
    assert_eq!(
        restored[created.raw()],
        new,
        "stack focus must not resize its neighbour"
    );
    for id in foreign {
        assert_eq!(restored[id], before[id], "foreign pane {id} after focus");
    }
}

#[test]
fn directional_right_split_goes_beside_the_whole_stack() {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, members) = stack_fixture(&server);
    server.tmux(&["new-window", "-t", "stacks", "-n", "other", "sleep 600"]);
    assert_directional_beside(
        &server,
        &members,
        &[caller],
        rimz::mux::SplitDirection::Right,
        false,
    );
    assert_eq!(server.display("stacks", "#{window_name}"), "other");
}

#[test]
fn directional_down_split_goes_beside_the_whole_stack() {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, members) = stack_fixture(&server);
    assert_directional_beside(
        &server,
        &members,
        &[caller],
        rimz::mux::SplitDirection::Down,
        true,
    );
}

#[test]
fn directional_right_split_needs_no_open_member() {
    directional_split_without_an_open_member(rimz::mux::SplitDirection::Right);
}

#[test]
fn directional_down_split_needs_no_open_member() {
    directional_split_without_an_open_member(rimz::mux::SplitDirection::Down);
}

fn directional_split_without_an_open_member(direction: rimz::mux::SplitDirection) {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, mut members) = stack_fixture(&server);
    server.tmux(&["kill-pane", "-t", &members.pop().unwrap()]);
    let before = pane_shapes(&server, &caller, 3);
    let mark = server.display(&members[0], "#{@rimz_stack}");
    for id in &members {
        assert_eq!(server.display(id, "#{@rimz_stack_open}"), "");
    }
    let new = stack_split(&server, &members[0], SplitPlacement::Directional(direction));
    assert_eq!(
        server.display(new.raw(), "#{@rimz_stack}"),
        "",
        "{direction:?} must go beside a stack with no open flag"
    );
    let after = pane_shapes(&server, &caller, 4);
    assert_eq!(after[&caller], before[&caller]);
    let neighbour = after[new.raw()];
    for id in &members {
        assert_eq!(server.display(id, "#{@rimz_stack}"), mark);
        assert_eq!(server.display(id, "#{@rimz_stack_open}"), "");
        match direction {
            rimz::mux::SplitDirection::Left => {
                assert!(neighbour.0 + neighbour.2 < after[id].0, "{after:?}");
                assert_eq!((after[id].1, after[id].3), (before[id].1, before[id].3));
            }
            rimz::mux::SplitDirection::Right => {
                assert!(after[id].0 + after[id].2 < neighbour.0, "{after:?}");
                assert_eq!((after[id].1, after[id].3), (before[id].1, before[id].3));
            }
            rimz::mux::SplitDirection::Down => {
                assert!(after[id].1 + after[id].3 < neighbour.1, "{after:?}");
                assert_eq!((after[id].0, after[id].2), (before[id].0, before[id].2));
            }
        }
    }
    match direction {
        rimz::mux::SplitDirection::Left | rimz::mux::SplitDirection::Right => {
            assert_eq!(
                (neighbour.1, neighbour.3),
                (before[&caller].1, before[&caller].3)
            )
        }
        rimz::mux::SplitDirection::Down => assert_eq!(
            (neighbour.0, neighbour.2),
            (before[&members[0]].0, before[&members[0]].2)
        ),
    }
}

#[test]
fn directional_splits_isolate_a_stack_from_foreign_rows() {
    require_tmux!();
    for direction in [
        rimz::mux::SplitDirection::Right,
        rimz::mux::SplitDirection::Down,
    ] {
        let server = TmuxServer::new();
        ensure_rimz_session(&server, "stacks", Some((160, 70)));
        let above = server.display("stacks", "#{pane_id}");
        let first = stack_split(
            &server,
            &above,
            SplitPlacement::Directional(rimz::mux::SplitDirection::Down),
        );
        let second = stack_split(&server, first.raw(), SplitPlacement::Stacked);
        let third = stack_split(&server, second.raw(), SplitPlacement::Stacked);
        let members: [String; 3] = [first.raw().into(), second.raw().into(), third.raw().into()];
        server.tmux(&["select-pane", "-t", &members[0]]);
        assert_directional_beside(&server, &members, &[above], direction, false);
    }
}

#[test]
fn directional_split_dissolves_a_lone_stack_even_after_refocus() {
    require_tmux!();
    for direction in [
        rimz::mux::SplitDirection::Down,
        rimz::mux::SplitDirection::Right,
    ] {
        let server = TmuxServer::new();
        let (caller, members) = stack_fixture(&server);
        let anchor = stack_split(
            &server,
            &caller,
            SplitPlacement::Directional(rimz::mux::SplitDirection::Right),
        );
        let second = stack_split(&server, anchor.raw(), SplitPlacement::Stacked);
        server.tmux(&["select-pane", "-t", &members[0]]);
        for id in &members[1..] {
            server.tmux(&["kill-pane", "-t", id]);
        }
        server.tmux(&["select-pane", "-t", &caller]);
        let before = pane_shapes(&server, &caller, 4)[&members[0]];
        let new = stack_split(&server, &members[0], SplitPlacement::Directional(direction));
        let initial = pane_shapes(&server, &caller, 5)[new.raw()];
        match direction {
            rimz::mux::SplitDirection::Down => assert!(
                initial.3.abs_diff(before.3 / 2) <= 1,
                "{direction:?} newcomer crushed at birth: before {before:?}, new {initial:?}"
            ),
            rimz::mux::SplitDirection::Left | rimz::mux::SplitDirection::Right => assert!(
                initial.2.abs_diff(before.2 / 2) <= 1,
                "{direction:?} newcomer crushed at birth: before {before:?}, new {initial:?}"
            ),
        }
        server.tmux(&["select-pane", "-t", &members[0]]);
        // Exercise restore after refocus without changing the requested geometry.
        let layout = server.display(&caller, "#{window_layout}");
        server.tmux(&["select-layout", "-t", &caller, &layout]);
        assert_eq!(
            pane_shapes(&server, &caller, 5)[new.raw()],
            initial,
            "{direction:?} newcomer resized by restore after refocusing the survivor"
        );
        server.tmux(&["select-pane", "-t", anchor.raw()]);
        assert_eq!(
            pane_shapes(&server, &caller, 5)[new.raw()],
            initial,
            "{direction:?} newcomer resized after refocusing the other stack"
        );
        assert_stack(
            &server,
            &[anchor.raw().into(), second.raw().into()],
            anchor.raw(),
        );
        for pane in [members[0].as_str(), new.raw()] {
            assert_eq!(server.display(pane, "#{@rimz_stack}"), "");
            assert_eq!(server.display(pane, "#{@rimz_stack_open}"), "");
        }
    }
}

#[test]
fn directional_split_of_a_broken_stack_falls_back_to_join() {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, members) = stack_fixture(&server);
    server.tmux(&["swap-pane", "-s", &members[1], "-t", &caller]);
    let mark = server.display(&members[0], "#{@rimz_stack}");
    let new = stack_split(
        &server,
        &members[0],
        SplitPlacement::Directional(rimz::mux::SplitDirection::Right),
    );
    assert_eq!(server.display(new.raw(), "#{@rimz_stack}"), mark);
}

#[test]
fn stacked_split_refreshes_members_after_a_member_exits() {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, members) = stack_fixture(&server);
    server.tmux(&[
        "set-hook",
        "-g",
        "after-split-window",
        &format!(
            "set-hook -gu -t {caller} after-split-window ; kill-pane -t {}",
            members[1]
        ),
    ]);
    let new = stack_split(&server, &members[2], SplitPlacement::Stacked);
    assert_eq!(
        server.display(new.raw(), "#{@rimz_stack}"),
        server.display(&members[0], "#{@rimz_stack}"),
        "the newcomer must be marked despite the exited member"
    );
    assert_stack(
        &server,
        &[members[0].clone(), members[2].clone(), new.raw().into()],
        new.raw(),
    );
}

#[test]
fn directional_stack_split_refreshes_members_after_a_member_exits() {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, members) = stack_fixture(&server);
    server.tmux(&[
        "set-hook",
        "-g",
        "after-split-window",
        &format!(
            "set-hook -gu -t {caller} after-split-window ; kill-pane -t {}",
            members[1]
        ),
    ]);
    let new = stack_split(
        &server,
        &members[0],
        SplitPlacement::Directional(rimz::mux::SplitDirection::Right),
    );
    assert!(!pane_shapes(&server, &caller, 4).contains_key(&members[1]));
    assert_joined_after_stack_refusal(
        &server,
        &[members[0].clone(), members[2].clone(), new.raw().into()],
        new.raw(),
    );
}

#[test]
fn directional_stack_split_refuses_changed_marks_without_changed_leaves() {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, members) = stack_fixture(&server);
    server.tmux(&[
        "set-hook",
        "-g",
        "after-split-window",
        &format!(
            "set-hook -gu -t {caller} after-split-window ; set-option -pu -t {} @rimz_stack",
            members[1]
        ),
    ]);
    let new = stack_split(
        &server,
        &members[0],
        SplitPlacement::Directional(rimz::mux::SplitDirection::Right),
    );
    assert_eq!(server.display(&members[1], "#{@rimz_stack}"), "");
    assert_joined_after_stack_refusal(
        &server,
        &[members[0].clone(), members[2].clone(), new.raw().into()],
        new.raw(),
    );
}

#[test]
fn directional_stack_split_refreshes_flags_on_a_concurrent_joiner() {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, mut members) = stack_fixture(&server);
    let mark = server.display(&members[0], "#{@rimz_stack}");
    let incoming = server.stdout(&[
        "new-window",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        "stacks",
        "sleep 600",
    ]);
    server.tmux(&["set-hook", "-g", "after-split-window", &format!(
        "set-hook -gu -t {caller} after-split-window ; join-pane -v -d -s {incoming} -t {} ; set-option -p -t {incoming} @rimz_stack {mark} ; set-option -p -t {incoming} @rimz_stack_open 1", members[2]
    )]);
    let new = stack_split(
        &server,
        &members[0],
        SplitPlacement::Directional(rimz::mux::SplitDirection::Right),
    );
    assert_eq!(pane_shapes(&server, &caller, 6).len(), 6);
    members.extend([incoming, new.raw().into()]);
    assert_joined_after_stack_refusal(&server, &members, new.raw());
}

fn assert_joined_after_stack_refusal(server: &TmuxServer, members: &[String], open: &str) {
    let mark = server.display(&members[0], "#{@rimz_stack}");
    assert!(!mark.is_empty());
    for pane in members {
        assert_eq!(
            server.display(pane, "#{@rimz_stack}"),
            mark,
            "member {pane}"
        );
        assert_eq!(
            server.display(pane, "#{@rimz_stack_open}"),
            if pane == open { "1" } else { "" },
            "open flag on {pane}"
        );
    }
    assert!(
        server
            .display(open, "#{pane_height}")
            .parse::<u64>()
            .unwrap()
            > 1
    );
    assert_eq!(server.display(open, "#{@rimz_stack_layout_guard}"), "");
}

#[test]
fn directional_stack_split_preserves_an_after_split_resize() {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, mut members) = stack_fixture(&server);
    server.tmux(&[
        "set-hook",
        "-g",
        "after-split-window",
        &format!("set-hook -gu -t {caller} after-split-window ; resize-pane -t {caller} -x 110"),
    ]);
    let new = stack_split(
        &server,
        &members[0],
        SplitPlacement::Directional(rimz::mux::SplitDirection::Right),
    );
    assert_eq!(
        server.display(&caller, "#{pane_width}"),
        "110",
        "the rewrite must not undo the after-split hook's resize"
    );
    members.push(new.raw().into());
    assert_joined_after_stack_refusal(&server, &members, new.raw());
}

#[test]
fn directional_stack_split_guards_the_layout_read_before_apply() {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, members) = stack_fixture(&server);
    // Change geometry after the applying batch records the read, before its check.
    server.tmux(&["set-hook", "-g", "after-set-option", &format!(
        "if-shell -F -t {caller} '#{{@rimz_stack_layout_guard}}' {{ set-hook -gu -t {caller} after-set-option ; resize-pane -t {caller} -x 90 }}"
    )]);
    let new = stack_split(
        &server,
        &members[0],
        SplitPlacement::Directional(rimz::mux::SplitDirection::Right),
    );
    assert_eq!(
        server.display(&caller, "#{pane_width}"),
        "90",
        "a stale rewrite must not undo the intervening resize"
    );
    assert_eq!(
        server.display(new.raw(), "#{@rimz_stack}"),
        server.display(&members[0], "#{@rimz_stack}")
    );
    assert_eq!(server.display(new.raw(), "#{@rimz_stack_layout_guard}"), "");
}

#[test]
fn focus_changes_preserve_two_independent_stacks() {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, first) = stack_fixture(&server);
    let anchor = stack_split(
        &server,
        &caller,
        SplitPlacement::Directional(rimz::mux::SplitDirection::Right),
    );
    let middle = stack_split(&server, anchor.raw(), SplitPlacement::Stacked);
    let bottom = stack_split(&server, middle.raw(), SplitPlacement::Stacked);
    let stacks = [
        first,
        vec![
            anchor.raw().into(),
            middle.raw().into(),
            bottom.raw().into(),
        ],
    ];
    assert_ne!(
        server.display(&stacks[0][0], "#{@rimz_stack}"),
        server.display(&stacks[1][0], "#{@rimz_stack}")
    );
    let shape = |members: &[String]| {
        members
            .iter()
            .map(|pane| {
                server.display(
                    pane,
                    "#{pane_id}|#{@rimz_stack}|#{@rimz_stack_open}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}",
                )
            })
            .collect::<Vec<_>>()
    };
    let mut open = [2, 2];
    for (index, members) in stacks.iter().enumerate() {
        assert_stack(&server, members, &members[open[index]]);
    }
    for index in [0, 1, 0, 1] {
        let other = 1 - index;
        let unchanged = shape(&stacks[other]);
        for (args, expanded) in [
            (vec!["select-pane", "-t", stacks[index][0].as_str()], 0),
            (vec!["select-pane", "-D"], 1),
            (vec!["select-pane", "-D"], 2),
            (vec!["select-pane", "-U"], 1),
        ] {
            server.tmux(&args);
            open[index] = expanded;
            for (stack, members) in stacks.iter().enumerate() {
                assert_stack(&server, members, &members[open[stack]]);
            }
            assert_eq!(shape(&stacks[other]), unchanged);
        }
    }
}

#[test]
fn collapsed_member_can_split_and_restart_without_losing_membership() {
    require_tmux!();
    let server = TmuxServer::new();
    let (_, mut members) = stack_fixture(&server);
    server.tmux(&[
        "set-hook",
        "-g",
        "after-split-window",
        "set-option -p -F @stack_birth_height '#{pane_height}'",
    ]);
    let new = stack_split(&server, &members[0], SplitPlacement::Stacked);
    assert!(
        server
            .display(new.raw(), "#{@stack_birth_height}")
            .parse::<u64>()
            .unwrap()
            > 1,
        "new pane must not be collapsed before its open decision"
    );
    members.push(new.raw().into());
    assert_stack(&server, &members, new.raw());
    server.tmux(&["select-pane", "-t", &members[1]]);
    let replacement = stack_split(
        &server,
        &members[0],
        SplitPlacement::Rejoin(rimz::mux::SplitDirection::Right),
    );
    members.push(replacement.raw().into());
    let old = members.remove(0);
    server.tmux(&["kill-pane", "-t", &old]);
    assert_stack(&server, &members, &members[0]);
}

#[test]
fn stacked_splits_preserve_panes_above_the_caller() {
    require_tmux!();
    let server = TmuxServer::new();
    ensure_rimz_session(&server, "stacks", Some((160, 60)));
    let above = server.display("stacks", "#{pane_id}");
    server.tmux(&[
        "set-window-option",
        "-t",
        &above,
        "pane-border-status",
        "top",
    ]);
    let caller = stack_split(
        &server,
        &above,
        SplitPlacement::Directional(rimz::mux::SplitDirection::Down),
    );
    let first = stack_split(
        &server,
        caller.raw(),
        SplitPlacement::Directional(rimz::mux::SplitDirection::Right),
    );
    let height = server.display(&above, "#{pane_height}");
    let second = stack_split(&server, first.raw(), SplitPlacement::Stacked);
    assert_eq!(server.display(&above, "#{pane_height}"), height);
    let third = stack_split(&server, first.raw(), SplitPlacement::Stacked);
    assert_eq!(server.display(&above, "#{pane_height}"), height);
    assert_stack(
        &server,
        &[first.raw().into(), second.raw().into(), third.raw().into()],
        third.raw(),
    );
}

#[test]
fn lone_stack_member_restart_preserves_panes_above_the_caller() {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, members) = stack_fixture(&server);
    for pane in &members[1..] {
        server.tmux(&["kill-pane", "-t", pane]);
    }
    let above = server.stdout(&[
        "split-window",
        "-v",
        "-f",
        "-b",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        &caller,
        "sleep 600",
    ]);
    let height = server.display(&above, "#{pane_height}");
    let replacement = stack_split(
        &server,
        &members[0],
        SplitPlacement::Rejoin(rimz::mux::SplitDirection::Right),
    );
    assert_eq!(server.display(&above, "#{pane_height}"), height);
    assert_eq!(
        server.display(replacement.raw(), "#{@rimz_stack}"),
        server.display(&members[0], "#{@rimz_stack}")
    );
    server.tmux(&["kill-pane", "-t", &members[0]]);
    assert_eq!(server.display(&above, "#{pane_height}"), height);
    assert_stack(&server, &[replacement.raw().into()], replacement.raw());
}

#[test]
fn rimz_borders_label_every_pane_in_a_background_stack_window() {
    require_tmux!();
    let server = TmuxServer::new();
    ensure_rimz_session(&server, "stacks", Some((160, 60)));
    let current = server.display("stacks", "#{pane_id}");
    let background = server.stdout(&[
        "new-window",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        "stacks",
        "sleep 600",
    ]);
    let cwd = std::env::temp_dir();
    let mut opts = session_opts(
        "stacks",
        WorkspaceId::from_project_root(Path::new("/tmp/rimz-stacks")),
        &cwd,
        &cwd,
        Some((160, 60)),
    );
    opts.config.theme = toml::from_str("muted = '#112233'\nbody = '#445566'").unwrap();
    server.backend.ensure_session(&opts).unwrap();
    let new = stack_split(&server, &background, SplitPlacement::Stacked);
    assert_stack(
        &server,
        &[background.clone(), new.raw().into()],
        &background,
    );
    assert_eq!(server.display(&background, "#{pane-border-status}"), "top");
    server.tmux(&[
        "select-pane",
        "-t",
        &background,
        "-T",
        rimz::pane::SIDEBAR_CHROME_TITLE,
    ]);
    server.tmux(&["set-option", "-p", "-t", new.raw(), "@rimz_title", "@coder"]);
    server.tmux(&["set-option", "-p", "-t", new.raw(), "@rimz_kind", "claude"]);
    let border = |pane: &str| {
        let output = server.output(&[
            "display-message",
            "-p",
            "-t",
            pane,
            "#{E:pane-border-format}",
        ]);
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end_matches('\n')
            .to_owned()
    };
    assert_eq!(border(&background), "");
    assert_eq!(border(new.raw()), "#[fg=#d97757] @coder ");
    for kind in ["", "unknown-agent"] {
        server.tmux(&["set-option", "-p", "-t", new.raw(), "@rimz_kind", kind]);
        assert_eq!(border(new.raw()), "#[fg=#445566] @coder ");
    }
    server.tmux(&["set-option", "-p", "-t", &current, "@rimz_kind", "claude"]);
    assert_eq!(
        border(&current),
        format!(
            "#[fg=#112233] {} ",
            server.display(&current, "#{pane_current_command}")
        )
    );
    for pane in [&background, &current] {
        assert_eq!(server.display(pane, "#{@rimz_borders}"), "1");
    }
    assert_eq!(server.display("stacks", "#{pane_id}"), current);
}

#[test]
fn rimz_borders_reapply_and_survive_the_last_stack_member() {
    require_tmux!();
    let server = TmuxServer::new();
    let (caller, members) = stack_fixture(&server);
    assert_eq!(server.display(&caller, "#{pane-border-status}"), "top");
    let border = server.display(&caller, "#{pane-border-format}");
    assert!(
        !border.contains("@rimz_stack") && border.contains("@rimz_title"),
        "{border}"
    );
    let other = server.stdout(&[
        "new-window",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        "stacks",
        "sleep 600",
    ]);
    ensure_rimz_session(&server, "stacks", Some((160, 60)));
    assert_eq!(server.display(&caller, "#{pane-border-status}"), "top");
    assert_eq!(server.display(&other, "#{pane-border-status}"), "top");
    for pane in &members {
        server.tmux(&["kill-pane", "-t", pane]);
    }
    assert_eq!(server.display(&caller, "#{pane-border-status}"), "top");
    assert_eq!(server.display(&caller, "#{@rimz_borders}"), "1");
}

#[test]
fn explicit_border_off_keeps_rimz_format_without_drawing_a_row() {
    require_tmux!();
    let server = TmuxServer::new();
    let cwd = TempDir::new().unwrap();
    let mut opts = session_opts(
        "stacks",
        WorkspaceId::from_project_root(cwd.path()),
        cwd.path(),
        cwd.path(),
        Some((160, 60)),
    );
    opts.config.tmux = toml::from_str("pane_border_status = 'off'\n").unwrap();
    server.backend.ensure_session(&opts).unwrap();
    let caller = server.display("stacks", "#{pane_id}");
    let first = stack_split(
        &server,
        &caller,
        SplitPlacement::Directional(rimz::mux::SplitDirection::Right),
    );
    let second = stack_split(&server, first.raw(), SplitPlacement::Stacked);
    assert_stack(
        &server,
        &[first.raw().into(), second.raw().into()],
        second.raw(),
    );
    assert_eq!(server.display(&caller, "#{pane-border-status}"), "off");
    assert_eq!(server.display(&caller, "#{@rimz_borders}"), "1");
    assert!(
        server
            .display(&caller, "#{pane-border-format}")
            .contains("@rimz_title")
    );
}

#[test]
fn collapsed_stack_member_counted_capture_keeps_earlier_output() {
    require_tmux!();
    let server = TmuxServer::new();
    let (_, members) = stack_fixture(&server);
    let printed = &members[0];
    server.tmux(&["select-pane", "-t", printed]);
    server.tmux(&[
        "respawn-pane",
        "-k",
        "-t",
        printed,
        "printf 'earlier-stack-output\\nsecond-line\\n'; exec sleep 600",
    ]);
    let pane = PaneId::from_parts(MuxName::Tmux, printed);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !server
        .backend
        .capture_pane(&pane, "stacks", Some(60), false)
        .unwrap()
        .raw_text
        .contains("earlier-stack-output")
    {
        assert!(Instant::now() < deadline, "output before collapse");
        thread::sleep(Duration::from_millis(10));
    }
    server.tmux(&["select-pane", "-t", &members[1]]);
    assert_eq!(server.display(printed, "#{pane_height}"), "1");
    let capture = server
        .backend
        .capture_pane(&pane, "stacks", Some(60), false)
        .unwrap();
    assert!(
        capture.raw_text.contains("earlier-stack-output"),
        "{capture:?}"
    );
}

#[test]
fn stack_hooks_preserve_user_global_hooks() {
    require_tmux!();
    let server = TmuxServer::new();
    server.ensure_with_shell("stacks");
    server.tmux(&[
        "set-hook",
        "-g",
        "window-pane-changed",
        "set-option -g @probe 1",
    ]);
    let (_, members) = stack_fixture(&server);
    server.tmux(&["select-pane", "-t", &members[0]]);
    assert_stack(&server, &members, &members[0]);
    assert_eq!(server.stdout(&["show-options", "-gv", "@probe"]), "1");
}

#[test]
fn companion_append_accepts_existing_stack() {
    require_tmux!();
    assert_companion_stack_append("intact");
}

#[test]
fn companion_append_accepts_stack_without_open_member() {
    require_tmux!();
    assert_companion_stack_append("no-open");
}

#[test]
fn companion_append_accepts_lone_stack_survivor() {
    require_tmux!();
    assert_companion_stack_append("lone");
}

#[test]
fn companion_append_marks_newcomer_when_a_member_exits_during_split() {
    require_tmux!();
    assert_companion_stack_append("member-exit");
}

fn assert_companion_stack_append(state: &str) {
    let server = TmuxServer::new();
    let (caller, mut members) = stack_fixture(&server);
    server.tmux(&["select-pane", "-t", &caller, "-T", "rimz-sidebar"]);
    match state {
        "no-open" => {
            server.tmux(&["kill-pane", "-t", &members.pop().unwrap()]);
            assert!(
                members
                    .iter()
                    .all(|pane| server.display(pane, "#{@rimz_stack_open}").is_empty())
            );
        }
        "lone" => {
            for pane in members.drain(..2) {
                server.tmux(&["kill-pane", "-t", &pane]);
            }
        }
        "member-exit" => {
            let exiting = members.remove(1);
            server.tmux(&[
                "set-hook",
                "-g",
                "after-split-window",
                &format!("set-hook -gu -t {caller} after-split-window ; kill-pane -t {exiting}"),
            ]);
        }
        "intact" => {}
        _ => panic!("unknown stack state"),
    }
    let result = server
        .backend
        .append_companion_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: "stacks".into(),
                pane_id: PaneId::from_parts(MuxName::Tmux, &members[0]),
            },
            cwd: None,
            command: Some(vec!["sleep".into(), "600".into()]),
            title: None,
            close_on_exit: true,
            env: Default::default(),
            placement: SplitPlacement::Stacked,
            focus: false,
        })
        .unwrap();
    assert_eq!(result, rimz::mux::CompanionPaneAppend::Opened);
    let panes = server.wait_for_panes(&caller, members.len() + 2);
    let new = panes
        .iter()
        .find(|pane| pane.id != caller && !members.contains(&pane.id))
        .expect("new member");
    members.push(new.id.clone());
    assert_stack(&server, &members, &new.id);
}

#[test]
fn companion_append_refuses_pre_upgrade_grid_without_spawning() {
    require_tmux!();
    let server = TmuxServer::new();
    ensure_rimz_session(&server, "grid", Some((160, 45)));
    let sidebar = server.display("grid", "#{pane_id}");
    server.tmux(&["select-pane", "-t", &sidebar, "-T", "rimz-sidebar"]);
    let first = stack_split(
        &server,
        &sidebar,
        SplitPlacement::Directional(rimz::mux::SplitDirection::Right),
    );
    stack_split(
        &server,
        first.raw(),
        SplitPlacement::Directional(rimz::mux::SplitDirection::Down),
    );
    let before = server.stdout(&["list-panes", "-t", &sidebar, "-F", "#{pane_id}"]);
    assert_eq!(
        server
            .backend
            .append_companion_pane(SplitPaneOptions {
                target: SplitTarget::SessionPane {
                    session_name: "grid".to_owned(),
                    pane_id: first
                },
                command: Some(vec!["sleep".to_owned(), "600".to_owned()]),
                ..Default::default()
            })
            .unwrap(),
        rimz::mux::CompanionPaneAppend::Full
    );
    assert_eq!(
        server.stdout(&["list-panes", "-t", &sidebar, "-F", "#{pane_id}"]),
        before
    );
}

#[test]
fn stacked_layout_birth_opens_focus_or_last_in_each_column() {
    require_tmux!();
    let server = TmuxServer::new();
    ensure_rimz_session(&server, "stacks", Some((240, 70)));
    let (_stub_dir, stub) = sidebar_command_stub();
    let sidebar = sidebar_opts(server._tempdir.path(), "stacks", stub, Some(240));
    server.backend.open_sidebar(&sidebar, &[]).unwrap();
    let columns = (0..2)
        .map(|_| LayoutColumn {
            stacked: true,
            panes: (0..3)
                .map(|_| PaneCmd {
                    argv: vec!["sleep".into(), "600".into()],
                    name: None,
                })
                .collect(),
        })
        .collect();
    server
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "birth".into(),
            panes: LayoutPanes {
                columns,
                focused_pane: 4,
            },
            focus: true,
            dock_sidebar: true,
            after: None,
            sidebar,
        })
        .unwrap();
    let panes = server.wait_for_panes("stacks:birth", 7);
    let mut columns = BTreeMap::<u64, Vec<PaneGeom>>::new();
    for pane in panes.into_iter().filter(|pane| pane.left > 0) {
        columns.entry(pane.left).or_default().push(pane);
    }
    assert_eq!(columns.len(), 2);
    for (index, column) in columns.values_mut().enumerate() {
        column.sort_by_key(|pane| pane.top);
        let ids = column
            .iter()
            .map(|pane| pane.id.clone())
            .collect::<Vec<_>>();
        assert_stack(&server, &ids, &ids[if index == 1 { 1 } else { 2 }]);
    }
}

#[test]
fn open_tab_after_anchor_inserts_next_to_it() {
    require_tmux!();
    let server = TmuxServer::new();
    let cwd = TempDir::new().expect("cwd tempdir");
    let session = "rimz-tab-anchor";
    server
        .backend
        .ensure_session(&session_opts(
            session,
            WorkspaceId::from_project_root(cwd.path()),
            cwd.path(),
            cwd.path(),
            Some((120, 40)),
        ))
        .expect("ensure_session");
    let (_stub_dir, stub) = sidebar_command_stub();
    let sidebar = SidebarPaneOptions {
        runtime: rimz::RuntimePaths::for_state_under(
            &rimz::StatePaths::under(WorkspaceId::from_project_root(cwd.path()), cwd.path())
                .expect("fixture state"),
            cwd.path(),
        ),
        workspace_id: WorkspaceId::from_project_root(cwd.path()),
        project_root: cwd.path().to_path_buf(),
        cwd: cwd.path().to_path_buf(),
        ..sidebar_opts(server._tempdir.path(), session, stub, Some(120))
    };
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("open_sidebar");
    server.tmux(&["rename-window", "-t", session, "anchor"]);
    let anchor = PaneId::from_parts(MuxName::Tmux, server.display(session, "#{pane_id}"));
    server.tmux(&["new-window", "-d", "-t", session, "-n", "middle", "sh"]);
    server.tmux(&["new-window", "-d", "-t", session, "-n", "tail", "sh"]);
    server.tmux(&["select-window", "-t", &format!("{session}:tail")]);

    server
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "inserted".to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![PaneCmd {
                    argv: vec!["sleep".to_owned(), "600".to_owned()],
                    name: None,
                }])],
                focused_pane: 0,
            },
            focus: false,
            dock_sidebar: true,
            after: Some(anchor),
            sidebar,
        })
        .expect("open anchored tab");

    let windows = server.stdout(&[
        "list-windows",
        "-t",
        session,
        "-F",
        "#{window_index} #{window_name}",
    ]);
    let names = windows
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(_, name)| name)
        .collect::<Vec<_>>();
    assert_eq!(names, ["anchor", "inserted", "middle", "tail"], "{windows}");
    assert_eq!(
        server.display(session, "#{window_name}"),
        "tail",
        "anchored focus: false must preserve the active window, not focus the anchor",
    );
}

#[test]
fn open_tab_can_suppress_hook_docked_sidebar() {
    require_tmux!();
    let server = TmuxServer::new();
    let cwd = TempDir::new().expect("cwd tempdir");
    server
        .backend
        .ensure_session(&session_opts(
            "rimz-gallery",
            WorkspaceId::from_project_root(cwd.path()),
            cwd.path(),
            cwd.path(),
            Some((240, 40)),
        ))
        .expect("ensure_session");
    // Dock suppression must not depend on the renderer's async title escape.
    let (_stub_dir, stub) = delayed_sidebar_title_command_stub();
    let sidebar = SidebarPaneOptions {
        runtime: rimz::RuntimePaths::for_state_under(
            &rimz::StatePaths::under(WorkspaceId::from_project_root(cwd.path()), cwd.path())
                .expect("fixture state"),
            cwd.path(),
        ),
        workspace_id: WorkspaceId::from_project_root(cwd.path()),
        project_root: cwd.path().to_path_buf(),
        cwd: cwd.path().to_path_buf(),
        ..sidebar_opts(server._tempdir.path(), "rimz-gallery", stub, Some(240))
    };
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("open_sidebar");
    let work_pane = || PaneCmd {
        argv: vec!["sleep".to_owned(), "600".to_owned()],
        name: None,
    };
    server
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "gallery".to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![work_pane()])],
                focused_pane: 0,
            },
            focus: true,
            dock_sidebar: false,
            after: None,
            sidebar,
        })
        .expect("open_tab");
    let panes = server.wait_for_panes("rimz-gallery:gallery", 1);
    assert_eq!(
        panes.len(),
        1,
        "undocked tab should carry one work pane and no sidebar: {panes:?}",
    );
    let listed = server
        .backend
        .list_panes(PaneListOptions {
            session_name: Some("rimz-gallery".to_owned()),
            ..Default::default()
        })
        .expect("list panes")
        .panes;
    assert!(
        listed.iter().all(|pane| {
            pane.view_name.as_deref() != Some("gallery")
                || pane.command.as_deref() != Some("rimz-sidebar")
        }),
        "gallery window should not retain the hook-docked sidebar: {listed:?}",
    );
}

/// A tab opened while tmux's latest client is narrow is still laid out at the
/// full attached width: the hook sidebar is re-asserted to the birth width before
/// agent columns split, a stale caller verdict is ignored, and autosizing is
/// restored after the birth correction.

#[test]
fn open_tab_from_narrow_client_normalizes_to_full_width() {
    require_tmux!();
    let server = TmuxServer::new();
    let cwd = TempDir::new().expect("cwd tempdir");
    server
        .backend
        .ensure_session(&session_opts(
            "rimz-narrow-tab",
            WorkspaceId::from_project_root(cwd.path()),
            cwd.path(),
            cwd.path(),
            Some((300, 50)),
        ))
        .expect("ensure_session");
    let (_stub_dir, stub) = sidebar_command_stub();
    let sidebar = SidebarPaneOptions {
        runtime: rimz::RuntimePaths::for_state_under(
            &rimz::StatePaths::under(WorkspaceId::from_project_root(cwd.path()), cwd.path())
                .expect("fixture state"),
            cwd.path(),
        ),
        workspace_id: WorkspaceId::from_project_root(cwd.path()),
        project_root: cwd.path().to_path_buf(),
        cwd: cwd.path().to_path_buf(),
        ..sidebar_opts(server._tempdir.path(), "rimz-narrow-tab", stub, Some(300))
    };
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("open_sidebar");
    let _wide = AttachedTmuxClient::attach(&server.socket, "rimz-narrow-tab", 300, 50);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !server.client_widths("rimz-narrow-tab").contains(&300) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        server.client_widths("rimz-narrow-tab").contains(&300),
        "wide client should register before opening the tab"
    );
    let narrow = AttachedTmuxClient::attach(&server.socket, "rimz-narrow-tab", 150, 50);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let widths = server.client_widths("rimz-narrow-tab");
        if widths.contains(&300) && widths.contains(&150) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "both attached client widths should register, got {widths:?}",
        );
        thread::sleep(Duration::from_millis(25));
    }
    let work_pane = || PaneCmd {
        argv: vec!["sleep".to_owned(), "600".to_owned()],
        name: None,
    };
    server
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "float".to_owned(),
            panes: LayoutPanes {
                columns: vec![
                    tiled_column(vec![work_pane()]),
                    tiled_column(vec![work_pane()]),
                ],
                focused_pane: 0,
            },
            focus: false,
            dock_sidebar: true,
            after: None,
            sidebar: sidebar.clone(),
        })
        .expect("open_tab");
    drop(narrow);
    let target = "rimz-narrow-tab:float";
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let width = server.display(target, "#{window_width}");
        if width == "300" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "new tab should settle on the 300-col client, got {width}"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let panes = server.wait_for_panes(target, 3);
    assert_eq!(
        panes.len(),
        3,
        "tab should be born with a sidebar and two work panes: {panes:?}",
    );
    let sidebar_pane = panes
        .iter()
        .find(|pane| pane.left == 0)
        .expect("the hook-docked sidebar");
    let cap = u64::from(
        sidebar
            .target
            .cols(sidebar.detected_view_size.map(|(cols, _)| cols))
            .get(),
    );
    let lower = cap.saturating_sub(2);
    assert!(
        sidebar_pane.width >= lower && sidebar_pane.width <= cap,
        "sidebar should stay near capped {cap} cols instead of the stale caller width: {panes:?}",
    );
    let work: Vec<_> = panes.iter().filter(|pane| pane.left > 0).collect();
    assert_eq!(
        work.len(),
        2,
        "two work panes sit right of the sidebar: {panes:?}",
    );
    let diff = work[0].width.abs_diff(work[1].width);
    assert!(
        diff <= 2,
        "work columns should split evenly after normalization: {work:?}",
    );
}
