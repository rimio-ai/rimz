use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rimz::RuntimePaths;
use rimz::ids::{MuxName, PaneId};
use rimz::mux::zellij::pane_topology::{
    ZellijPaneId, read_pane_topology_cache, write_pane_topology_cache,
};
use rimz::mux::{MuxBackend, PopupRequest};

use super::support::*;
use crate::backend::popup_mouse::{
    PopupChildGuard, PopupClient, check_palette_popup_mouse, focused_pane, live_palette_pids,
    open_card_panes, popup_box, popup_text, seed_popup_cards, selected_row, send_sgr_left,
    wait_popup, wait_popup_hidden, wait_single_palette_pid,
};
use crate::backend::shared_view::wait_frame;
use crate::common::{CommandTimeoutExt, Env, ZellijNamespace};

const PALETTE_TITLE: &str = "rimz palette";

impl PopupClient for AttachedClient {
    fn screen(&self) -> String {
        AttachedClient::screen(self)
    }

    fn send(&mut self, bytes: &[u8]) {
        AttachedClient::send(self, bytes);
    }
}

/// The plain layout has no tab or status bar, so a 300x90 client views a
/// 300x90 tab: 60% and 50% would open 180x45, so the 160x40 ceiling binds on
/// both axes and the job's terminal is that size less the border. This also
/// pins that the Zellij CI runs reads an integer `--width` as cells. Zellij can
/// start the job before it sizes the pty, so the job samples until it is sized.
#[test]
fn palette_popup_opens_at_the_ceiling_on_a_large_client() {
    require_zellij!();
    let room = LiveZellijSession::new("popup-size");
    let cwd = tempfile::TempDir::new().expect("cwd");
    room.create_plain_background(cwd.path(), "600");
    let mut client = AttachedClient::attach(&room, 300, 90);
    // A CLI action follows the last client to type, so this one must type.
    client.send_line("popup size probe");
    let size_file = cwd.path().join("popup-size");
    room.backend()
        .open_popup(&PopupRequest {
            session_name: room.name().to_owned(),
            program: "sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                format!(
                    "while :; do stty size >> '{}'; sleep 0.1; done",
                    size_file.display()
                ),
            ],
            cwd: cwd.path().to_path_buf(),
            ..Default::default()
        })
        .expect("open popup");
    let sized = |text: &String| text.lines().find(|line| *line != "0 0").map(str::to_owned);
    let samples = poll_until(
        Duration::from_secs(15),
        || std::fs::read_to_string(&size_file).map_err(|err| err.to_string()),
        |text| sized(text).is_some(),
        "popup job's sized terminal",
    );
    assert_eq!(
        sized(&samples).as_deref(),
        Some("38 158"),
        "stty prints rows then columns: {samples:?}"
    );
}

#[test]
fn palette_popup_handles_mouse_press_wheel_right_click_and_double_click() {
    require_zellij!();
    let env = Env::new();
    let session = env.resolve_workspace(&env.project_root).session_name;
    let room = LiveZellijSession::from_namespace(ZellijNamespace::new(), &session);
    let command = || {
        let mut command = env.rimz_in_zellij(room.namespace());
        command.args(["--mux", "zellij"]);
        command
    };
    command()
        .args(["start", "--no-attach"])
        .assert_success_within_timeout("start popup mouse room");
    let mut client = AttachedClient::attach_with_lineage(&room, "0123456789abcdef", 180, 50);
    wait_for_human_client_count(room.backend(), &session, 1);
    client.send_line("true");
    let runtime =
        rimz::RuntimePaths::for_state_under(&env.state_path_for(&env.project_root), room.path());
    wait_frame(
        &runtime,
        |frame| !frame.client_views.is_empty(),
        "attached client",
    );
    let initial_pane = focused_pane(room.backend(), &session);
    let card_panes = open_card_panes(&env, room.backend(), &session, &initial_pane);
    seed_popup_cards(&env, &runtime, &session, &card_panes, &command);
    client.send_line("true");
    command()
        .args([
            "palette",
            "--popup",
            "--mode",
            "cards",
            "--session-name",
            &session,
        ])
        .assert_success_within_timeout("open zellij palette popup");
    let mut popup_child = PopupChildGuard(None);
    check_palette_popup_mouse(
        room.backend(),
        &session,
        &card_panes,
        &mut popup_child,
        &mut client,
    );
}

