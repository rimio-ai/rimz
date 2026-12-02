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
