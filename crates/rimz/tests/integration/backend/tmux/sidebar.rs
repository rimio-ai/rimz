#![allow(clippy::print_stdout)]

use std::collections::BTreeSet;
use std::num::NonZeroU16;

use rimz::diag::record::SidebarWidthIntentVerdict;
use rimz::mux::WidthPermille;

use super::support::*;
use crate::backend::shared_view::{
    SidebarView, agent_layout, seed_agents, sidebar_view, wait_frame, wait_screen,
};
use crate::backend::{
    RoomWidthTargetFile, mouse_adopt_intents, read_diag_events, read_room_width_target,
    wait_for_room_width_target,
};

fn bottom_view(client: &mut AttachedTmuxClient, label: &str) -> SidebarView {
    let before = client.screen();
    let before_view = sidebar_view(&before);
    client.send(b"G");
    let last = wait_screen(
        || client.screen(),
        |s| {
            let view = sidebar_view(s);
            s != before
                && view.selection_visible
                && (view.unnamed_bottom_selected()
                    || (view.selected_card().is_some()
                        && view.selected_card() == view.last_card()
                        && view.selected_card() != before_view.selected_card()))
        },
        label,
    );
    if sidebar_view(&last).selected_card().is_none() {
        client.send(b"k");
    }
    sidebar_view(&wait_screen(
        || client.screen(),
        |s| {
            let view = sidebar_view(s);
            view.selected_card().is_some() && view.selected_card() == view.last_card()
        },
        "client selects a bottom card",
    ))
}

#[test]
fn hidden_sidebar_mirrors_a_new_card_before_native_switch() {
    require_tmux!();
    let env = Env::new();
    env.record(&env.project_root);
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let session = "hidden-mirror";
    server
        .backend
        .ensure_session(&session_opts(
            session,
            env.workspace_id.clone(),
            &env.project_root,
            &env.project_root,
            Some((160, 32)),
        ))
        .unwrap();
    for (name, value) in [
        ("RIMZ_HOME", env.rimz_home()),
        ("XDG_RUNTIME_DIR", env.runtime_root.clone()),
        ("XDG_CONFIG_HOME", env.config_root()),
        ("HOME", env.home_root.clone()),
        ("RIMZ_BIN", env.rimz_bin().to_path_buf()),
    ] {
        server.tmux(&[
            "set-environment",
            "-t",
            session,
            name,
            value.to_str().unwrap(),
        ]);
    }
    let opts = SidebarPaneOptions {
        runtime: env.runtime_paths(),
        workspace_id: env.workspace_id.clone(),
        project_root: env.project_root.clone(),
        cwd: env.project_root.clone(),
        ..sidebar_opts(
            server._tempdir.path(),
            session,
            env.rimz_bin().to_owned(),
            Some(160),
        )
    };
    server.backend.open_sidebar(&opts, &[]).unwrap();
    let home = wait_for_sidebar_pane(&server, session, None);
    let before_windows: BTreeSet<_> = list_session_panes(&server, session)
        .into_iter()
        .filter_map(|pane| pane.view_id)
        .collect();
    server
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "agents".to_owned(),
            panes: agent_layout(server._tempdir.path()),
            focus: false,
            after: None,
            sidebar: opts,
        })
        .unwrap();
    let panes = list_session_panes(&server, session);
    let hidden = panes
        .iter()
        .find(|pane| {
            pane.command.as_deref() == Some("rimz-sidebar")
                && pane
                    .view_id
                    .as_ref()
                    .is_some_and(|id| !before_windows.contains(id))
        })
        .unwrap()
        .pane_id
        .clone();
    let client = AttachedTmuxClient::attach(&server.socket, session, 160, 32);
    server.tmux(&["select-pane", "-t", home.raw()]);
    wait_frame(
        &env.runtime_paths(),
        |frame| frame.viewed_panes == [home.clone()],
        &format!("only the home sidebar is viewed before the card appears: {home}"),
    );
    thread::sleep(Duration::from_secs(3));
    let agents: Vec<_> = list_session_panes(&server, session)
        .into_iter()
        .filter(|pane| pane.command.as_deref() == Some("claude"))
        .take(1)
        .collect();
    assert_eq!(agents.len(), 1);
    seed_agents(
        &env.state_path_for(&env.project_root),
        &agents,
        &env.project_root,
    );
    wait_screen(
        || client.screen(),
        |screen| screen.contains("view-card-00"),
        "the watched sidebar shows the new card",
    );
    let captured = capture_pane_until(
        &server.backend,
        &hidden,
        "view-card-00",
        Duration::from_secs(10),
    );
    assert!(
        captured.contains("view-card-00"),
        "the hidden sidebar's native grid must contain the new card before any switch:\n{captured}"
    );
    wait_frame(
        &env.runtime_paths(),
        |frame| frame.viewed_panes == [home.clone()],
        &format!("the client stayed on the home window throughout the hidden capture: {home}"),
    );
}

#[test]
fn two_clients_share_the_sidebar_view_through_detach() {
    require_tmux!();
    let env = Env::new();
    env.record(&env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[sidebar]\nafk_after_secs = 20\n",
    )
    .unwrap();
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let session = "shared-view";
    server
        .backend
        .ensure_session(&session_opts(
            session,
            env.workspace_id.clone(),
            &env.project_root,
            &env.project_root,
            Some((160, 32)),
        ))
        .unwrap();
    for (name, value) in [
        ("RIMZ_HOME", env.rimz_home()),
        ("XDG_RUNTIME_DIR", env.runtime_root.clone()),
        ("XDG_CONFIG_HOME", env.config_root()),
        ("HOME", env.home_root.clone()),
        ("RIMZ_BIN", env.rimz_bin().to_path_buf()),
    ] {
        server.tmux(&[
            "set-environment",
            "-t",
            session,
            name,
            value.to_str().unwrap(),
        ]);
    }
    let opts = SidebarPaneOptions {
        runtime: env.runtime_paths(),
        workspace_id: env.workspace_id.clone(),
        project_root: env.project_root.clone(),
        cwd: env.project_root.clone(),
        ..sidebar_opts(
            server._tempdir.path(),
            session,
            env.rimz_bin().to_owned(),
            Some(160),
        )
    };
    server.backend.open_sidebar(&opts, &[]).unwrap();
    let sidebar = wait_for_sidebar_pane(&server, session, None);
    let before_windows: BTreeSet<_> = list_session_panes(&server, session)
        .into_iter()
        .filter_map(|pane| pane.view_id)
        .collect();
    server
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "agents".to_owned(),
            panes: agent_layout(server._tempdir.path()),
            focus: false,
            after: None,
            sidebar: opts,
        })
        .unwrap();
    let panes = list_session_panes(&server, session);
    let new_windows: BTreeSet<_> = panes
        .iter()
        .filter_map(|pane| pane.view_id.clone())
        .filter(|id| !before_windows.contains(id))
        .collect();
    assert_eq!(new_windows.len(), 1, "one new window: {new_windows:?}");
    let agent_window = new_windows.into_iter().next().unwrap();
    let agents: Vec<_> = panes
        .into_iter()
        .filter(|pane| {
            pane.view_id.as_ref() == Some(&agent_window)
                && pane.command.as_deref() != Some("rimz-sidebar")
        })
        .collect();
    assert_eq!(agents.len(), 12);
    seed_agents(
        &env.state_path_for(&env.project_root),
        &agents,
        &env.project_root,
    );
    let mut first = AttachedTmuxClient::attach(&server.socket, session, 160, 32);
    let mut second = AttachedTmuxClient::attach(&server.socket, session, 160, 32);
    server.tmux(&["select-pane", "-t", sidebar.raw()]);
    wait_screen(
        || first.screen(),
        |s| s.contains("⢿ 12"),
        "all twelve running cards reach the first client",
    );
    wait_screen(
        || second.screen(),
        |s| s.contains("⢿ 12"),
        "all twelve running cards reach the second client",
    );
    wait_frame(
        &env.runtime_paths(),
        |frame| {
            frame.client_views.len() == 2
                && frame
                    .client_views
                    .iter()
                    .all(|client| client.pane_id == sidebar)
        },
        &format!("host resolves both clients on the sidebar before input: {sidebar}"),
    );
    // Home is fixture setup: wait for this terminal's key acknowledgment, not just publication.
    wait_screen(
        || {
            first.send(b"gg");
            first.screen()
        },
        |s| {
            let view = sidebar_view(s);
            view.top_selected()
        },
        "first client starts at the top",
    );
    wait_screen(
        || second.screen(),
        |s| {
            let view = sidebar_view(s);
            view.top_selected()
        },
        "second client starts at the top",
    );
    let bottom = bottom_view(
        &mut first,
        "first client scrolls to bottom with the selection shown",
    );
    wait_screen(
        || second.screen(),
        |s| sidebar_view(s) == bottom,
        "co-viewer sees the same scroll",
    );
    second.send(b"gg");
    wait_screen(
        || first.screen(),
        |s| {
            let view = sidebar_view(s);
            view.top_selected()
        },
        "second client's input updates both views",
    );
    let bottom = bottom_view(
        &mut first,
        "client scrolls to the bottom again before detach",
    );
    wait_screen(
        || second.screen(),
        |s| sidebar_view(s) == bottom,
        "survivor has the scrolled view with the selection before detach",
    );
    let selected = bottom
        .cards
        .iter()
        .position(|(_, selected)| *selected)
        .unwrap();
    let previous = &bottom.cards[selected.checked_sub(1).expect("preceding visible card")].0;
    drop(first);
    let deadline = Instant::now() + Duration::from_secs(5);
    while server
        .backend
        .client_view(ClientFocusOptions {
            session_name: Some(session.to_owned()),
            ..Default::default()
        })
        .unwrap()
        .presence
        .human_clients
        != 1
    {
        assert!(Instant::now() < deadline, "one client must remain attached");
        thread::sleep(Duration::from_millis(50));
    }
    thread::sleep(Duration::from_secs(3));
    assert_eq!(
        sidebar_view(&second.screen()),
        bottom,
        "detach must not restore a stale follower view"
    );
    drop(second);
    wait_frame(
        &env.runtime_paths(),
        |frame| {
            frame.client_views.is_empty()
                && frame
                    .presence
                    .as_ref()
                    .is_some_and(|p| p.human_clients == 0)
        },
        "host resolves full detach before the hold starts",
    );
    thread::sleep(Duration::from_secs(1));
    let mut returning = AttachedTmuxClient::attach(&server.socket, session, 160, 32);
    wait_screen(
        || returning.screen(),
        |s| sidebar_view(s) == bottom,
        "reattach within the hold keeps scroll and selection",
    );
    assert_eq!(
        server
            .backend
            .client_view(ClientFocusOptions {
                session_name: Some(session.to_owned()),
                ..Default::default()
            })
            .unwrap()
            .presence
            .human_clients,
        1,
        "returning client is natively attached"
    );
    wait_frame(
        &env.runtime_paths(),
        |frame| frame.client_views.len() == 1,
        "host resolves the returning client",
    );
    wait_screen(
        || returning.screen(),
        |s| sidebar_view(s) == bottom && !s.contains("zᶻ away"),
        "returning client receives its retained view after resolution",
    );
    returning.send(b"k");
    wait_screen(
        || returning.screen(),
        |s| sidebar_view(s).selected_card() == Some(previous.as_str()),
        "returning input continues the retained cursor, not cached terminal bytes",
    );
    drop(returning);
    wait_frame(
        &env.runtime_paths(),
        |frame| {
            frame.client_views.is_empty()
                && frame
                    .presence
                    .as_ref()
                    .is_some_and(|p| p.human_clients == 0)
        },
        "host resolves the second full detach",
    );
    thread::sleep(Duration::from_secs(23));
    let mut fresh = AttachedTmuxClient::attach(&server.socket, session, 160, 32);
    let expired = sidebar_view(&wait_screen(
        || fresh.screen(),
        |s| {
            let view = sidebar_view(s);
            view.first_card().is_some() && !view.selection_visible
        },
        "reattach after the hold has no carried selection",
    ));
    fresh.send(b"gg");
    let homed = sidebar_view(&wait_screen(
        || fresh.screen(),
        |s| {
            let view = sidebar_view(s);
            view.top_selected()
        },
        "fresh client's home key selects the first listed card",
    ));
    assert_eq!(
        homed.first_card(),
        expired.first_card(),
        "reattach after the hold drops the retained browse offset",
    );
}