fn start_rimz_popup_room(
    fresh_home: bool,
) -> (Env, String, LiveZellijSession, RuntimePaths, AttachedClient) {
    let env = Env::new();
    std::fs::create_dir_all(env.rimz_home()).expect("rimz home dir");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[room]\nstyle = \"rimz\"\n",
    )
    .expect("write rimz room config");
    let session = env.resolve_workspace(&env.project_root).session_name;
    let ns = ZellijNamespace::new();
    if fresh_home {
        let _ = std::fs::remove_file(ns.path().join(".config/zellij/config.kdl"));
    }
    let room = LiveZellijSession::from_namespace(ns, &session);
    env.rimz_in_zellij(room.namespace())
        .args(["--mux", "zellij", "start", "--no-attach"])
        .assert_success_within_timeout("start popup reopen room");
    let mut client = AttachedClient::attach_with_lineage(&room, "0123456789abcdef", 180, 50);
    wait_for_human_client_count(room.backend(), &session, 1);
    let runtime =
        RuntimePaths::for_state_under(&env.state_path_for(&env.project_root), room.path());
    if !fresh_home {
        client.send_line("true");
    }
    wait_frame(
        &runtime,
        |frame| !frame.client_views.is_empty(),
        "attached client",
    );
    poll_until(
        Duration::from_secs(15),
        || Ok(read_pane_topology_cache(&runtime, &session)),
        |cache| cache.as_ref().is_some_and(|c| c.writer.is_some()),
        "presence topology cache writer",
    );
    (env, session, room, runtime, client)
}

fn send_prefix_key(client: &mut AttachedClient, key: &[u8]) {
    client.send(b"\x1bp");
    std::thread::sleep(Duration::from_millis(120));
    client.send(key);
}

fn palette_float_panes(xdg: &Path, session: &str) -> Vec<ListedPane> {
    expect_list_panes(xdg, session)
        .panes
        .into_iter()
        .filter(|pane| {
            pane.is_live_terminal()
                && pane.is_floating
                && pane.title.as_deref() == Some(PALETTE_TITLE)
        })
        .collect()
}

fn wait_single_palette_float(xdg: &Path, session: &str) -> ListedPane {
    let panes = poll_until(
        Duration::from_secs(15),
        || {
            list_panes(xdg, session).map(|snap| {
                snap.panes
                    .into_iter()
                    .filter(|pane| {
                        pane.is_live_terminal()
                            && pane.is_floating
                            && pane.title.as_deref() == Some(PALETTE_TITLE)
                    })
                    .collect::<Vec<_>>()
            })
        },
        |panes| panes.len() == 1,
        "single live palette float",
    );
    panes.into_iter().next().expect("single palette float")
}

#[track_caller]
fn wait_focused_pane(
    backend: &dyn MuxBackend,
    session: &str,
    pred: impl Fn(&PaneId) -> bool,
    label: &str,
) -> PaneId {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let current = focused_pane(backend, session);
        if pred(&current) {
            return current;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label}; current focus: {current}"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
}

