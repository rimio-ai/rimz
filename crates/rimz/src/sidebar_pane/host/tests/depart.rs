use super::*;
use crate::ids::PaneId;
use crate::sidebar_pane::CardReply;
use crate::sidebar_pane::app::PAINT_WAIT;
use crate::sidebar_pane::app::fixtures::{agent_snapshot, pane, publish_fold};

const LEAVING: &str = "leaving-card";

/// The slack an upper bound on a reply allows past `PAINT_WAIT`.
const SLACK: Duration = Duration::from_secs(2);

/// A lengthened depart wait bound for cases that must answer without waiting out the bound:
/// wide enough to absorb heavy host load while staying well below `SETTLE`, so a regression
/// that sleeps to the bound fails decisively.
const NO_WAIT_BOUND: Duration = Duration::from_secs(5);

/// The viewed pane's frame clock: the slowest a sidebar paints.
const SOURCE_REFRESH_MS: u16 = 1000;

/// How `departing` builds its room.
#[derive(Default)]
struct Shape {
    /// The hidden pane mirrors (a mirror driver runs).
    mirrors: bool,
    /// `LEAVING` is the room's only card.
    alone: bool,
    /// `LEAVING`'s tab lists a sidebar no client views.
    closing_sidebar: bool,
    /// The agent card `claude` holds a child entry on `zellij:terminal_77`.
    child: bool,
    /// The host's depart wait bound (`PAINT_WAIT` when `None`).
    depart_wait: Option<Duration>,
}

/// A room whose viewed pane and hidden pane both serve a roster holding the card `LEAVING`
/// on `zellij:terminal_8`, beside the agent card `claude` unless `shape.alone`. With
/// `shape.mirrors` the hidden pane has mirrored it.
struct Departing {
    room: Room,
    hidden: Pty,
    hidden_screen: vt100::Parser,
    _visible: Pty,
    _panes: [Pane; 2],
}

fn departing(shape: Shape) -> Departing {
    let Shape {
        mirrors,
        alone,
        closing_sidebar,
        child,
        depart_wait,
    } = shape;
    let mux = MuxName::Zellij;
    let timing = Timing {
        depart_wait: depart_wait.unwrap_or(PAINT_WAIT),
        ..Timing::default()
    };
    let room = Room::with_mux_timing(mux, timing);
    if mirrors {
        room.host.plane.start_mirrors_for_test();
    }
    let visible_id = PaneId::from_parts(mux, "terminal_1");
    let hidden_id = PaneId::from_parts(mux, "terminal_2");
    let mut visible = Pty::open(40, 20);
    let mut hidden = Pty::open(40, 20);
    let attach = |pty, pane_id, refresh_ms| {
        let mut request = hello(&SidebarInstanceId::new());
        request.pane_id = pane_id;
        request.refresh_ms = Some(refresh_ms);
        room.attach_hello(pty, request, room.connect())
    };
    let panes = [
        attach(&visible, visible_id.clone(), SOURCE_REFRESH_MS),
        attach(&hidden, hidden_id.clone(), 100),
    ];
    painted(&mut visible);
    painted(&mut hidden);

    let mut snapshot = agent_snapshot(&workspace());
    snapshot.theme.display.refresh_ms = 100;
    snapshot.own_view = Some(crate::store::snapshot::SidebarOwnView {
        sibling_count: 1,
        working_pane_ids: Vec::new(),
        own_view_is_daemon: false,
    });
    snapshot.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    snapshot.viewed_panes = vec![visible_id.clone()];
    let rows = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    );
    let mut leaving = rows[0].clone();
    leaving.id = LEAVING.into();
    leaving.name = LEAVING.into();
    leaving.pane = Some(pane("terminal_8", "tab_leaving"));
    if alone {
        rows.clear();
    }
    if child {
        let now = snapshot.now;
        let agent = rows[0].as_agent_mut().unwrap();
        agent.sub_agents = vec![
            serde_json::from_value(serde_json::json!({
                "id": "leaving-child", "kind": "claude", "name": "leaving-child",
                "status": "running", "last_activity": now,
            }))
            .unwrap(),
        ];
        agent.sub_agents[0].pane = Some(PaneId::from_parts(mux, "terminal_77"));
    }
    rows.push(leaving);
    let mut frame_panes: Vec<_> = snapshot.rows().filter_map(|row| row.pane.clone()).collect();
    if child {
        frame_panes.push(pane("terminal_77", "tab_leaving"));
    }
    if closing_sidebar {
        let mut sidebar = pane("terminal_30", "tab_leaving");
        sidebar.command = Some("rimz-sidebar".into());
        frame_panes.push(sidebar);
    }
    for (id, tab) in [(&visible_id, "tab_visible"), (&hidden_id, "tab_hidden")] {
        for raw in [id.raw().to_owned(), format!("{}_peer", id.raw())] {
            let mut sidebar = pane(&raw, tab);
            sidebar.command = Some("rimz-sidebar".into());
            frame_panes.push(sidebar);
        }
    }
    let mut frame = crate::sidebar::frame::assemble_frame(frame_panes, 1, "rimz-test");
    frame.presence = Some(crate::store::snapshot::PresenceSample {
        human_clients: 1,
        last_input_ms: None,
        client_input_ms: Default::default(),
        client_views: Vec::new(),
        sampled_at_ms: 1,
    });
    publish_fold(&room.host.plane, snapshot, frame);
    let mut visible_screen = vt100::Parser::new(20.try_into().unwrap(), 40.try_into().unwrap(), 0);
    eventually("the viewed pane draws the leaving card", || {
        visible_screen.process(&visible.drain());
        visible_screen.screen().contents().contains(LEAVING)
    });
    let mut hidden_screen = vt100::Parser::new(20.try_into().unwrap(), 40.try_into().unwrap(), 0);
    if mirrors {
        eventually("the hidden pane mirrors the leaving card", || {
            hidden_screen.process(&hidden.drain());
            hidden_screen.screen().contents().contains(LEAVING)
        });
    }
    Departing {
        room,
        hidden,
        hidden_screen,
        _visible: visible,
        _panes: panes,
    }
}