#[test]
fn live_work_boundary_resize_is_audited() {
    require_tmux!();

    let env = Env::new();
    env.record(&env.project_root);
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let session = "boundary-audit";
    server
        .backend
        .ensure_session(&session_opts(
            session,
            env.workspace_id.clone(),
            &env.project_root,
            &env.project_root,
            Some((213, 60)),
        ))
        .expect("ensure session");
    for (name, value) in [
        ("RIMZ_HOME", env.rimz_home()),
        ("XDG_STATE_HOME", env.state_root()),
        ("XDG_RUNTIME_DIR", env.runtime_root.clone()),
        ("XDG_CONFIG_HOME", env.config_root()),
        ("HOME", env.home_root.clone()),
        ("RIMZ_BIN", env.rimz_bin().to_path_buf()),
    ] {
        server.tmux(&[
            "set-environment",
            "-t",
            session,
            name,
            value.to_str().expect("utf8 test path"),
        ]);
    }
    let opts = SidebarPaneOptions {
        runtime: env.runtime_paths(),
        workspace_id: env.workspace_id.clone(),
        project_root: env.project_root.clone(),
        cwd: env.project_root.clone(),
        ..sidebar_opts(
            server._tempdir.path(),
            session,
            env.rimz_bin().to_path_buf(),
            Some(213),
        )
    };
    server
        .backend
        .open_sidebar(&opts, &[])
        .expect("open sidebar");
    let sidebar = wait_for_sidebar_pane(&server, session, None);
    wait_for_sidebar_heartbeat(&env);
    let work = list_session_panes(&server, session)
        .into_iter()
        .find(|pane| pane.pane_id != sidebar)
        .expect("work pane");
    server.tmux(&["split-window", "-h", "-t", work.pane_id.raw(), "sleep 600"]);
    server.wait_for_panes(session, 3);
    thread::sleep(Duration::from_millis(1_200));
    let audit_pane = list_session_panes(&server, session)
        .into_iter()
        .find(|pane| pane.pane_id != sidebar && pane.pane_id != work.pane_id)
        .expect("right work pane")
        .pane_id;

    let resize = |width: &str| {
        server.tmux(&["resize-pane", "-t", audit_pane.raw(), "-x", width]);
        thread::sleep(Duration::from_millis(150));
    };
    let width = server
        .display(audit_pane.raw(), "#{pane_width}")
        .parse::<u64>()
        .expect("work width");
    resize(&width.saturating_sub(5).to_string());
    resize(&width.saturating_sub(10).to_string());

    let state = env.state_path_for(&env.project_root);
    let diag = rimz::diag::DiagSink::under(
        state.root.clone(),
        state.workspace_id.clone(),
        session,
        None,
    );
    let path = diag.log_path().expect("diagnostic path");
    let deadline = Instant::now() + Duration::from_secs(10);
    let records = loop {
        let records = std::fs::read_to_string(&path).unwrap_or_default();
        if records.contains("work_pane_boundary_moved") {
            break records;
        }
        assert!(
            Instant::now() < deadline,
            "tmux boundary resize did not reach diagnostics: {records}",
        );
        thread::sleep(Duration::from_millis(25));
    };
    let moves = records
        .lines()
        .filter_map(|line| serde_json::from_str::<rimz::diag::record::DiagEnvelope>(line).ok())
        .filter(|record| {
            matches!(
                record.event,
                rimz::diag::record::DiagEvent::WorkPaneBoundaryMoved { .. }
            )
        })
        .count();
    assert_eq!(moves, 1, "expected one rate-limited boundary record");
}

#[test]
fn manual_sidebar_resize_is_kept_pinned_and_spreads_to_other_windows() {
    require_tmux!();
    assert_manual_sidebar_resize_is_adopted(false);
}

#[test]
fn manual_sidebar_resize_beside_floating_pane_is_kept_pinned_and_spreads() {
    require_tmux!();
    assert_manual_sidebar_resize_is_adopted(true);
}