#[track_caller]
fn wait_topology_float_presence(
    runtime: &RuntimePaths,
    session: &str,
    pane_id: u64,
    present: bool,
    label: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let found = read_pane_topology_cache(runtime, session).is_some_and(|cache| {
            cache.panes.iter().any(|pane| {
                !pane.is_plugin
                    && !pane.is_suppressed
                    && !pane.is_held
                    && !pane.exited
                    && pane.is_floating
                    && pane.id == pane_id
            })
        });
        if found == present {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label} (pane_id={pane_id}, present={present})"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn tiled_outside_cell(xdg: &Path, session: &str, screen: &str) -> (usize, usize) {
    let snap = expect_list_panes(xdg, session);
    let pal = snap
        .panes
        .iter()
        .find(|pane| {
            pane.is_live_terminal()
                && pane.is_floating
                && pane.title.as_deref() == Some(PALETTE_TITLE)
        })
        .expect("palette float listed");
    let floats: Vec<&ListedPane> = snap
        .panes
        .iter()
        .filter(|pane| pane.tab_id == pal.tab_id && pane.is_floating && !pane.exited)
        .collect();
    let popup = popup_box(screen);
    let tiled: Vec<&ListedPane> = snap
        .panes
        .iter()
        .filter(|pane| {
            pane.tab_id == pal.tab_id
                && pane.is_live_terminal()
                && !pane.is_floating
                && !pane.is_sidebar()
        })
        .collect();
    for pane in tiled {
        let x_start = (pane.pane_x + 2) as usize;
        let x_end = (pane.pane_x + pane.pane_columns).saturating_sub(2) as usize;
        let y_start = (pane.pane_y + 2) as usize;
        let y_end = (pane.pane_y + pane.pane_rows).saturating_sub(2) as usize;
        for y in (y_start..=y_end).step_by(2) {
            for x in (x_start..=x_end).rev().step_by(4) {
                let inside_float = floats.iter().any(|f| {
                    let fx0 = f.pane_x.saturating_sub(1) as usize;
                    let fy0 = f.pane_y.saturating_sub(1) as usize;
                    let fx1 = (f.pane_x + f.pane_columns + 1) as usize;
                    let fy1 = (f.pane_y + f.pane_rows + 1) as usize;
                    x >= fx0 && x <= fx1 && y >= fy0 && y <= fy1
                });
                let inside_popup = popup.is_some_and(|b| {
                    x >= b.x0.saturating_sub(1)
                        && x <= b.x1 + 1
                        && y >= b.y0.saturating_sub(1)
                        && y <= b.y1 + 1
                });
                if !inside_float && !inside_popup {
                    return (x + 1, y + 1);
                }
            }
        }
    }
    panic!("no tiled cell outside floating panes in tab {}", pal.tab_id);
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn kill_pid(pid: u32) {
    let status = Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .expect("run kill -9");
    assert!(status.success(), "kill -9 {pid} failed: {status}");
}

#[test]
fn palette_popup_reopen_preserves_process_query_and_switches_tabs() {
    require_zellij!();
    let (env, session, room, runtime, mut client) = start_rimz_popup_room(false);
    let command = || {
        let mut command = env.rimz_in_zellij(room.namespace());
        command.args(["--mux", "zellij"]);
        command
    };
    let initial_pane = focused_pane(room.backend(), &session);
    let card_panes = open_card_panes(&env, room.backend(), &session, &initial_pane);
    seed_popup_cards(&env, &runtime, &session, &card_panes, &command);
    client.send_line("true");

    client.send(b"\x1b/");
    let initial_popup = wait_popup(
        &client,
        |popup| {
            popup.contains("[Agents]")
                && popup.contains("@popup-card-0")
                && popup.contains("@popup-card-1")
                && popup.contains("@popup-card-2")
        },
        "Agents key opens palette with seeded cards",
    );
    let pal_pane = wait_single_palette_float(room.path(), &session);
    let pal_pane_id = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", pal_pane.id));
    let pal_pid = wait_single_palette_pid(&session);
    wait_topology_float_presence(
        &runtime,
        &session,
        pal_pane.id,
        true,
        "initial palette cached",
    );

    let query = "popcard";
    assert!(
        !initial_popup.contains(query),
        "typed query {query:?} must not already appear in the initial popup before typing:\n{initial_popup}"
    );
    client.send(query.as_bytes());
    let typed_popup = wait_popup(
        &client,
        |popup| popup.contains("[Agents]") && popup.contains(query),
        "typed query appears in Agents",
    );
    let first_selected = selected_row(&typed_popup)
        .expect("selected row after typing")
        .to_owned();
    client.send(b"\x1b[B");
    let moved_popup = wait_popup(
        &client,
        |popup| selected_row(popup).is_some_and(|row| row != first_selected),
        "Down arrow changes Agents selection",
    );
    let second_selected = selected_row(&moved_popup)
        .expect("moved selected row")
        .to_owned();

    let (ox, oy) = tiled_outside_cell(room.path(), &session, &client.screen());
    send_sgr_left(&mut client, ox, oy);
    wait_popup_hidden(&client, "Check 1: outside click hides Zellij palette float");
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane != pal_pane_id,
        "Check 1: outside click focuses tiled pane",
    );

    client.send(b"\x1b/");
    wait_popup(
        &client,
        |popup| {
            popup.contains("[Agents]")
                && popup.contains(query)
                && selected_row(popup) == Some(second_selected.as_str())
        },
        "Check 1: same key reveals same Agents tab with query and selection intact",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == pal_pane_id,
        "Check 1: palette pane focused on reopen",
    );
    let floats = palette_float_panes(room.path(), &session);
    assert_eq!(floats.len(), 1, "Check 1: expected one palette float");
    assert_eq!(floats[0].id, pal_pane.id, "Check 1: pane id unchanged");
    assert_eq!(
        live_palette_pids(&session),
        vec![pal_pid],
        "Check 1: pid unchanged"
    );

    send_sgr_left(&mut client, ox, oy);
    wait_popup_hidden(
        &client,
        "Check 2: outside click hides palette before Commands key",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane != pal_pane_id,
        "Check 2: tiled pane focused",
    );
    send_prefix_key(&mut client, b"p");
    wait_popup(
        &client,
        |popup| popup.contains("[> Commands]"),
        "Check 2: Commands key reveals live palette on Commands",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == pal_pane_id,
        "Check 2: palette focused on Commands",
    );
    assert_eq!(
        live_palette_pids(&session),
        vec![pal_pid],
        "Check 2: same pid on Commands"
    );
    assert_eq!(palette_float_panes(room.path(), &session).len(), 1);

    client.send(b"\x1b/");
    wait_popup(
        &client,
        |popup| {
            popup.contains("[Agents]")
                && popup.contains(query)
                && selected_row(popup) == Some(second_selected.as_str())
        },
        "Check 2: Agents key returns Agents with typed query and selection intact",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == pal_pane_id,
        "Check 2: palette focused back on Agents",
    );
    assert_eq!(live_palette_pids(&session), vec![pal_pid]);

    send_sgr_left(&mut client, ox, oy);
    wait_popup_hidden(
        &client,
        "Check 3: outside click hides palette before prefix ?",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane != pal_pane_id,
        "Check 3: tiled pane focused",
    );
    send_prefix_key(&mut client, b"?");
    wait_popup(
        &client,
        |popup| popup.contains("[? Keys]"),
        "Check 3: prefix ? reveals live palette on Keys",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == pal_pane_id,
        "Check 3: palette focused on Keys",
    );
    assert_eq!(
        live_palette_pids(&session),
        vec![pal_pid],
        "Check 3: same pid on Keys"
    );
    assert_eq!(palette_float_panes(room.path(), &session).len(), 1);

    client.send(b"reload");
    wait_popup(
        &client,
        |popup| popup.contains("[? Keys]") && popup.contains("reload"),
        "Check 4: Keys query typed",
    );
    send_prefix_key(&mut client, b"?");
    std::thread::sleep(Duration::from_millis(450));
    let after_same_keys =
        popup_text(&client.screen()).expect("Check 4: same Keys key must not hide visible palette");
    assert!(
        after_same_keys.contains("[? Keys]") && after_same_keys.contains("reload"),
        "Check 4: same Keys key must leave visible palette unchanged:\n{after_same_keys}"
    );
    assert_eq!(focused_pane(room.backend(), &session), pal_pane_id);
    assert_eq!(live_palette_pids(&session), vec![pal_pid]);

    client.send(b"\x1b/");
    wait_popup(
        &client,
        |popup| {
            popup.contains("[Agents]")
                && popup.contains(query)
                && selected_row(popup) == Some(second_selected.as_str())
        },
        "Check 4: different key over visible palette switches tab without hiding",
    );
    client.send(b"\x1b/");
    std::thread::sleep(Duration::from_millis(450));
    let after_same_agents = popup_text(&client.screen())
        .expect("Check 4: same Agents key must not hide visible palette");
    assert!(
        after_same_agents.contains("[Agents]")
            && after_same_agents.contains(query)
            && selected_row(&after_same_agents) == Some(second_selected.as_str()),
        "Check 4: same Agents key must leave Agents unchanged:\n{after_same_agents}"
    );
    let final_floats = palette_float_panes(room.path(), &session);
    assert_eq!(final_floats.len(), 1);
    assert_eq!(final_floats[0].id, pal_pane.id);
    assert_eq!(live_palette_pids(&session), vec![pal_pid]);
    assert_eq!(focused_pane(room.backend(), &session), pal_pane_id);
}

