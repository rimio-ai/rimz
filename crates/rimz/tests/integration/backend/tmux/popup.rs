use rimz::mux::PopupRequest;

use super::support::*;
use crate::backend::popup_mouse::{
    PopupChildGuard, PopupClient, check_palette_popup_mouse, focused_pane, live_palette_pids,
    open_card_panes, outside_popup_cell, popup_box, seed_popup_cards, send_sgr_left, wait_popup,
    wait_popup_hidden, wait_single_palette_pid,
};
use crate::backend::shared_view::wait_frame;

impl PopupClient for AttachedTmuxClient {
    fn screen(&self) -> String {
        AttachedTmuxClient::screen(self)
    }

    fn send(&mut self, bytes: &[u8]) {
        AttachedTmuxClient::send(self, bytes);
    }
}

/// A 300x90 client gives a 300x89 window (the status row): 60% and 50% would
/// open 180x44, so the 160x40 ceiling binds on both axes and the job's
/// terminal is that size less the border.
#[test]
fn palette_popup_opens_at_the_ceiling_on_a_large_client() {
    require_tmux!();
    let server = TmuxServer::new();
    let session = "popup-size";
    server.ensure_with_shell(session);
    let _client = AttachedTmuxClient::attach(&server.socket, session, 300, 90);
    let deadline = Instant::now() + Duration::from_secs(10);
    let client = loop {
        let row = server.stdout(&[
            "list-clients",
            "-F",
            "#{client_name} #{client_width} #{window_width}",
        ]);
        if let Some(name) = row.strip_suffix(" 300 300") {
            break name.to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "client never reached 300 columns: {row:?}"
        );
        thread::sleep(Duration::from_millis(25));
    };
    let size_file = server._tempdir.path().join("popup-size");
    server
        .backend
        .open_popup(&PopupRequest {
            session_name: session.to_owned(),
            program: "sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                format!("stty size > '{}'", size_file.display()),
            ],
            cwd: std::env::temp_dir(),
            client: Some(client),
            ..Default::default()
        })
        .expect("open popup");
    let deadline = Instant::now() + Duration::from_secs(10);
    let size = loop {
        let text = std::fs::read_to_string(&size_file).unwrap_or_default();
        if text.ends_with('\n') {
            break text;
        }
        assert!(Instant::now() < deadline, "popup job never wrote its size");
        thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(size.trim(), "38 158", "stty prints rows then columns");
}

#[test]
fn palette_popup_handles_mouse_press_wheel_right_click_and_double_click() {
    require_tmux!();
    let env = Env::new();
    let session = env.resolve_workspace(&env.project_root).session_name;
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let command = || {
        let mut command = env.rimz();
        command.args(["--mux", "tmux"]);
        command
    };
    command()
        .args(["start", "--no-attach"])
        .assert_success_within_timeout("start popup mouse room");
    let mut client = AttachedTmuxClient::attach(&server.socket, &session, 180, 50);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let width = server.stdout(&["list-clients", "-F", "#{client_width}"]);
        if width.lines().any(|line| line.trim() == "180") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "attached tmux client never reached 180 columns: {width:?}"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let runtime =
        RuntimePaths::for_state_under(&env.state_path_for(&env.project_root), &env.runtime_root);
    wait_frame(
        &runtime,
        |frame| !frame.client_views.is_empty(),
        "attached client",
    );
    let initial_pane = focused_pane(&server.backend, &session);
    let card_panes = open_card_panes(&env, &server.backend, &session, &initial_pane);
    seed_popup_cards(&env, &runtime, &session, &card_panes, &command);
    let mut popup_child = PopupChildGuard(Some(
        command()
            .args([
                "palette",
                "--popup",
                "--mode",
                "cards",
                "--session-name",
                &session,
            ])
            .spawn()
            .expect("spawn tmux palette popup"),
    ));
    check_palette_popup_mouse(
        &server.backend,
        &session,
        &card_panes,
        &mut popup_child,
        &mut client,
    );
}

#[test]
fn palette_popup_stays_modal_on_outside_click_and_closes_cleanly() {
    require_tmux!();
    let env = Env::new();
    let session = env.resolve_workspace(&env.project_root).session_name;
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let command = || {
        let mut command = env.rimz();
        command.args(["--mux", "tmux"]);
        command
    };
    command()
        .args(["start", "--no-attach"])
        .assert_success_within_timeout("start tmux modal popup room");
    let mut client = AttachedTmuxClient::attach(&server.socket, &session, 180, 50);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let width = server.stdout(&["list-clients", "-F", "#{client_width}"]);
        if width.lines().any(|line| line.trim() == "180") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "attached tmux client never reached 180 columns: {width:?}"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let runtime =
        RuntimePaths::for_state_under(&env.state_path_for(&env.project_root), &env.runtime_root);
    wait_frame(
        &runtime,
        |frame| !frame.client_views.is_empty(),
        "attached client",
    );
    let mut popup_child = PopupChildGuard(Some(
        command()
            .args([
                "palette",
                "--popup",
                "--mode",
                "cards",
                "--session-name",
                &session,
            ])
            .spawn()
            .expect("spawn tmux palette popup"),
    ));
    wait_popup(
        &client,
        |popup| popup.contains("[Agents]"),
        "tmux modal palette renders Agents",
    );
    let palette_sockets = || -> Vec<String> {
        std::fs::read_dir(&runtime.sock_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("palette") && name.ends_with(".sock"))
            .collect()
    };
    let pal_pid = wait_single_palette_pid(&session);
    assert!(
        palette_sockets().is_empty(),
        "tmux modal popup has no pane id and binds no per-pane palette socket: {:?}",
        palette_sockets()
    );
    assert!(
        popup_child
            .0
            .as_mut()
            .expect("popup child running")
            .try_wait()
            .expect("poll popup child")
            .is_none(),
        "tmux display-popup must still block while open"
    );

    client.send(b"modal");
    wait_popup(
        &client,
        |popup| popup.contains("modal"),
        "typed query appears in tmux modal palette",
    );

    let (ox, oy) = outside_popup_cell(&client.screen(), 180, 50);
    send_sgr_left(&mut client, ox, oy);
    thread::sleep(Duration::from_millis(250));
    assert!(
        popup_box(&client.screen()).is_some(),
        "outside click must leave tmux modal popup in front:\n{}",
        client.screen()
    );
    assert!(
        popup_child
            .0
            .as_mut()
            .expect("popup child still blocking")
            .try_wait()
            .expect("poll popup child after outside click")
            .is_none(),
        "outside click must not return the blocking tmux display-popup"
    );
    client.send(b"x");
    wait_popup(
        &client,
        |popup| popup.contains("modalx"),
        "tmux modal popup keeps keyboard focus after outside click",
    );
    assert_eq!(
        live_palette_pids(&session),
        vec![pal_pid],
        "no second palette popup opened on tmux"
    );

    client.send(b"\x1b");
    wait_popup(
        &client,
        |popup| popup.contains("modalx") && !popup.contains("modalx█"),
        "first Esc exits typing mode",
    );
    client.send(b"\x1b");
    popup_child.wait_success();
    wait_popup_hidden(&client, "Esc closes tmux modal popup");
    assert!(
        palette_sockets().is_empty(),
        "tmux palette leaves no per-pane socket behind on exit: {:?}",
        palette_sockets()
    );
    assert!(
        live_palette_pids(&session).is_empty(),
        "tmux palette child exited cleanly"
    );
}