#[track_caller]
fn wait_for_tmux_pane_width(
    server: &TmuxServer,
    pane: &PaneId,
    want: u64,
    timeout: Duration,
    label: &str,
    evidence: impl FnOnce() -> String,
) {
    let deadline = Instant::now() + timeout;
    loop {
        let last = server.display(pane.raw(), "#{pane_width}");
        if last.parse::<u64>().ok() == Some(want) {
            return;
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for {label} ({pane} -> {want}, last={last:?})\n{}",
                evidence(),
            );
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn assert_manual_sidebar_resize_is_adopted(with_floating_pane: bool) {
    const VIEW_COLS: u16 = 200;
    const VIEW_ROWS: u16 = 50;
    const INITIAL_COLS: u64 = 50;
    const DRAGGED_COLS: u16 = 80;
    const SETTLE: Duration = Duration::from_secs(3);
    // Bound adoption well below EVENT_PANE_TTL (10 s) so a dropped verification
    // pull cannot pass through the idle pane-cache TTL fallback, while keeping
    // headroom above the ~2.5 s quiet-room pin on a loaded host.
    const QUIET_PIN_BUDGET: Duration = Duration::from_secs(7);

    let env = Env::new();
    env.record(&env.project_root);
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    if with_floating_pane && !server.supports_floating_panes() {
        crate::common::skip("tmux predates 3.7 floating panes");
        return;
    }
    let session = if with_floating_pane {
        "drag-adopt-float"
    } else {
        "drag-adopt-tiled"
    };
    server
        .backend
        .ensure_session(&session_opts(
            session,
            env.workspace_id.clone(),
            &env.project_root,
            &env.project_root,
            Some((VIEW_COLS, VIEW_ROWS)),
        ))
        .expect("ensure session");
    for (name, value) in [
        ("RIMZ_HOME", env.rimz_home()),
        ("XDG_STATE_HOME", env.state_root()),
        ("XDG_RUNTIME_DIR", env.runtime_root.clone()),
        ("XDG_CONFIG_HOME", env.config_root()),
        ("HOME", env.home_root.clone()),
        ("RIMZ_BIN", env.rimz_bin().to_path_buf()),
    ] {
        server.tmux(&[
            "set-environment",
            "-t",
            session,
            name,
            value.to_str().expect("utf8 test path"),
        ]);
    }
    let runtime = env.runtime_paths();
    let state = env.state_path_for(&env.project_root);
    let opts = SidebarPaneOptions {
        runtime: runtime.clone(),
        workspace_id: env.workspace_id.clone(),
        project_root: env.project_root.clone(),
        cwd: env.project_root.clone(),
        ..sidebar_opts(
            server._tempdir.path(),
            session,
            env.rimz_bin().to_path_buf(),
            Some(VIEW_COLS),
        )
    };
    server
        .backend
        .open_sidebar(&opts, &[])
        .expect("open sidebar");
    let visible = wait_for_sidebar_pane(&server, session, None);
    let before_windows: BTreeSet<_> = list_session_panes(&server, session)
        .into_iter()
        .filter_map(|pane| pane.view_id)
        .collect();
    let visible_window = before_windows
        .iter()
        .next()
        .expect("visible window id")
        .clone();
    server
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "other".to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![PaneCmd {
                    argv: vec!["sleep".to_owned(), "600".to_owned()],
                    name: None,
                }])],
                focused_pane: 0,
            },
            focus: false,
            after: None,
            sidebar: opts,
        })
        .expect("open second window");
    let hidden_window = list_session_panes(&server, session)
        .into_iter()
        .filter_map(|pane| pane.view_id)
        .find(|id| !before_windows.contains(id))
        .expect("hidden window id");
    let hidden = wait_for_sidebar_pane(&server, session, Some(&hidden_window));

    let _client = AttachedTmuxClient::attach(&server.socket, session, VIEW_COLS, VIEW_ROWS);
    wait_for_sidebar_heartbeat(&env);
    server.wait_for_control_client(session);

    let evidence = || {
        let vis_w = server.display(visible.raw(), "#{pane_width}");
        let hid_w = server.display(hidden.raw(), "#{pane_width}");
        let events = read_diag_events(&state, session);
        let intents = mouse_adopt_intents(&events);
        format!(
            "visible={visible}:{vis_w}, hidden={hidden}:{hid_w}, width_file={:?}, mouse_intents={intents:?}",
            read_room_width_target(&runtime),
        )
    };

    wait_for_tmux_pane_width(
        &server,
        &visible,
        INITIAL_COLS,
        Duration::from_secs(10),
        "visible sidebar initial width",
        evidence,
    );
    wait_for_tmux_pane_width(
        &server,
        &hidden,
        INITIAL_COLS,
        Duration::from_secs(10),
        "hidden sidebar initial width",
        evidence,
    );
    assert_eq!(
        server.display(&visible_window, "#{window_width}"),
        VIEW_COLS.to_string(),
        "visible window width",
    );
    assert_eq!(
        server.display(&hidden_window, "#{window_width}"),
        VIEW_COLS.to_string(),
        "hidden window width",
    );
    wait_for_room_width_target(
        &runtime,
        Duration::from_secs(15),
        |file| !file.pinned,
        "initial unpinned room width target",
        evidence,
    );
    wait_frame(
        &runtime,
        |frame| {
            let mut panes = frame.tabs.iter().flat_map(|tab| &tab.panes);
            panes.any(|pane| pane.pane_id == visible)
                && frame
                    .tabs
                    .iter()
                    .flat_map(|tab| &tab.panes)
                    .any(|pane| pane.pane_id == hidden)
        },
        "host frame includes both windows' sidebars",
    );

    let floating_id = if with_floating_pane {
        let raw = server.stdout(&[
            "new-pane",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            &visible_window,
            "sleep",
            "600",
        ]);
        let floating = PaneId::from_parts(MuxName::Tmux, &raw);
        wait_frame(
            &runtime,
            |frame| {
                frame
                    .tabs
                    .iter()
                    .flat_map(|tab| &tab.panes)
                    .any(|pane| pane.pane_id == floating && pane.is_floating)
            },
            "host frame observes the window's floating pane",
        );
        Some(floating)
    } else {
        None
    };

    // Wait past STRUCTURAL_GUARD_MS so siblings_stable_since_ms precedes the
    // manual resize and opening the second window / floating pane is settled.
    thread::sleep(SETTLE);
    assert_eq!(
        server.display(visible.raw(), "#{pane_width}"),
        INITIAL_COLS.to_string(),
        "pre-drag visible width drifted: {}",
        evidence(),
    );
    assert!(
        read_room_width_target(&runtime).is_some_and(|file| !file.pinned),
        "room width file must stay unpinned before manual resize: {}",
        evidence(),
    );

    // Resize the tiled sidebar (never the floating pane) and stay quiet.
    let resized_at = Instant::now();
    server.tmux(&[
        "resize-pane",
        "-t",
        visible.raw(),
        "-x",
        &DRAGGED_COLS.to_string(),
    ]);
    wait_for_tmux_pane_width(
        &server,
        &visible,
        u64::from(DRAGGED_COLS),
        Duration::from_secs(5),
        "visible sidebar reflects resize-pane",
        evidence,
    );

    let pinned = wait_for_room_width_target(
        &runtime,
        QUIET_PIN_BUDGET.saturating_sub(resized_at.elapsed()),
        |file| file.pinned,
        "manual tmux resize pins sidebar-width.json within quiet pin budget",
        evidence,
    );
    let pin_elapsed = resized_at.elapsed();
    assert!(
        pin_elapsed < QUIET_PIN_BUDGET,
        "manual tmux resize took {pin_elapsed:?} to pin (must beat EVENT_PANE_TTL): {}",
        evidence(),
    );
    let expected_share = WidthPermille::from_cols(
        NonZeroU16::new(DRAGGED_COLS).expect("nonzero dragged cols"),
        NonZeroU16::new(VIEW_COLS).expect("nonzero view cols"),
    );
    assert_eq!(
        pinned,
        RoomWidthTargetFile {
            permille: expected_share,
            pinned: true,
        },
        "sidebar-width.json must pin the dragged share: {}",
        evidence(),
    );

    wait_for_tmux_pane_width(
        &server,
        &hidden,
        u64::from(DRAGGED_COLS),
        Duration::from_secs(10),
        "hidden window sidebar follows manual resize",
        evidence,
    );
    assert!(
        resized_at.elapsed() < Duration::from_secs(15),
        "manual tmux resize took {:?} to adopt and spread: {}",
        resized_at.elapsed(),
        evidence(),
    );

    thread::sleep(SETTLE);
    assert_eq!(
        server.display(visible.raw(), "#{pane_width}"),
        DRAGGED_COLS.to_string(),
        "visible sidebar snapped back after settling: {}",
        evidence(),
    );
    assert_eq!(
        server.display(hidden.raw(), "#{pane_width}"),
        DRAGGED_COLS.to_string(),
        "hidden sidebar drifted after settling: {}",
        evidence(),
    );
    assert_eq!(
        read_room_width_target(&runtime),
        Some(pinned),
        "room width pin drifted after settling",
    );
    if let Some(floating) = &floating_id {
        assert!(
            list_session_panes(&server, session)
                .iter()
                .any(|pane| pane.pane_id == *floating && pane.is_floating),
            "floating pane {floating} disappeared during sidebar resize",
        );
    }

    let events = read_diag_events(&state, session);
    let intents = mouse_adopt_intents(&events);
    assert!(
        intents.iter().any(|&(own_cols, target_cols, verdict)| {
            own_cols == DRAGGED_COLS
                && target_cols == Some(DRAGGED_COLS)
                && verdict == SidebarWidthIntentVerdict::Accepted
        }),
        "expected accepted mouse-adopt intent for {DRAGGED_COLS}: {intents:?}",
    );
}