#[test]
fn palette_popup_reopen_focuses_over_other_float_and_recovers_stale_matches() {
    require_zellij!();
    let (_env, session, room, runtime, mut client) = start_rimz_popup_room(false);

    client.send(b"\x1b/");
    wait_popup(
        &client,
        |popup| popup.contains("[Agents]"),
        "palette opens for Check 6",
    );
    let pal1 = wait_single_palette_float(room.path(), &session);
    let pal1_id = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", pal1.id));
    let pal1_pid = wait_single_palette_pid(&session);
    wait_topology_float_presence(&runtime, &session, pal1.id, true, "pal1 cached");

    room.namespace()
        .command()
        .args([
            "--session",
            &session,
            "action",
            "new-pane",
            "--floating",
            "--name",
            "other-float",
            "-x",
            "4",
            "-y",
            "2",
            "--width",
            "30",
            "--height",
            "8",
            "--",
            "sleep",
            "600",
        ])
        .assert_success_within_timeout("spawn other-float");
    let other = poll_until(
        Duration::from_secs(15),
        || {
            list_panes(room.path(), &session).map(|snap| {
                snap.panes.into_iter().find(|pane| {
                    pane.is_live_terminal()
                        && pane.is_floating
                        && pane.title.as_deref() == Some("other-float")
                })
            })
        },
        Option::is_some,
        "other-float listed",
    )
    .expect("other-float");
    let other_id = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", other.id));
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == other_id,
        "Check 6: other-float becomes last selectable float",
    );
    wait_topology_float_presence(&runtime, &session, other.id, true, "other-float cached");

    let (ox, oy) = tiled_outside_cell(room.path(), &session, &client.screen());
    send_sgr_left(&mut client, ox, oy);
    wait_popup_hidden(&client, "Check 6: outside click hides both floats");
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane != pal1_id && *pane != other_id,
        "Check 6: outside click focuses tiled pane",
    );

    client.send(b"\x1b/");
    wait_popup(
        &client,
        |popup| popup.contains("[Agents]"),
        "Check 6: Agents key reveals palette",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == pal1_id,
        "Check 6: focus lands on palette, not other-float",
    );
    client.send(b"focusprobe");
    wait_popup(
        &client,
        |popup| popup.contains("focusprobe"),
        "Check 6: keyboard input lands in palette query rather than other-float",
    );
    assert_eq!(live_palette_pids(&session), vec![pal1_pid]);
    assert_eq!(palette_float_panes(room.path(), &session).len(), 1);

    let mut stale_with_other = read_pane_topology_cache(&runtime, &session)
        .expect("topology cache with palette and other-float");
    assert!(
        stale_with_other
            .panes
            .iter()
            .any(|p| p.id == pal1.id && p.is_floating)
            && stale_with_other
                .panes
                .iter()
                .any(|p| p.id == other.id && p.is_floating),
        "Check 7: snapshot must hold both palette and other-float"
    );

    send_sgr_left(&mut client, ox, oy);
    wait_popup_hidden(&client, "Check 7: outside click hides floating layer");
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane != pal1_id && *pane != other_id,
        "Check 7: tiled pane focused before killing palette",
    );
    kill_pid(pal1_pid);
    poll_until(
        Duration::from_secs(15),
        || Ok(palette_float_panes(room.path(), &session).len()),
        |count| *count == 0,
        "Check 7: killed palette absent from list-panes",
    );
    wait_topology_float_presence(
        &runtime,
        &session,
        pal1.id,
        false,
        "Check 7: plugin cleared dead pal1",
    );
    assert!(
        expect_list_panes(room.path(), &session)
            .panes
            .iter()
            .any(|pane| pane.id == other.id && pane.is_live_terminal() && pane.is_floating),
        "Check 7: other-float must still be alive on tab"
    );
    if let Some(latest) = read_pane_topology_cache(&runtime, &session)
        && latest.writer.is_some()
    {
        stale_with_other.writer = latest.writer;
    }
    stale_with_other.produced_at_ms = now_ms();
    write_pane_topology_cache(&runtime, &stale_with_other).expect("stage stale cache for Check 7");

    client.send(b"\x1b/");
    wait_popup(
        &client,
        |popup| popup.contains("[Agents]") && !popup.contains("focusprobe"),
        "Check 7: stale cached match with other-float opens a fresh palette",
    );
    let pal2 = wait_single_palette_float(room.path(), &session);
    let pal2_id = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", pal2.id));
    let pal2_pid = wait_single_palette_pid(&session);
    assert_ne!(pal2.id, pal1.id, "Check 7: new palette pane id");
    assert_ne!(pal2_pid, pal1_pid, "Check 7: new palette pid");
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == pal2_id,
        "Check 7: new palette focused",
    );
    wait_topology_float_presence(&runtime, &session, pal2.id, true, "pal2 cached");

    room.namespace()
        .command()
        .args([
            "--session",
            &session,
            "action",
            "close-pane",
            "--pane-id",
            &format!("terminal_{}", other.id),
        ])
        .assert_success_within_timeout("close other-float before Check 5");
    wait_topology_float_presence(
        &runtime,
        &session,
        other.id,
        false,
        "other-float removed from cache",
    );
    let mut stale_solo =
        read_pane_topology_cache(&runtime, &session).expect("solo palette cache for Check 5");
    assert!(
        stale_solo
            .panes
            .iter()
            .any(|p| p.id == pal2.id && p.is_floating)
            && !stale_solo.panes.iter().any(|p| p.id == other.id),
        "Check 5: snapshot must contain only killed palette"
    );

    kill_pid(pal2_pid);
    wait_popup_hidden(&client, "Check 5: killed palette disappears");
    poll_until(
        Duration::from_secs(15),
        || Ok(palette_float_panes(room.path(), &session).len()),
        |count| *count == 0,
        "Check 5: killed palette absent from list-panes",
    );
    wait_topology_float_presence(
        &runtime,
        &session,
        pal2.id,
        false,
        "Check 5: plugin cleared dead pal2",
    );
    if let Some(latest) = read_pane_topology_cache(&runtime, &session)
        && latest.writer.is_some()
    {
        stale_solo.writer = latest.writer;
    }
    stale_solo.produced_at_ms = now_ms();
    write_pane_topology_cache(&runtime, &stale_solo).expect("stage stale cache for Check 5");

    client.send(b"\x1b/");
    wait_popup(
        &client,
        |popup| popup.contains("[Agents]"),
        "Check 5: stale cached match opens a new palette",
    );
    let pal3 = wait_single_palette_float(room.path(), &session);
    let pal3_id = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", pal3.id));
    let pal3_pid = wait_single_palette_pid(&session);
    assert_ne!(pal3.id, pal2.id, "Check 5: new palette pane id");
    assert_ne!(pal3_pid, pal2_pid, "Check 5: new palette pid");
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == pal3_id,
        "Check 5: new palette focused",
    );
}