/// Send a depart for `raw` and time its reply.
fn depart(room: &Room, raw: &str) -> Duration {
    let stream = room.connect();
    stream.set_read_timeout(Some(SETTLE)).unwrap();
    let sent = Instant::now();
    attach::write_line(
        &stream,
        &serde_json::json!({"depart": [PaneId::from_parts(MuxName::Zellij, raw)]}),
    )
    .unwrap();
    let reply = attach::read_line::<CardReply>(&mut BufReader::new(stream)).unwrap();
    let elapsed = sent.elapsed();
    assert_eq!(reply, Some(CardReply::Done));
    elapsed
}

#[test]
fn a_depart_is_answered_once_the_hidden_pane_has_drawn_the_card_gone() {
    let mut room = departing(Shape {
        mirrors: true,
        depart_wait: Some(NO_WAIT_BOUND),
        ..Shape::default()
    });
    let elapsed = depart(&room.room, "terminal_8");
    room.hidden_screen.process(&room.hidden.drain());
    let contents = room.hidden_screen.screen().contents();
    assert!(
        !contents.contains(LEAVING),
        "the reply precedes the hidden frame without the card: {contents}"
    );
    assert!(
        contents.contains("claude"),
        "the hidden pane keeps the other card: {contents}"
    );
    assert!(
        elapsed < NO_WAIT_BOUND,
        "the reply waits for the mirror, not the bound: {elapsed:?}"
    );
}

#[test]
fn a_depart_of_the_only_card_is_answered_once_the_hidden_pane_has_drawn_it_gone() {
    // The stripped roster is an empty stamped frame: only the depart explains it.
    let mut room = departing(Shape {
        mirrors: true,
        alone: true,
        depart_wait: Some(NO_WAIT_BOUND),
        ..Shape::default()
    });
    let elapsed = depart(&room.room, "terminal_8");
    room.hidden_screen.process(&room.hidden.drain());
    let contents = room.hidden_screen.screen().contents();
    assert!(
        !contents.contains(LEAVING),
        "the reply precedes the hidden frame without the only card: {contents}"
    );
    assert!(
        elapsed < NO_WAIT_BOUND,
        "the reply waits for the mirror, not the bound: {elapsed:?}"
    );
}

#[test]
fn a_depart_of_a_tab_no_client_views_is_answered_at_once() {
    // No client lands on another tab when the closing one is not on screen. With no mirror
    // driver a viewed tab's depart waits for the lengthened bound, so a reply before it awaited
    // nothing.
    let undriven = departing(Shape {
        closing_sidebar: true,
        depart_wait: Some(NO_WAIT_BOUND),
        ..Shape::default()
    });
    let elapsed = depart(&undriven.room, "terminal_8");
    assert!(
        elapsed < NO_WAIT_BOUND,
        "nothing waits on a tab no client views: {elapsed:?}"
    );
    let mut room = departing(Shape {
        mirrors: true,
        closing_sidebar: true,
        depart_wait: Some(NO_WAIT_BOUND),
        ..Shape::default()
    });
    depart(&room.room, "terminal_8");
    eventually("the hidden pane draws the departed card gone", || {
        room.hidden_screen.process(&room.hidden.drain());
        !room.hidden_screen.screen().contents().contains(LEAVING)
    });
}