#[test]
fn sidebar_reload_keeps_mouse_capture_alive() {
    require_tmux!();
    let env = Env::new();
    env.record(&env.project_root);
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let session = "mouse-reload";
    let binary_dir = TempDir::new().expect("binary tempdir");
    let binary = binary_dir.path().join("rimz");
    std::fs::copy(env.rimz_bin(), &binary).expect("copy rimz binary");

    server
        .backend
        .ensure_session(&session_opts(
            session,
            env.workspace_id.clone(),
            &env.project_root,
            &env.project_root,
            Some((120, 40)),
        ))
        .expect("ensure_session");
    for (name, value) in [
        ("RIMZ_HOME", env.rimz_home()),
        ("XDG_STATE_HOME", env.state_root()),
        ("XDG_RUNTIME_DIR", env.runtime_root.clone()),
        ("XDG_CONFIG_HOME", env.config_root()),
        ("HOME", env.home_root.clone()),
        ("RIMZ_BIN", binary.clone()),
    ] {
        server.tmux(&[
            "set-environment",
            "-t",
            session,
            name,
            value.to_str().expect("utf8 test path"),
        ]);
    }
    let opts = SidebarPaneOptions {
        runtime: env.runtime_paths(),
        workspace_id: env.workspace_id.clone(),
        project_root: env.project_root.clone(),
        cwd: env.project_root.clone(),
        ..sidebar_opts(server._tempdir.path(), session, binary.clone(), Some(120))
    };
    server
        .backend
        .open_sidebar(&opts, &[])
        .expect("open sidebar");
    let pane = wait_for_sidebar_pane(&server, session, None);
    wait_for_mouse_capture(&server, &pane);
    assert_click_wheel_tracking_only(&server, &pane);
    let heartbeat = wait_for_sidebar_heartbeat(&env);
    let startup_seen = std::fs::metadata(&heartbeat)
        .expect("stat initial sidebar heartbeat")
        .modified()
        .expect("heartbeat mtime");
    // Let the startup maintenance heartbeat land before taking the baseline.
    // The old worker then cannot publish another heartbeat during the reload,
    // so a newer timestamp confirms that the replacement worker is live.
    let initial_seen = wait_for_heartbeat_after(&heartbeat, startup_seen);

    let replacement = binary.with_extension("new");
    std::fs::copy(&binary, &replacement).expect("stage replacement binary");
    let mut staged = std::fs::OpenOptions::new()
        .append(true)
        .open(&replacement)
        .expect("open replacement binary");
    std::io::Write::write_all(&mut staged, &[0]).expect("change replacement bytes");
    drop(staged);
    std::fs::rename(&replacement, &binary).expect("install replacement binary");

    server.tmux(&["send-keys", "-t", pane.raw(), "R"]);
    let deadline = Instant::now() + Duration::from_secs(10);
    let handoff_started = Instant::now();
    loop {
        let mouse = server.display(pane.raw(), "#{mouse_any_flag}");
        if mouse != "1" {
            let panes = list_session_panes(&server, session);
            let current_heartbeat =
                rimz::wakeup::heartbeat::SidebarHeartbeat::read_from(&heartbeat).ok();
            panic!(
                "mouse capture dropped {:?} into reload; panes={panes:?}; heartbeat={current_heartbeat:?}",
                handoff_started.elapsed(),
            );
        }
        if std::fs::metadata(&heartbeat)
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| modified > initial_seen)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "reloaded sidebar did not publish a fresh heartbeat",
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_click_wheel_tracking_only(&server, &pane);
}