#[test]
fn palette_popup_fresh_home_prefix_question_ignores_plugin_opener() {
    require_zellij!();
    let (_env, session, room, runtime, mut client) = start_rimz_popup_room(true);

    let plugin_pane_id = wait_focused_pane(
        room.backend(),
        &session,
        |pane| matches!(ZellijPaneId::try_from(pane), Ok(ZellijPaneId::Plugin(_))),
        "fresh Zellij home focuses built-in plugin pane on first attach",
    );

    send_prefix_key(&mut client, b"?");
    wait_popup(
        &client,
        |popup| popup.contains("[? Keys]"),
        "fresh home prefix ? opens Keys palette",
    );
    let pal = wait_single_palette_float(room.path(), &session);
    let pal_id = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", pal.id));
    let pal_pid = wait_single_palette_pid(&session);
    let argv: Vec<String> = rimz::proc::argv(pal_pid)
        .expect("palette child argv")
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert!(
        !argv
            .iter()
            .any(|arg| arg == "--from-pane" || arg.contains("plugin_")),
        "palette child must not inherit Zellij plugin pane {plugin_pane_id} as opener: {argv:?}"
    );

    client.send(b"card.close");
    wait_popup(
        &client,
        |popup| {
            popup.contains("sidebar close")
                && !popup.contains("--from-pane")
                && !popup.contains("plugin_")
        },
        "Keys footer for card.close omits --from-pane when popup child has no opener",
    );
    wait_topology_float_presence(
        &runtime,
        &session,
        pal.id,
        true,
        "fresh-home palette cached",
    );

    room.namespace()
        .command()
        .args([
            "--session",
            &session,
            "action",
            "focus-pane-id",
            plugin_pane_id.raw(),
        ])
        .assert_success_within_timeout("focus plugin pane before plugin-source reopen");
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == plugin_pane_id,
        "plugin pane regained focus",
    );

    client.send(b"\x1b/");
    wait_popup(
        &client,
        |popup| popup.contains("[Agents]"),
        "Agents key from plugin pane reveals and switches live palette to Agents",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == pal_id,
        "requester-scoped focus moves from plugin pane to palette",
    );
    assert_eq!(live_palette_pids(&session), vec![pal_pid]);
    assert_eq!(palette_float_panes(room.path(), &session).len(), 1);
}