#[test]
fn a_depart_that_moves_no_layout_is_answered_once_the_source_has_composed_it() {
    // The child entry draws folded, so losing its pane leaves every hidden pane as it is.
    let mut room = departing(Shape {
        mirrors: true,
        child: true,
        depart_wait: Some(NO_WAIT_BOUND),
        ..Shape::default()
    });
    let elapsed = depart(&room.room, "terminal_77");
    assert!(
        room.room.host.plane.mirror_composed_at_latest_for_test(),
        "the reply precedes the source's composition of the depart"
    );
    assert!(
        elapsed < NO_WAIT_BOUND,
        "a composition with no layout to mirror ends the wait: {elapsed:?}"
    );
    room.hidden_screen.process(&room.hidden.drain());
    let contents = room.hidden_screen.screen().contents();
    assert!(
        contents.contains(LEAVING) && contents.contains("claude"),
        "both cards stay: {contents}"
    );
}

#[test]
fn a_depart_that_removes_nothing_drawn_is_answered_at_once() {
    // With no mirror driver, a depart that wrongly awaited a mirror would sleep out
    // `NO_WAIT_BOUND`.
    let room = departing(Shape {
        depart_wait: Some(NO_WAIT_BOUND),
        ..Shape::default()
    });
    let elapsed = depart(&room.room, "terminal_77");
    assert!(
        elapsed < NO_WAIT_BOUND,
        "nothing drawn left, so nothing is awaited: {elapsed:?}"
    );
}

#[test]
fn a_depart_whose_mirror_never_paints_is_answered_at_the_bound() {
    // No mirror driver runs, so the hidden pane is never offered the frame without the card.
    let room = departing(Shape::default());
    let elapsed = depart(&room.room, "terminal_8");
    assert!(
        elapsed >= PAINT_WAIT && elapsed < PAINT_WAIT + SLACK,
        "the reply waits for the bound and no longer: {elapsed:?}"
    );
}

struct PositionedRoom {
    room: Room,
    hidden_screens: Vec<(Pty, vt100::Parser)>,
    _visible: Pty,
    _panes: Vec<Pane>,
    _stalled: Vec<std::sync::mpsc::Receiver<Wakeup>>,
}

/// Build a room whose viewed tab (`tab_0`) holds `LEAVING` on `terminal_8` beside `claude`, with
/// each `(tab_name, sidebar_raw, position, stalled)` entry adding a hidden tab.
fn positioned_departing(
    departing_position: Option<u32>,
    hidden_tabs: &[(&str, &str, Option<u32>, bool)],
    depart_wait: Duration,
) -> PositionedRoom {
    let mux = MuxName::Zellij;
    let timing = Timing {
        depart_wait,
        ..Timing::default()
    };
    let room = Room::with_mux_timing(mux, timing);
    room.host.plane.start_mirrors_for_test();
    let visible_id = PaneId::from_parts(mux, "terminal_1");
    let mut visible = Pty::open(40, 20);
    let attach = |pty: &Pty, pane_id: PaneId, refresh_ms: u16| {
        let mut request = hello(&SidebarInstanceId::new());
        request.pane_id = pane_id;
        request.refresh_ms = Some(refresh_ms);
        room.attach_hello(pty, request, room.connect())
    };
    let mut panes = vec![attach(&visible, visible_id.clone(), SOURCE_REFRESH_MS)];
    painted(&mut visible);

    let mut hidden_ptys = Vec::new();
    for &(_, raw, _, stalled) in hidden_tabs {
        if stalled {
            continue;
        }
        let mut pty = Pty::open(40, 20);
        let id = PaneId::from_parts(mux, raw);
        panes.push(attach(&pty, id, 100));
        painted(&mut pty);
        hidden_ptys.push((
            pty,
            vt100::Parser::new(20.try_into().unwrap(), 40.try_into().unwrap(), 0),
        ));
    }

    let mut snapshot = agent_snapshot(&workspace());
    snapshot.theme.display.refresh_ms = 100;
    snapshot.own_view = Some(crate::store::snapshot::SidebarOwnView {
        sibling_count: 1,
        working_pane_ids: Vec::new(),
        own_view_is_daemon: false,
    });
    snapshot.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    snapshot.viewed_panes = vec![visible_id.clone()];
    let rows = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    );
    let mut leaving = rows[0].clone();
    leaving.id = LEAVING.into();
    leaving.name = LEAVING.into();
    leaving.pane = Some(pane("terminal_8", "tab_0"));
    rows.push(leaving);

    let mut frame_panes: Vec<_> = snapshot.rows().filter_map(|row| row.pane.clone()).collect();
    for raw in [
        visible_id.raw().to_owned(),
        format!("{}_peer", visible_id.raw()),
    ] {
        let mut sidebar = pane(&raw, "tab_0");
        sidebar.command = Some("rimz-sidebar".into());
        frame_panes.push(sidebar);
    }
    for &(tab_name, raw, _, _) in hidden_tabs {
        for name in [raw.to_owned(), format!("{raw}_peer")] {
            let mut sidebar = pane(&name, tab_name);
            sidebar.command = Some("rimz-sidebar".into());
            frame_panes.push(sidebar);
        }
    }
    let mut frame = crate::sidebar::frame::assemble_frame(frame_panes, 1, "rimz-test");
    for tab in &mut frame.tabs {
        if tab.view_id.as_str() == "tab_0" {
            tab.position = departing_position;
        } else if let Some(&(_, _, pos, _)) = hidden_tabs
            .iter()
            .find(|&&(name, _, _, _)| tab.view_id.as_str() == name)
        {
            tab.position = pos;
        }
    }
    frame.presence = Some(crate::store::snapshot::PresenceSample {
        human_clients: 1,
        last_input_ms: None,
        client_input_ms: Default::default(),
        client_views: Vec::new(),
        sampled_at_ms: 1,
    });
    publish_fold(&room.host.plane, snapshot, frame);

    let mut visible_screen = vt100::Parser::new(20.try_into().unwrap(), 40.try_into().unwrap(), 0);
    eventually("the viewed pane draws the leaving card", || {
        visible_screen.process(&visible.drain());
        visible_screen.screen().contents().contains(LEAVING)
    });
    for (pty, screen) in &mut hidden_ptys {
        eventually("the hidden pane mirrors the leaving card", || {
            screen.process(&pty.drain());
            screen.screen().contents().contains(LEAVING)
        });
    }
    let mut stalled_rxs = Vec::new();
    for &(_, raw, _, stalled) in hidden_tabs {
        if stalled {
            stalled_rxs.push(
                room.host
                    .plane
                    .add_stalled_subscriber_for_test(PaneId::from_parts(mux, raw)),
            );
        }
    }
    PositionedRoom {
        room,
        hidden_screens: hidden_ptys,
        _visible: visible,
        _panes: panes,
        _stalled: stalled_rxs,
    }
}