fn wait_for_mouse_capture(server: &TmuxServer, pane: &PaneId) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if server.display(pane.raw(), "#{mouse_any_flag}") == "1" {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "sidebar did not enable mouse capture",
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn assert_click_wheel_tracking_only(server: &TmuxServer, pane: &PaneId) {
    assert_eq!(server.display(pane.raw(), "#{mouse_standard_flag}"), "1");
    assert_eq!(server.display(pane.raw(), "#{mouse_sgr_flag}"), "1");
    assert_eq!(
        server.display(pane.raw(), "#{mouse_all_flag}"),
        "0",
        "all-motion tracking re-churns the outer terminal",
    );
    assert_eq!(server.display(pane.raw(), "#{mouse_button_flag}"), "0");
}

fn wait_for_sidebar_heartbeat(env: &Env) -> PathBuf {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(entries) = std::fs::read_dir(env.heartbeat_dir())
            && let Some(path) = entries
                .flatten()
                .map(|entry| entry.path())
                .find(|path| rimz::wakeup::heartbeat::SidebarHeartbeat::is_heartbeat_file(path))
        {
            return path;
        }
        assert!(
            Instant::now() < deadline,
            "sidebar did not publish its initial heartbeat",
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_heartbeat_after(path: &Path, prior: std::time::SystemTime) -> std::time::SystemTime {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(modified) = std::fs::metadata(path).and_then(|metadata| metadata.modified())
            && modified > prior
        {
            return modified;
        }
        assert!(
            Instant::now() < deadline,
            "sidebar heartbeat did not advance",
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn sidebar_width_sample_is_exact_two_columns() {
    require_tmux!();
    let session = "width-step";
    let server = TmuxServer::new();
    ensure_rimz_session(&server, session, Some((120, 40)));
    let (_stub_dir, stub) = sidebar_command_stub();
    server
        .backend
        .open_sidebar(
            &sidebar_opts(server._tempdir.path(), session, stub, Some(120)),
            &[],
        )
        .expect("open sidebar");
    let pane = wait_for_sidebar_pane(&server, session, None);
    let mut geometry = rimz::mux::tmux::WidthMemo::new(TmuxBackend::with_socket(&server.socket));
    let step = geometry
        .step(session, &pane, rimz::mux::tmux::WidthRequest::Fresh(0))
        .expect("read sidebar step");
    assert_eq!(step.cols, 2);
    assert!(step.exact);
}

#[test]
fn sidebar_widths_converge_per_window_and_refresh_future_births() {
    require_tmux!();
    let server = TmuxServer::new();
    ensure_rimz_session(&server, "verdict", Some((120, 50)));
    let (_stub_dir, stub) = sidebar_command_stub();
    let opts = sidebar_opts(server._tempdir.path(), "verdict", stub, Some(120));
    server
        .backend
        .open_sidebar(&opts, &[])
        .expect("open_sidebar");
    // The terminal "grows": windows born from now on adopt 340 columns. The
    // existing hook option still carries the 120-column birth target until a
    // width convergence observes the new live view.
    server.tmux(&["set-option", "-t", "verdict", "default-size", "340x50"]);
    server.tmux(&["new-window", "-t", "verdict"]);
    assert_eq!(
        server.display("verdict:1", "#{window_width}"),
        "340",
        "the new window adopts the grown geometry",
    );
    assert_eq!(
        left_pane_width(&server, "verdict:1"),
        Some(30),
        "the pre-convergence hook still carries the 30-column launch target",
    );
    let pane = left_pane_id(&server, "verdict:1").expect("left pane id");
    server
        .backend
        .nudge_sidebar_width("verdict", &pane, 30, 72)
        .expect("nudge live width");
    assert_eq!(left_pane_width(&server, "verdict:1"), Some(72));
    server
        .backend
        .record_sidebar_width_default("verdict", 72)
        .expect("record future width");
    server.tmux(&["new-window", "-t", "verdict"]);
    assert_eq!(
        left_pane_width(&server, "verdict:2"),
        Some(72),
        "the refreshed hook births the next wide window at the live cap",
    );

    for window in 0..=2 {
        let target = format!("verdict:{window}");
        let pane = left_pane_id(&server, &target).expect("left pane id");
        let current = left_pane_width(&server, &target).expect("left pane width") as u16;
        server
            .backend
            .nudge_sidebar_width("verdict", &pane, current, 55)
            .expect("nudge override width");
        assert_eq!(left_pane_width(&server, &target), Some(55));
    }
    server
        .backend
        .record_sidebar_width_default("verdict", 55)
        .expect("record override width");
    server.tmux(&["new-window", "-t", "verdict"]);
    assert_eq!(
        left_pane_width(&server, "verdict:3"),
        Some(55),
        "future windows inherit the refreshed absolute override",
    );
    let _client = AttachedTmuxClient::attach(&server.socket, "verdict", 340, 50);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !server.client_widths("verdict").contains(&340) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        server.client_widths("verdict").contains(&340),
        "the wide client must register before per-window reconcile",
    );
    server.tmux(&["resize-window", "-t", "verdict:0", "-x", "120", "-y", "50"]);
    assert_eq!(server.display("verdict:0", "#{window_width}"), "120");
    for window in 1..=3 {
        assert_eq!(
            server.display(&format!("verdict:{window}"), "#{window_width}"),
            "340",
            "the fixture must retain a wide view for window {window}",
        );
    }

    let mut reload_opts = opts;
    reload_opts.target = rimz::mux::SidebarTarget {
        share: rimz::mux::WidthPermille::from_cols(
            std::num::NonZeroU16::new(55).expect("nonzero test width"),
            std::num::NonZeroU16::new(340).expect("nonzero test view"),
        ),
        pinned: true,
        ..reload_opts.target
    };
    let liveness = rimz::mux::SidebarLiveness {
        claimed_panes: (0..=3)
            .map(|window| {
                left_pane_id(&server, &format!("verdict:{window}")).expect("left sidebar pane")
            })
            .collect(),
        ..Default::default()
    };
    server
        .backend
        .reconcile_sidebars(&reload_opts, &liveness, rimz::mux::ReconcileScope::Full)
        .expect("reconcile_sidebars");
    assert_eq!(
        left_pane_width(&server, "verdict:0"),
        Some(24),
        "the pinned share floors at the minimum on the original 120-column window",
    );
    for window in 1..=3 {
        assert_eq!(
            left_pane_width(&server, &format!("verdict:{window}")),
            Some(55),
            "the pinned share renders independently on 340-column window {window}",
        );
    }
}

#[test]
fn sidebar_birth_and_first_attach_preserve_work_shell_contract() {
    require_tmux!();
    let session = "rimz-pristine-birth";
    let server = TmuxServer::new();
    ensure_rimz_session(&server, session, Some((100, 30)));
    let (_stub_dir, stub) = sidebar_command_stub();
    let mut opts = sidebar_opts(server._tempdir.path(), session, stub, Some(100));
    opts.pristine_birth = true;
    let sidebar_cols = u64::from(opts.target.cols(Some(100)).get());
    let birth_shell_cols = 100 - sidebar_cols - 1;
    server
        .backend
        .open_sidebar(&opts, &[])
        .expect("open_sidebar");
    server.wait_for_pane_command(session, "rimz-sidebar");
    let panes = list_session_panes(&server, session);
    assert_eq!(
        panes.len(),
        2,
        "birth leaves sidebar and work shell: {panes:?}"
    );
    let sidebar = panes
        .iter()
        .find(|pane| pane.command.as_deref() == Some("rimz-sidebar"))
        .expect("sidebar pane");
    let work = panes
        .iter()
        .find(|pane| pane.pane_id != sidebar.pane_id)
        .expect("work pane");
    let geoms = server.wait_for_panes(session, 2);
    let sidebar_geom = geoms
        .iter()
        .find(|pane| pane.id == sidebar.pane_id.raw())
        .expect("sidebar geometry");
    let work_geom = geoms
        .iter()
        .find(|pane| pane.id == work.pane_id.raw())
        .expect("work geometry");
    assert_eq!(sidebar_geom.left, 0, "sidebar is leftmost: {geoms:?}");
    assert_eq!(
        sidebar_geom.width, sidebar_cols,
        "sidebar keeps the birth verdict width: {geoms:?}",
    );
    assert_eq!(
        work_geom.left,
        sidebar_cols + 1,
        "work shell starts right of the sidebar border: {geoms:?}",
    );
    assert_eq!(
        work_geom.width, birth_shell_cols,
        "work shell is born at the detached width: {geoms:?}",
    );
    assert_eq!(
        server.display(session, "#{pane_id}"),
        work.pane_id.raw(),
        "session focus lands on the work shell",
    );
    let work_id = work.pane_id.raw().to_owned();
    let birth_pid = server.display(&work_id, "#{pane_pid}");
    let _watch = rimz::mux::tmux::PresenceWatch::attach(&server.socket, session)
        .expect("attach control watch");
    server.wait_for_control_client(session);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(
        server.display(&work_id, "#{pane_pid}"),
        birth_pid,
        "control client must leave first-human-attach cleanup armed",
    );
    let _client = AttachedTmuxClient::attach(&server.socket, session, 120, 30);
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.display(&work_id, "#{pane_pid}") == birth_pid && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert_ne!(
        server.display(&work_id, "#{pane_pid}"),
        birth_pid,
        "first human attach respawns the birth work shell",
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let (sidebar_geom, work_geom, final_width) = loop {
        let attached = server.wait_for_panes(session, 2);
        let sidebar = attached
            .iter()
            .find(|pane| pane.id == sidebar.pane_id.raw())
            .expect("attached sidebar geometry");
        let work = attached
            .iter()
            .find(|pane| pane.id == work_id)
            .expect("attached work geometry");
        let width = server
            .display(session, "#{window_width}")
            .parse::<u64>()
            .expect("window width");
        if sidebar.width + work.width + 1 == width || Instant::now() >= deadline {
            break (sidebar.clone(), work.clone(), width);
        }
        thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(sidebar_geom.left, 0);
    assert_eq!(work_geom.left, sidebar_geom.width + 1);
    assert_eq!(sidebar_geom.width + work_geom.width + 1, final_width);
    assert_eq!(server.display(session, "#{pane_id}"), work_id);
}

#[test]
fn new_window_hook_sidebar_is_chrome_before_title() {
    require_tmux!();
    let session = "rimz-hook-before-title";
    let server = TmuxServer::new();
    ensure_rimz_session(&server, session, Some((100, 30)));
    let (_stub_dir, stub) = delayed_sidebar_title_command_stub();
    let opts = sidebar_opts(server._tempdir.path(), session, stub, Some(100));
    server
        .backend
        .open_sidebar(&opts, &[])
        .expect("open_sidebar");
    server.tmux(&["new-window", "-d", "-t", session, "-n", "plain"]);
    let target = format!("{session}:plain");
    let window = server.display(&target, "#{window_id}");
    let panes = wait_for_hook_docked_window_panes(&server, session, &window);
    let sidebar = panes
        .iter()
        .find(|pane| pane.command.as_deref() == Some("rimz-sidebar"))
        .expect("hook-born sidebar is chrome");
    assert_ne!(
        server.display(sidebar.pane_id.raw(), "#{pane_title}"),
        "rimz-sidebar"
    );
    assert_ne!(sidebar.title.as_deref(), Some("rimz-sidebar"));
}

#[test]
fn after_new_window_hook_launches_sidebar_from_path_with_spaces_and_quotes() {
    require_tmux!();
    let session = "rimz-hook-quoted-bin";
    let server = TmuxServer::new();
    ensure_rimz_session(&server, session, Some((100, 30)));
    let stub_dir = TempDir::new().expect("stub dir");
    let marker = stub_dir.path().join("invoked");
    let nested = stub_dir.path().join("dir space'q\"d$x#h");
    std::fs::create_dir_all(&nested).expect("nested stub dir");
    let stub = nested.join("my'rimz");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\nprintf '%s|%s|%s\\n' \"$0\" \"$1\" \"$2\" >> '{}'\nsleep 600\n",
            marker.display()
        ),
    )
    .expect("write stub");
    chmod_executable(&stub);
    let opts = sidebar_opts(server._tempdir.path(), session, stub.clone(), Some(100));
    server
        .backend
        .open_sidebar(&opts, &[])
        .expect("open_sidebar");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    std::fs::remove_file(&marker).expect("clear birth marker");

    server.tmux(&["new-window", "-d", "-t", session, "-n", "quoted"]);
    let target = format!("{session}:quoted");
    let window = server.display(&target, "#{window_id}");
    let panes = wait_for_hook_docked_window_panes(&server, session, &window);
    assert!(
        panes
            .iter()
            .any(|pane| pane.command.as_deref() == Some("rimz-sidebar")),
        "hook-born sidebar should be recognized from pane_start_command: {panes:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let recorded = loop {
        if let Ok(content) = std::fs::read_to_string(&marker)
            && !content.is_empty()
        {
            break content;
        }
        assert!(
            Instant::now() < deadline,
            "quoted hook sidebar binary never ran"
        );
        thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(recorded, format!("{}|sidebar|serve\n", stub.display()));
}

#[test]
fn new_window_hook_respawns_plain_shell_at_final_width_only() {
    require_tmux!();
    let session = "rimz-hook-plain-shell";
    let server = TmuxServer::new();
    ensure_rimz_session(&server, session, Some((100, 30)));
    let (_stub_dir, stub) = sidebar_command_stub();
    let opts = sidebar_opts(server._tempdir.path(), session, stub, Some(100));
    let sidebar_cols = u64::from(opts.target.cols(Some(100)).get());
    server
        .backend
        .open_sidebar(&opts, &[])
        .expect("open_sidebar");
    server.wait_for_pane_command(session, "rimz-sidebar");
    server.tmux(&["new-window", "-d", "-t", session, "-n", "plain"]);
    let plain_target = format!("{session}:plain");
    let plain_window = server.display(&plain_target, "#{window_id}");
    let plain_width = server
        .display(&plain_target, "#{window_width}")
        .parse::<u64>()
        .expect("plain window width");
    let plain_geoms = server.wait_for_panes(&plain_target, 2);
    let plain_panes = wait_for_hook_docked_window_panes(&server, session, &plain_window);
    assert_eq!(
        plain_panes.len(),
        2,
        "plain window should hold sidebar and work shell: {plain_panes:?}",
    );
    let plain_sidebar = plain_panes
        .iter()
        .find(|pane| pane.command.as_deref() == Some("rimz-sidebar"))
        .expect("plain sidebar pane");
    let plain_work = plain_panes
        .iter()
        .find(|pane| pane.pane_id != plain_sidebar.pane_id)
        .expect("plain work pane");
    let plain_sidebar_geom = plain_geoms
        .iter()
        .find(|pane| pane.id == plain_sidebar.pane_id.raw())
        .expect("plain sidebar geometry");
    let plain_work_geom = plain_geoms
        .iter()
        .find(|pane| pane.id == plain_work.pane_id.raw())
        .expect("plain work geometry");
    assert_eq!(plain_sidebar_geom.left, 0, "sidebar is leftmost");
    assert_eq!(
        plain_sidebar_geom.width, sidebar_cols,
        "sidebar keeps the hook's birth width",
    );
    assert_eq!(
        plain_work_geom.left,
        sidebar_cols + 1,
        "work shell starts right of the sidebar border",
    );
    assert_eq!(
        plain_work_geom.width,
        plain_width - sidebar_cols - 1,
        "plain work shell is born at final width",
    );
    assert_eq!(
        server.display(&plain_target, "#{pane_id}"),
        plain_work.pane_id.raw(),
        "plain window focus lands on the work shell",
    );
    assert_eq!(
        server.display(plain_work.pane_id.raw(), "#{pane_start_command}"),
        rimz::proc::user_shell_program(),
        "empty-start-command tabs are respawned as the user's shell",
    );
    let explicit_command = "cat";
    server.tmux(&[
        "new-window",
        "-d",
        "-t",
        session,
        "-n",
        "explicit",
        explicit_command,
    ]);
    let explicit_target = format!("{session}:explicit");
    let explicit_window = server.display(&explicit_target, "#{window_id}");
    let explicit_width = server
        .display(&explicit_target, "#{window_width}")
        .parse::<u64>()
        .expect("explicit window width");
    let explicit_geoms = server.wait_for_panes(&explicit_target, 2);
    let explicit_panes = wait_for_hook_docked_window_panes(&server, session, &explicit_window);
    assert_eq!(
        explicit_panes.len(),
        2,
        "explicit-command window should hold sidebar and work pane: {explicit_panes:?}",
    );
    let explicit_sidebar = explicit_panes
        .iter()
        .find(|pane| pane.command.as_deref() == Some("rimz-sidebar"))
        .expect("explicit sidebar pane");
    let explicit_work = explicit_panes
        .iter()
        .find(|pane| pane.pane_id != explicit_sidebar.pane_id)
        .expect("explicit work pane");
    let explicit_sidebar_geom = explicit_geoms
        .iter()
        .find(|pane| pane.id == explicit_sidebar.pane_id.raw())
        .expect("explicit sidebar geometry");
    let explicit_work_geom = explicit_geoms
        .iter()
        .find(|pane| pane.id == explicit_work.pane_id.raw())
        .expect("explicit work geometry");
    assert_eq!(explicit_sidebar_geom.left, 0, "sidebar is leftmost");
    assert_eq!(
        explicit_sidebar_geom.width, sidebar_cols,
        "explicit-command sidebar keeps the hook's birth width",
    );
    assert_eq!(
        explicit_work_geom.left,
        sidebar_cols + 1,
        "explicit command starts right of the sidebar border",
    );
    assert_eq!(
        explicit_work_geom.width,
        explicit_width - sidebar_cols - 1,
        "explicit-command work pane keeps final width",
    );
    assert_eq!(
        server.display(explicit_work.pane_id.raw(), "#{pane_start_command}"),
        explicit_command,
        "explicit-command tabs keep their original process",
    );
}

#[test]
fn stale_heartbeat_launch_adds_only_where_a_tmux_window_has_no_sidebar() {
    require_tmux!();
    let server = TmuxServer::new();
    server.ensure_with_shell("rimz-stale");
    server.tmux(&["new-window", "-d", "-t", "rimz-stale:"]);
    let workspace = TempDir::new().expect("workspace");
    let workspace_id = WorkspaceId::from_project_root(workspace.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), workspace.path()).expect("runtime");
    runtime.ensure_dirs().expect("runtime dirs");
    assert!(!rimz::sidebar::fresh_sidebar_present(&runtime));
    let (_stub_dir, stub) = sidebar_command_stub();
    let opts = SidebarPaneOptions {
        runtime: runtime.clone(),
        workspace_id: workspace_id.clone(),
        project_root: workspace.path().to_path_buf(),
        cwd: workspace.path().to_path_buf(),
        ..sidebar_opts(server._tempdir.path(), "rimz-stale", stub, Some(80))
    };
    assert!(!opts.pristine_birth, "the session already exists");
    let sidebars_per_window = || {
        let panes = server
            .backend
            .list_panes(PaneListOptions {
                session_name: Some("rimz-stale".to_owned()),
                ..Default::default()
            })
            .expect("list_panes")
            .panes;
        let mut windows = std::collections::BTreeMap::new();
        for pane in &panes {
            let count = windows.entry(pane.view_id.clone()).or_insert(0);
            if pane.is_rimz_sidebar() {
                *count += 1;
            }
        }
        (windows.into_values().collect::<Vec<_>>(), panes.len())
    };

    assert_eq!(
        launch_sidebar_if_needed(&server.backend, &runtime, &opts, &[]),
        SidebarLaunchOutcome::Opened,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let (sidebars, pane_count) = loop {
        let observed = sidebars_per_window();
        if observed.0 == [1, 1] || std::time::Instant::now() >= deadline {
            break observed;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(sidebars, [1, 1], "each sidebar-less window gains one");

    // No heartbeat is fresh, as when one aged out during birth's work.
    assert!(!rimz::sidebar::fresh_sidebar_present(&runtime));
    assert_eq!(
        launch_sidebar_if_needed(&server.backend, &runtime, &opts, &[]),
        SidebarLaunchOutcome::Unchanged,
    );
    assert_eq!(
        sidebars_per_window(),
        (vec![1, 1], pane_count),
        "a window that shows a sidebar never gains a second",
    );
}

#[test]
fn host_closes_a_planted_duplicate_tmux_sidebar_on_its_own() {
    require_tmux!();
    let env = Env::new();
    env.record(&env.project_root);
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let session = "heal-duplicate";
    server
        .backend
        .ensure_session(&session_opts(
            session,
            env.workspace_id.clone(),
            &env.project_root,
            &env.project_root,
            Some((160, 32)),
        ))
        .expect("ensure session");
    for (name, value) in [
        ("RIMZ_HOME", env.rimz_home()),
        ("XDG_STATE_HOME", env.state_root()),
        ("XDG_RUNTIME_DIR", env.runtime_root.clone()),
        ("XDG_CONFIG_HOME", env.config_root()),
        ("HOME", env.home_root.clone()),
        ("RIMZ_BIN", env.rimz_bin().to_path_buf()),
    ] {
        server.tmux(&[
            "set-environment",
            "-t",
            session,
            name,
            value.to_str().expect("utf8 test path"),
        ]);
    }
    let opts = SidebarPaneOptions {
        runtime: env.runtime_paths(),
        workspace_id: env.workspace_id.clone(),
        project_root: env.project_root.clone(),
        cwd: env.project_root.clone(),
        ..sidebar_opts(
            server._tempdir.path(),
            session,
            env.rimz_bin().to_owned(),
            Some(160),
        )
    };
    server
        .backend
        .open_sidebar(&opts, &[])
        .expect("open sidebar");
    let home = wait_for_sidebar_pane(&server, session, None);
    let panes = list_session_panes(&server, session);
    let window = panes
        .iter()
        .find(|pane| pane.pane_id == home)
        .and_then(|pane| pane.view_id.clone())
        .expect("sidebar window");
    let work = panes
        .iter()
        .find(|pane| pane.view_id.as_ref() == Some(&window) && !pane.is_rimz_sidebar())
        .expect("work pane")
        .pane_id
        .clone();
    wait_for_sidebar_heartbeat(&env);

    // A second serve for the same session, as a blind split once left beside a live one.
    let serve = server.display(home.raw(), "#{pane_start_command}");
    server.tmux(&["split-window", "-d", "-h", "-t", work.raw(), &serve]);
    let sidebars = || sidebar_pane_ids(&server, session, Some(window.as_str())).len();
    let deadline = Instant::now() + Duration::from_secs(10);
    while sidebars() < 2 {
        assert!(
            Instant::now() < deadline,
            "the planted sidebar never came up"
        );
        thread::sleep(Duration::from_millis(50));
    }

    let deadline = Instant::now() + Duration::from_secs(30);
    while sidebars() > 1 {
        assert!(
            Instant::now() < deadline,
            "the duplicate sidebar was not closed within 30 s: {:?}",
            list_session_panes(&server, session),
        );
        thread::sleep(Duration::from_millis(100));
    }
    let remaining = list_session_panes(&server, session);
    assert_eq!(sidebars(), 1, "one sidebar remains: {remaining:?}");
    assert!(
        remaining.iter().any(|pane| pane.pane_id == work),
        "the working pane survives: {remaining:?}",
    );

    let state = env.state_path_for(&env.project_root);
    let diag = rimz::diag::DiagSink::under(
        state.root.clone(),
        state.workspace_id.clone(),
        session,
        None,
    );
    let records =
        std::fs::read_to_string(diag.log_path().expect("diagnostic path")).unwrap_or_default();
    let repaired = records
        .lines()
        .filter_map(|line| serde_json::from_str::<rimz::diag::record::DiagEnvelope>(line).ok())
        .any(|record| {
            matches!(
                record.event,
                rimz::diag::record::DiagEvent::SidebarViewRepaired { ref view, ref closed, .. }
                    if *view == window && closed.len() == 1
            )
        });
    assert!(repaired, "the close is recorded: {records}");
}

#[test]
fn fresh_foreign_producer_still_repairs_tmux_session_view() {
    require_tmux!();
    let server = TmuxServer::new();
    server.ensure_with_shell("rimz-foreign");
    server.tmux(&["rename-window", "-t", "rimz-foreign:0", "work"]);
    let workspace = TempDir::new().expect("workspace");
    let workspace_id = WorkspaceId::from_project_root(workspace.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), workspace.path()).expect("runtime");
    runtime.ensure_dirs().expect("runtime dirs");
    let instance_id = SidebarInstanceId::new();
    let heartbeat = rimz::wakeup::heartbeat::SidebarHeartbeat::new(
        workspace_id.clone(),
        instance_id.clone(),
        MuxName::Zellij,
        "prior-zellij",
        runtime.sock_dir.join("foreign.sock"),
        Some(PaneId::from_parts(MuxName::Zellij, "terminal_7")),
    );
    std::fs::write(
        runtime.sidebar_heartbeat_path(&instance_id),
        serde_json::to_vec(&heartbeat).expect("serialize foreign heartbeat"),
    )
    .expect("foreign heartbeat");
    assert!(rimz::sidebar::fresh_sidebar_present(&runtime));
    assert!(
        !server.has_after_new_window_hook("rimz-foreign"),
        "fixture starts with no session hook"
    );
    let (_stub_dir, stub) = sidebar_command_stub();
    let opts = SidebarPaneOptions {
        runtime: runtime.clone(),
        workspace_id: workspace_id.clone(),
        project_root: workspace.path().to_path_buf(),
        cwd: workspace.path().to_path_buf(),
        ..sidebar_opts(server._tempdir.path(), "rimz-foreign", stub, Some(80))
    };
    let outcome = launch_sidebar_if_needed(&server.backend, &runtime, &opts, &[]);
    assert_eq!(outcome, SidebarLaunchOutcome::SkippedFresh);
    server.wait_for_pane_command("rimz-foreign", "rimz-sidebar");
    assert!(
        server.has_after_new_window_hook("rimz-foreign"),
        "skipping producer launch should still install the tmux hook"
    );
    let panes = server
        .backend
        .list_panes(PaneListOptions {
            session_name: Some("rimz-foreign".to_owned()),
            ..Default::default()
        })
        .expect("list_panes")
        .panes;
    assert_eq!(
        panes
            .iter()
            .filter(|pane| pane.command.as_deref() == Some("rimz-sidebar"))
            .count(),
        1,
        "the working window should gain exactly one sidebar: {panes:?}",
    );
    assert!(
        panes.iter().any(|pane| {
            pane.view_name.as_deref() == Some("work")
                && pane.command.as_deref() == Some("rimz-sidebar")
        }),
        "the sidebar should be in the working window: {panes:?}",
    );
    server.tmux(&["set-hook", "-u", "-t", "rimz-foreign", "after-new-window"]);
    assert_eq!(
        launch_sidebar_if_needed(&server.backend, &runtime, &opts, &[]),
        SidebarLaunchOutcome::SkippedFresh,
    );
    server.tmux(&["new-window", "-t", "rimz-foreign"]);
    let window = server.display("rimz-foreign", "#{window_id}");
    let repaired = wait_for_hook_docked_window_panes(&server, "rimz-foreign", &window);
    assert_eq!(
        repaired
            .iter()
            .filter(|pane| pane.command.as_deref() == Some("rimz-sidebar"))
            .count(),
        1,
        "repaired hook docks one sidebar in the next window: {repaired:?}",
    );
}

/// The width of the left (`pane_left == 0`) pane in `target`, polling until
/// the window holds a second, hook-docked pane or the budget elapses.
fn left_pane_width(server: &TmuxServer, target: &str) -> Option<u64> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let stdout = server.stdout(&[
            "list-panes",
            "-t",
            target,
            "-F",
            "#{pane_left}:#{pane_width}",
        ]);
        let panes: Vec<&str> = stdout.lines().filter(|line| !line.is_empty()).collect();
        if panes.len() >= 2
            && let Some(width) = panes.iter().find_map(|line| {
                let (left, width) = line.split_once(':')?;
                (left == "0").then(|| width.parse().ok()).flatten()
            })
        {
            return Some(width);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn left_pane_id(server: &TmuxServer, target: &str) -> Option<rimz::ids::PaneId> {
    let stdout = server.stdout(&["list-panes", "-t", target, "-F", "#{pane_left}:#{pane_id}"]);
    stdout.lines().find_map(|line| {
        let (left, id) = line.split_once(':')?;
        (left == "0").then(|| rimz::ids::PaneId::from_parts(rimz::MuxName::Tmux, id))
    })
}

#[test]
fn open_sidebar_seeds_resume_windows_idempotently() {
    require_tmux!();
    let server = TmuxServer::new();
    server.ensure_with_shell("rimz-resume");
    let (_stub_dir, stub) = sidebar_command_stub();
    let work = TempDir::new().expect("resume cwd");
    let sidebar = SidebarPaneOptions {
        // Marker shells stand in for the agent CLIs (`claude`/`codex` aren't on
        // a CI PATH). A two-column layout: reborn rows must not swallow the
        // column beside them, which is what splitting rows first did.
        resume_tabs: vec![super::super::identity_marker_tab(
            work.path(),
            "feature",
            &[2, 1],
        )],
        ..sidebar_opts(server._tempdir.path(), "rimz-resume", stub, Some(80))
    };
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("open_sidebar");
    assert!(
        server
            .window_names("rimz-resume")
            .iter()
            .any(|name| name == "#feature"),
        "expected a resumed channel window, got {:?}",
        server.window_names("rimz-resume"),
    );
    // Born `sidebar | agents…`: the hook-docked sidebar beside the agent panes.
    let agent_panes = server
        .backend
        .list_panes(rimz::mux::PaneListOptions {
            session_name: Some("rimz-resume".to_owned()),
            ..Default::default()
        })
        .expect("list panes")
        .panes
        .into_iter()
        .filter(|pane| pane.view_name.as_deref() == Some("#feature"))
        .count();
    assert_eq!(
        agent_panes, 4,
        "resumed window should be born sidebar | agents"
    );
    // Every reborn pane starts under the tab's pane identity pin.
    super::super::assert_identity_markers(&sidebar.resume_tabs[0], "feature");
    let panes = server.wait_for_panes("rimz-resume:#feature", 4);
    assert_eq!(
        server.display("rimz-resume:#feature", "#{@rimz_tab_base}"),
        "#feature"
    );
    let founders = server.display("rimz-resume:#feature", "#{@rimz_tab_founders}");
    assert_eq!(
        founders
            .split_whitespace()
            .collect::<std::collections::BTreeSet<_>>(),
        panes
            .iter()
            .filter(|pane| pane.left > 0)
            .map(|pane| pane.id.as_str())
            .collect::<std::collections::BTreeSet<_>>()
    );
    // Two full-height work columns of even rows, and resume seeding keeps the
    // hook-docked sidebar at its birth width.
    let window_height: u64 = server
        .display("rimz-resume:#feature", "#{window_height}")
        .parse()
        .expect("window height");
    assert_grid(
        &panes,
        window_height,
        u64::from(
            sidebar
                .target
                .cols(sidebar.detected_view_size.map(|(cols, _)| cols))
                .get(),
        ),
        &[2, 1],
    );
    // A re-run finds the window already present and seeds nothing new.
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("second open_sidebar");
    let resumed = server
        .window_names("rimz-resume")
        .into_iter()
        .filter(|name| name == "#feature")
        .count();
    assert_eq!(
        resumed, 1,
        "resume seeding is idempotent on the window name"
    );
}

/// Resume confirmation reads the session's windows: a planned tab is open only
/// when its own window holds its panes beside the hook-docked sidebar, and
/// same-named tabs confirm all-or-nothing per name group.
#[test]
fn confirm_resume_tabs_reports_each_planned_window() {
    use rimz::mux::ResumeTabUnconfirmed;

    require_tmux!();
    let server = TmuxServer::new();
    server.ensure_with_shell("rimz-confirm");
    let (_stub_dir, stub) = sidebar_command_stub();
    let work = TempDir::new().expect("resume cwd");
    let coders: Vec<_> = (0..4)
        .map(|index| {
            super::super::one_pane_resume_tab(work.path(), "coder", &format!("coder-{index}"))
        })
        .collect();
    let seeded = super::super::identity_marker_tab(work.path(), "seeded", &[2]);
    let mut planned = coders.clone();
    planned.push(seeded.clone());
    let sidebar = SidebarPaneOptions {
        resume_tabs: planned.clone(),
        ..sidebar_opts(server._tempdir.path(), "rimz-confirm", stub, Some(80))
    };
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("open_sidebar");
    let panes = server.wait_for_panes("rimz-confirm:#seeded", 3);

    // Every one of the four same-named windows opened with its own sidebar,
    // work pane, and window owner metadata, and focus landed on the first tab.
    let coder_windows: Vec<String> = server
        .stdout(&[
            "list-windows",
            "-t",
            "rimz-confirm",
            "-F",
            "#{window_id}|#{window_name}",
        ])
        .lines()
        .filter_map(|line| {
            let (id, name) = line.split_once('|')?;
            (name == "coder").then(|| id.to_owned())
        })
        .collect();
    assert_eq!(
        coder_windows.len(),
        4,
        "expected four same-named coder windows, got {:?}",
        server.window_names("rimz-confirm"),
    );
    let mut observed_titles = BTreeSet::new();
    let mut first_coder_window = None;
    for window_id in &coder_windows {
        let window_panes = server.wait_for_panes(window_id, 2);
        let work_panes: Vec<_> = window_panes
            .iter()
            .filter(|pane| pane.left > 0)
            .map(|pane| pane.id.as_str())
            .collect();
        assert_eq!(
            work_panes.len(),
            1,
            "each flat coder window should hold one work pane beside the sidebar: {window_panes:?}",
        );
        let work_pane = work_panes[0];
        let title = server.display(work_pane, "#{@rimz_title}");
        if title == "coder-0" {
            first_coder_window = Some(window_id.clone());
        }
        observed_titles.insert(title);
        assert_eq!(
            server.display(window_id, "#{@rimz_tab_base}"),
            "coder",
            "window {window_id} base owner",
        );
        assert_eq!(
            server
                .display(window_id, "#{@rimz_tab_founders}")
                .split_whitespace()
                .collect::<Vec<_>>(),
            vec![work_pane],
            "window {window_id} founder list",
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
    assert_eq!(
        Some(server.display("rimz-confirm", "#{window_id}")),
        first_coder_window,
        "birth must focus the first planned resume window",
    );
    assert_eq!(
        server.backend.confirm_resume_tabs("rimz-confirm", &planned),
        vec![Ok(()); planned.len()],
        "every seeded namesake and multi-pane window confirms",
    );
    // Replaying the same multi-namesake plan opens no extra windows.
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("replay open_sidebar");
    assert_eq!(
        server
            .window_names("rimz-confirm")
            .into_iter()
            .filter(|name| name == "coder")
            .count(),
        4,
        "replaying a four-namesake plan must open no duplicate windows",
    );

    let mut five_coders = coders;
    five_coders.push(super::super::one_pane_resume_tab(
        work.path(),
        "coder",
        "coder-4",
    ));
    assert_eq!(
        server
            .backend
            .confirm_resume_tabs("rimz-confirm", &five_coders),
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
    let wider = super::super::identity_marker_tab(work.path(), "seeded", &[3]);
    assert_eq!(
        server
            .backend
            .confirm_resume_tabs("rimz-confirm", &[seeded.clone(), absent, seeded.clone()]),
        [
            Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                opened: 1,
                planned: 2
            }),
            Err(ResumeTabUnconfirmed::Absent),
            // One live window cannot confirm a two-plan name group.
            Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                opened: 1,
                planned: 2
            }),
        ]
    );
    assert_eq!(
        server.backend.confirm_resume_tabs("rimz-confirm", &[wider]),
        [Err(ResumeTabUnconfirmed::ShortOfPanes {
            found: 2,
            planned: 3
        })]
    );
    assert!(matches!(
        server
            .backend
            .confirm_resume_tabs("rimz-no-such-session", std::slice::from_ref(&seeded))[..],
        [Err(ResumeTabUnconfirmed::Unlisted(_))]
    ));

    // A user's `remain-on-exit` keeps the pane of an agent that exited at once.
    let exited = &panes.iter().max_by_key(|pane| pane.left).expect("pane").id;
    server.tmux(&["set-option", "-p", "-t", exited, "remain-on-exit", "on"]);
    server.tmux(&["respawn-pane", "-k", "-t", exited, "true"]);
    let deadline = Instant::now() + Duration::from_secs(3);
    while server.display(exited, "#{pane_dead}") != "1" {
        assert!(Instant::now() < deadline, "pane must stay dead");
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        server
            .backend
            .confirm_resume_tabs("rimz-confirm", &[seeded]),
        [Err(ResumeTabUnconfirmed::ShortOfPanes {
            found: 1,
            planned: 2
        })]
    );
}

#[test]
fn pristine_birth_seeds_and_confirms_a_resume_tab_matching_the_shell_window_name() {
    use rimz::mux::ResumeTabUnconfirmed;

    require_tmux!();
    let server = TmuxServer::new();
    let session = "rimz-shell-collide";
    let workspace_id = rimz::ids::WorkspaceId::from_project_root(server._tempdir.path());
    server
        .backend
        .ensure_session(&session_opts(
            session,
            workspace_id,
            server._tempdir.path(),
            server._tempdir.path(),
            Some((120, 32)),
        ))
        .expect("ensure_session");
    let initial_windows = server.window_names(session);
    assert_eq!(
        initial_windows.len(),
        1,
        "pristine birth starts with one window: {initial_windows:?}"
    );
    let shell_name = initial_windows[0].clone();
    assert_eq!(
        server.display(session, "#{@rimz_tab_base}"),
        "",
        "pristine birth shell window must be unowned"
    );

    let (_stub_dir, stub) = sidebar_command_stub();
    let work = TempDir::new().expect("resume cwd");
    let planned = vec![super::super::one_pane_resume_tab(
        work.path(),
        &shell_name,
        "agent-0",
    )];

    // Before seeding, the unowned birth shell window must not confirm a resume
    // tab that shares its automatic name.
    let pre_seed_confirm = server.backend.confirm_resume_tabs(session, &planned);

    let sidebar = SidebarPaneOptions {
        pristine_birth: true,
        resume_tabs: planned.clone(),
        ..sidebar_opts(server._tempdir.path(), session, stub, Some(120))
    };
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("open_sidebar pristine birth");

    let windows_after_seed = server.stdout(&[
        "list-windows",
        "-t",
        session,
        "-F",
        "#{window_id}|#{@rimz_tab_base}|#{window_name}",
    ]);
    let owned_shell_windows: Vec<String> = windows_after_seed
        .lines()
        .filter_map(|line| {
            let mut cols = line.splitn(3, '|');
            let id = cols.next()?;
            let base = cols.next()?;
            let name = cols.next()?;
            (!base.is_empty() && name == shell_name).then(|| id.to_owned())
        })
        .collect();
    assert_eq!(
        (pre_seed_confirm, owned_shell_windows.len()),
        (vec![Err(ResumeTabUnconfirmed::Absent)], 1),
        "unowned birth window `{shell_name}` must neither confirm before seeding nor suppress seeding a RimZ-owned window; windows: {windows_after_seed:?}",
    );
    let seeded_window = &owned_shell_windows[0];
    let seeded_panes = server.wait_for_panes(seeded_window, 2);
    let work_pane = seeded_panes
        .iter()
        .find(|pane| pane.left > 0)
        .expect("seeded work pane");
    assert_eq!(
        server.display(&work_pane.id, "#{@rimz_title}"),
        "agent-0",
        "seeded window must host the resumed agent pane",
    );
    assert_eq!(
        server.backend.confirm_resume_tabs(session, &planned),
        [Ok(())],
        "seeded RimZ-owned `{shell_name}` window must confirm",
    );

    // Confirming two tabs of that name must not count the unowned birth shell window.
    let two_planned = vec![
        planned[0].clone(),
        super::super::one_pane_resume_tab(work.path(), &shell_name, "agent-1"),
    ];
    assert_eq!(
        server.backend.confirm_resume_tabs(session, &two_planned),
        [
            Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                opened: 1,
                planned: 2
            }),
            Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                opened: 1,
                planned: 2
            }),
        ],
        "unowned birth window `{shell_name}` must not count as a second resumed window",
    );

    // Replaying the same plan counts the RimZ-owned window and opens no duplicate.
    server
        .backend
        .open_sidebar(&sidebar, &[])
        .expect("replay open_sidebar");
    let after_replay = server
        .stdout(&[
            "list-windows",
            "-t",
            session,
            "-F",
            "#{window_id}|#{@rimz_tab_base}|#{window_name}",
        ])
        .lines()
        .filter(|line| {
            let mut cols = line.splitn(3, '|');
            let _ = cols.next();
            let base = cols.next().unwrap_or_default();
            let name = cols.next().unwrap_or_default();
            !base.is_empty() && name == shell_name
        })
        .count();
    assert_eq!(
        after_replay, 1,
        "replaying open_sidebar must not open a duplicate `{shell_name}` window"
    );
}

/// Under the default fixture environment a room behaves as on a host with no
/// codex installed, even with a `codex` first on `PATH`: the account pass
/// starts no codex process and the daemon view opens no broker pane. The
/// `claude` witness is the positive control that the pass ran in a pane that
/// sees this `PATH`, and the accounts cache is published only after every
/// provider probe has returned.
#[test]
fn fixture_room_starts_no_codex_process_and_no_broker_pane() {
    require_tmux!();

    let env = Env::new();
    env.record(&env.project_root);
    let witness_log = env.home_root.join("witness.log");
    let witness_bin = env.home_root.join("witness-bin");
    for program in ["codex", "claude"] {
        crate::common::write_path_shim(
            &witness_bin,
            program,
            &format!(
                "printf '%s %s\\n' {program} \"$*\" >> \"{}\"\nexit 1",
                witness_log.display()
            ),
        );
    }
    let path = crate::common::path_with_front(&witness_bin);
    let rimz = |args: &[&str]| {
        env.rimz()
            .env("PATH", &path)
            .args(args)
            .assert_success_within_timeout("rimz loop");
    };
    let board = env.project_root.join(".rimz/team/blackboard.md");
    std::fs::create_dir_all(board.parent().unwrap()).unwrap();
    std::fs::write(&board, "Stage: Review\n").expect("write board");
    rimz(&[
        "loop",
        "add",
        "ready",
        "--when",
        "team.stage=Done",
        "--",
        "true",
    ]);
    rimz(&["loop", "tick"]);
    std::fs::write(&board, "Stage: Done\n").expect("flip board");
    rimz(&["loop", "tick"]);

    let accounts = env.runtime_paths().shared_accounts_path();
    let witnessed = || std::fs::read_to_string(&witness_log).unwrap_or_default();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !(accounts.exists() && witnessed().contains("claude auth status")) {
        assert!(
            Instant::now() < deadline,
            "the room never finished an account pass; witness log: {:?}",
            witnessed()
        );
        thread::sleep(Duration::from_millis(25));
    }

    let witnessed = witnessed();
    assert!(
        !witnessed.lines().any(|line| line.starts_with("codex ")),
        "the room executed codex: {witnessed:?}"
    );
    let tmux = TmuxServer::in_runtime_root(&env.runtime_root);
    let panes = tmux.stdout(&["list-panes", "-a", "-F", "#{pane_start_command}"]);
    let windows = tmux.stdout(&["list-windows", "-a", "-F", "#{window_name}"]);
    assert!(
        windows
            .lines()
            .any(|name| name == rimz::pane::DASHBOARD_VIEW_NAME),
        "no dashboard view: {windows}"
    );
    assert!(
        !windows
            .lines()
            .any(|name| name == rimz::pane::DAEMONS_VIEW_NAME),
        "no daemon is scheduled, so rimzd must not open: {windows}"
    );
    assert!(
        panes.contains("daemon content"),
        "no dashboard content pane: {panes}"
    );
    assert!(!panes.contains("app-server"), "broker pane opened: {panes}");
}