fn palette_socket_names(runtime: &RuntimePaths) -> Vec<String> {
    std::fs::read_dir(&runtime.sock_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("palette") && name.ends_with(".sock"))
        .collect()
}

fn focus_pane_action(room: &LiveZellijSession, session: &str, pane: &PaneId, label: &str) {
    if focused_pane(room.backend(), session) != *pane {
        room.backend()
            .focus_pane(pane, Some(session))
            .unwrap_or_else(|err| panic!("{label}: {err:?}"));
    }
    wait_focused_pane(room.backend(), session, |current| current == pane, label);
}

#[test]
fn palette_popup_sidebar_keys_reveal_hidden_palette_with_and_without_card() {
    require_zellij!();
    let (env, session, room, runtime, mut client) = start_rimz_popup_room(false);
    let command = || {
        let mut command = env.rimz_in_zellij(room.namespace());
        command.args(["--mux", "zellij"]);
        command
    };
    let initial_pane = focused_pane(room.backend(), &session);
    let sidebar = expect_list_panes(room.path(), &session)
        .panes
        .into_iter()
        .find(|pane| pane.is_live_terminal() && pane.is_sidebar())
        .expect("live sidebar pane");
    let sidebar_id = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", sidebar.id));

    client.send(b"\x1b/");
    wait_popup(
        &client,
        |popup| popup.contains("[Agents]"),
        "Agents key opens palette",
    );
    let pal = wait_single_palette_float(room.path(), &session);
    let pal_id = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", pal.id));
    let pal_pid = wait_single_palette_pid(&session);
    wait_topology_float_presence(&runtime, &session, pal.id, true, "palette cached");

    let (ox, oy) = tiled_outside_cell(room.path(), &session, &client.screen());
    send_sgr_left(&mut client, ox, oy);
    wait_popup_hidden(
        &client,
        "outside click hides palette before no-card sidebar key",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane != pal_id,
        "tiled pane focused",
    );

    focus_pane_action(&room, &session, &sidebar_id, "focus sidebar without cards");
    client.send(b"o");
    wait_popup(
        &client,
        |popup| popup.contains("[+ New]"),
        "sidebar o without selected card reveals hidden palette on New",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == pal_id,
        "sidebar o focuses live palette",
    );
    assert_eq!(live_palette_pids(&session), vec![pal_pid]);
    assert_eq!(palette_float_panes(room.path(), &session).len(), 1);

    let (ox, oy) = tiled_outside_cell(room.path(), &session, &client.screen());
    send_sgr_left(&mut client, ox, oy);
    wait_popup_hidden(&client, "outside click hides palette before seeding cards");
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane != pal_id,
        "tiled pane focused before card split",
    );
    let card_panes = open_card_panes(&env, room.backend(), &session, &initial_pane);
    seed_popup_cards(&env, &runtime, &session, &card_panes, &command);
    poll_until(
        Duration::from_secs(15),
        || Ok(client.screen()),
        |screen| screen.contains("popup-card-0"),
        "sidebar renders seeded cards",
    );

    focus_pane_action(&room, &session, &sidebar_id, "focus sidebar with cards");
    client.send(b"j");
    std::thread::sleep(Duration::from_millis(150));
    client.send(b":");
    wait_popup(
        &client,
        |popup| popup.contains("[> Commands]"),
        "sidebar : with selected card reveals hidden palette on Commands",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == pal_id,
        "sidebar : focuses live palette",
    );
    assert_eq!(live_palette_pids(&session), vec![pal_pid]);
    assert_eq!(palette_float_panes(room.path(), &session).len(), 1);

    let (ox, oy) = tiled_outside_cell(room.path(), &session, &client.screen());
    send_sgr_left(&mut client, ox, oy);
    wait_popup_hidden(
        &client,
        "outside click hides palette before sidebar repeat key",
    );
    focus_pane_action(&room, &session, &sidebar_id, "focus sidebar for repeat key");
    client.send(b".");
    wait_popup(
        &client,
        |popup| popup.contains("[> Commands]"),
        "sidebar . reveals hidden palette without repeating or switching tab",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == pal_id,
        "sidebar . focuses live palette",
    );
    assert_eq!(live_palette_pids(&session), vec![pal_pid]);
    assert_eq!(palette_float_panes(room.path(), &session).len(), 1);
}