#[test]
fn a_depart_answers_once_awaited_tabs_mirrored_while_distant_stays_pending() {
    // Wait bound stays under MirrorQueue's 4s offer lease so stalled distant tabs stay offered
    // rather than expiring, while staying far above real mirror paint time.
    let wait_bound = Duration::from_secs(2);
    let mut room = positioned_departing(
        Some(0),
        &[
            ("tab_1", "terminal_2", Some(1), false),
            ("tab_2", "terminal_12", Some(2), true),
            ("tab_3", "terminal_13", Some(3), true),
            ("tab_4", "terminal_14", Some(4), true),
            ("tab_5", "terminal_15", Some(5), true),
            ("tab_6", "terminal_6", Some(6), false),
        ],
        wait_bound,
    );
    let elapsed = depart(&room.room, "terminal_8");
    for (pty, screen) in &mut room.hidden_screens {
        screen.process(&pty.drain());
        let contents = screen.screen().contents();
        assert!(
            !contents.contains(LEAVING),
            "awaited hidden pane must have drawn the card gone: {contents}"
        );
        assert!(
            contents.contains("claude"),
            "awaited hidden pane keeps the other card: {contents}"
        );
    }
    assert!(
        elapsed < wait_bound,
        "depart must not wait on stalled distant tabs: {elapsed:?}"
    );
}

#[test]
fn a_depart_of_first_tab_waits_for_last_tab_and_unknown_position_falls_back_to_full_wait() {
    let first_closing = positioned_departing(
        Some(0),
        &[
            ("tab_1", "terminal_2", Some(1), false),
            ("tab_2", "terminal_12", Some(2), false),
            ("tab_3", "terminal_13", Some(3), true),
        ],
        PAINT_WAIT,
    );
    let elapsed = depart(&first_closing.room, "terminal_8");
    assert!(
        elapsed >= PAINT_WAIT && elapsed < PAINT_WAIT + SLACK,
        "first tab close must wait for stalled wrapped-left last tab: {elapsed:?}"
    );

    let unknown_pos = positioned_departing(
        None,
        &[
            ("tab_1", "terminal_2", Some(1), false),
            ("tab_2", "terminal_12", Some(2), true),
            ("tab_3", "terminal_6", Some(3), false),
        ],
        PAINT_WAIT,
    );
    let elapsed = depart(&unknown_pos.room, "terminal_8");
    assert!(
        elapsed >= PAINT_WAIT && elapsed < PAINT_WAIT + SLACK,
        "unknown departing tab position must fall back to full wait: {elapsed:?}"
    );
}