fn floating_popup_text(screen: &str) -> Option<String> {
    let lines: Vec<Vec<char>> = screen.lines().map(|line| line.chars().collect()).collect();
    let (y0, x0, x1) = lines.iter().enumerate().find_map(|(y, chars)| {
        let line = screen.lines().nth(y)?;
        if !line.contains("┌ rimz palette") {
            return None;
        }
        let x0 = chars.iter().position(|&c| c == '┌')?;
        let x1 = chars.iter().rposition(|&c| c == '┐')?;
        (x1 > x0 + 10).then_some((y, x0, x1))
    })?;
    let y1 = (y0 + 1..lines.len())
        .find(|&y| lines[y].get(x0) == Some(&'└') && lines[y].get(x1) == Some(&'┘'))?;
    let mut out = String::new();
    for chars in &lines[y0 + 1..y1] {
        let end = x1.min(chars.len());
        if x0 + 1 < end {
            for &ch in &chars[x0 + 1..end] {
                out.push(ch);
            }
        }
        out.push('\n');
    }
    Some(out)
}

#[track_caller]
fn wait_floating_popup(
    client: &AttachedClient,
    pred: impl Fn(&str) -> bool,
    label: &str,
) -> String {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let screen = client.screen();
        if let Some(text) = floating_popup_text(&screen)
            && pred(&text)
        {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label}\nfloating popup:\n{}\nfull screen:\n{screen}",
            floating_popup_text(&screen).unwrap_or_else(|| "<none>".to_owned())
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[track_caller]
fn wait_floating_popup_hidden(client: &AttachedClient, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let screen = client.screen();
        if floating_popup_text(&screen).is_none() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label}\nfull screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn palette_popup_reopen_switches_float_without_touching_in_terminal_palette() {
    use rimz::mux::{SplitDirection, SplitPaneOptions, SplitPlacement, SplitTarget};

    require_zellij!();
    let (env, session, room, runtime, mut client) = start_rimz_popup_room(false);
    let initial_pane = focused_pane(room.backend(), &session);
    let idle_pane = room
        .backend()
        .split_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: session.clone(),
                pane_id: initial_pane.clone(),
            },
            cwd: Some(env.project_root.to_string_lossy().into_owned()),
            placement: SplitPlacement::Directional(SplitDirection::Down),
            focus: false,
            ..Default::default()
        })
        .expect("split idle shell pane")
        .expect("idle shell pane id");
    focus_pane_action(
        &room,
        &session,
        &initial_pane,
        "focus pane for in-terminal palette",
    );

    client.send_line(&format!(
        "{} palette --mode keys --session-name {session} --mux zellij",
        env.rimz_bin().display()
    ));
    poll_until(
        Duration::from_secs(15),
        || Ok(client.screen()),
        |screen| screen.contains("[? Keys]"),
        "in-terminal palette renders Keys tab in tiled pane",
    );
    let in_term_pid = wait_single_palette_pid(&session);
    assert!(
        palette_socket_names(&runtime).is_empty(),
        "in-terminal palette must not bind a tab-select socket: {:?}",
        palette_socket_names(&runtime)
    );

    focus_pane_action(&room, &session, &idle_pane, "focus idle shell pane");
    client.send(b"\x1b/");
    wait_floating_popup(
        &client,
        |popup| popup.contains("[Agents]"),
        "Agents key opens floating palette over in-terminal palette",
    );
    let pal = wait_single_palette_float(room.path(), &session);
    let pal_id = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", pal.id));
    let mut pids = poll_until(
        Duration::from_secs(15),
        || Ok(live_palette_pids(&session)),
        |pids| pids.len() == 2 && pids.contains(&in_term_pid),
        "in-terminal and floating palette processes both running",
    );
    pids.sort_unstable();
    wait_topology_float_presence(&runtime, &session, pal.id, true, "float palette cached");
    let float_sock = runtime.palette_socket_path(&pal_id);
    assert!(
        float_sock.exists(),
        "floating popup child must bind its per-pane socket at {}",
        float_sock.display()
    );

    let snap = expect_list_panes(room.path(), &session);
    let Ok(ZellijPaneId::Terminal(idle_raw_id)) = ZellijPaneId::try_from(&idle_pane) else {
        panic!("expected Zellij terminal pane id, got {idle_pane}");
    };
    let idle_listed = snap
        .panes
        .iter()
        .find(|pane| pane.is_live_terminal() && !pane.is_floating && pane.id == idle_raw_id)
        .expect("idle shell listed");
    let click_x = (idle_listed.pane_x + idle_listed.pane_columns.saturating_sub(2)) as usize + 1;
    let click_y = (idle_listed.pane_y + idle_listed.pane_rows.saturating_sub(2)) as usize + 1;
    send_sgr_left(&mut client, click_x, click_y);
    wait_floating_popup_hidden(
        &client,
        "outside click on idle shell hides floating palette",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == idle_pane,
        "idle shell focused",
    );

    send_prefix_key(&mut client, b"p");
    wait_floating_popup(
        &client,
        |popup| popup.contains("[> Commands]"),
        "prefix p reveals and switches floating palette to Commands",
    );
    wait_focused_pane(
        room.backend(),
        &session,
        |pane| *pane == pal_id,
        "floating palette focused on Commands",
    );
    let mut pids_after = live_palette_pids(&session);
    pids_after.sort_unstable();
    assert_eq!(pids_after, pids, "same two palette PIDs remain running");
    let floats = palette_float_panes(room.path(), &session);
    assert_eq!(floats.len(), 1);
    assert_eq!(floats[0].id, pal.id);

    client.send(b"\x1b");
    wait_floating_popup(
        &client,
        |popup| popup.contains("esc close"),
        "first Esc enters navigating in floating palette",
    );
    client.send(b"\x1b");
    wait_floating_popup_hidden(&client, "second Esc closes floating palette");
    poll_until(
        Duration::from_secs(15),
        || Ok(live_palette_pids(&session)),
        |remaining| remaining == &vec![in_term_pid],
        "only in-terminal palette remains after closing float",
    );
    assert!(
        !float_sock.exists(),
        "closing float must unlink its per-pane socket"
    );
    let after_close = client.screen();
    assert!(
        after_close.contains("[? Keys]") && !after_close.contains("[> Commands]"),
        "in-terminal palette must stay on Keys and never receive float reopen tab switch:\n{after_close}"
    );
}
