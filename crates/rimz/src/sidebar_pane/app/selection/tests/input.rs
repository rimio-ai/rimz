use super::*;
use crate::mux::WidthAdjust;
use crate::sidebar_pane::render::PresentationToggles;
use std::time::Duration;

#[test]
fn clicking_not_tracked_tip_focuses_its_pane() {
    let mut snapshot = clickable_block_snapshot(&workspace());
    let row = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1];
    row.name = "codex".to_owned();
    row.as_process_mut().unwrap().not_tracked = Some(crate::agents::NotTracked {
        reason: crate::agents::NotTrackedReason::HooksMissing,
        fix: "rimz hooks install codex, then restart".to_owned(),
    });
    let target = pane_of(&snapshot, 1);
    let mut view = ViewState::default();
    let mut ui = UiState::default();
    let theme = ui.theme(&snapshot.theme);
    let composed = render::compose_lines(&snapshot, None, &view, &ui, theme.as_ref(), 54, 64);
    let tip = composed
        .lines
        .iter()
        .position(|line| line.to_string().contains("tip:"));
    assert!(tip.is_some(), "the not-tracked row must have a second line");
    let tip = tip.unwrap() as u16;
    ui.interactions = composed.interactions;
    remember_roster(&mut view, &mut ui, &snapshot);
    for line in [tip - 1, tip] {
        for column in [0, 10, 53] {
            assert_eq!(
                handle_mouse_click(column, line, &mut view, &mut ui, &snapshot),
                InputOutcome {
                    redraw: true,
                    effects: vec![InputEffect::Focus(target.clone())],
                },
            );
            assert_eq!(view.selected_pane, Some(target.clone()));
            assert_eq!(view.selected_index, Some(1));
        }
    }
}

fn assert_no_selection_move(action: KeyAction, target: usize) {
    let snapshot = clickable_block_snapshot(&workspace());
    let pane_ui = UiState {
        interactions: interactions_for(&snapshot, 0),
        ..Default::default()
    };
    assert_selection_move(&snapshot, ViewState::default(), pane_ui, action, target);
}

fn assert_selection_move(
    snapshot: &SidebarSnapshot,
    mut ui: ViewState,
    mut pane_ui: UiState,
    action: KeyAction,
    target: usize,
) {
    assert_eq!(
        handle_key(action, &mut ui, &mut pane_ui, snapshot),
        InputOutcome::redraw()
    );
    assert_eq!(ui.selected_pane, Some(pane_of(snapshot, target)));
    assert_eq!(ui.selected_index, Some(target));
}

#[test]
fn no_selection_down_enters_at_the_first_row() {
    assert_no_selection_move(KeyAction::Down, 0);
}

#[test]
fn no_selection_up_enters_at_the_first_row() {
    assert_no_selection_move(KeyAction::Up, 0);
}

#[test]
fn no_selection_worktree_moves_enter_at_the_first_row() {
    for action in [KeyAction::WorktreeUp, KeyAction::WorktreeDown] {
        assert_no_selection_move(action, 0);
    }
}

#[test]
fn no_selection_page_moves_enter_at_the_first_row() {
    for action in [KeyAction::PageDown, KeyAction::PageUp] {
        assert_no_selection_move(action, 0);
    }
}

#[test]
fn no_selection_absolute_moves_select_their_target() {
    for (action, target) in [(KeyAction::Top, 0), (KeyAction::Bottom, 1)] {
        assert_no_selection_move(action, target);
    }
    let snapshot = clickable_block_snapshot(&workspace());
    for (action, target) in [(KeyAction::ScreenTop, 0), (KeyAction::ScreenBottom, 1)] {
        let mut ui = ViewState::default();
        let mut pane_ui = UiState::default();
        paint(&mut ui, &mut pane_ui, &snapshot, 64);
        assert_selection_move(&snapshot, ui, pane_ui, action, target);
    }
}

#[test]
fn no_selection_mark_is_a_noop_and_inbox_enters_at_the_ends() {
    let mut snapshot = clickable_block_snapshot(&workspace());
    let mut last = snapshot.worktree_groups[0].rows[0].clone();
    last.id = "last-agent".into();
    last.pane = Some(pane("terminal_11", "tab_0"));
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)
        .push(last);
    for (index, row) in std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )
    .iter_mut()
    .enumerate()
    {
        if let Some(card) = row.as_agent_mut() {
            card.status = crate::agents::AgentStatus::Waiting;
            row.unread = true;
            row.last_activity = snapshot.now + std::time::Duration::from_secs(index as u64);
        }
    }
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    assert_eq!(
        handle_key(KeyAction::MarkToggle, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome::default()
    );
    assert_eq!(
        handle_key(KeyAction::SearchNext, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome::focus(pane_of(&snapshot, 0))
    );
    assert_eq!(
        handle_key(KeyAction::SearchPrev, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome::focus(pane_of(&snapshot, 2))
    );
    assert_eq!(ui.selected_pane, None);
    assert_eq!(ui.selected_index, None);
}

#[test]
fn search_draft_seats_the_first_match_without_a_baseline() {
    let mut snapshot = clickable_block_snapshot(&workspace());
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    handle_key(KeyAction::Search, &mut ui, &mut pane_ui, &snapshot);
    assert!(ui.toggles.search_draft.is_some());
    assert_eq!(ui.selected_pane, Some(pane_of(&snapshot, 0)));
    assert_eq!(ui.selected_index, Some(0));

    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .pane = None;
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    handle_key(KeyAction::Search, &mut ui, &mut pane_ui, &snapshot);
    reconcile_selection(&mut ui, &snapshot, None);
    assert_eq!(ui.selected_index, Some(0));
    assert_eq!(ui.selected_pane, None);
}

#[test]
fn stepping_back_uses_the_entries_in_the_effective_held_frame() {
    for repaint in [false, true] {
        let mut snapshot = delegation_snapshot();
        let child: PaneId = "zellij:terminal_child".parse().unwrap();
        let card = std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )[0]
        .as_agent_mut()
        .unwrap();
        card.sub_agents.truncate(1);
        card.sub_agents[0].pane = Some(child.clone());
        let mut view = ViewState::default();
        let mut ui = UiState::default();
        handle_key(KeyAction::Down, &mut view, &mut ui, &snapshot);
        view.freeze = Some(render::LayoutFreeze {
            frozen: crate::sidebar_pane::app::layout_freeze::capture_order(&snapshot, &view),
            armed_ms: snapshot.now.as_millisecond(),
        });
        paint(&mut view, &mut ui, &snapshot, 64);
        handle_key(KeyAction::Down, &mut view, &mut ui, &snapshot);
        handle_key(KeyAction::Down, &mut view, &mut ui, &snapshot);
        if repaint {
            paint(&mut view, &mut ui, &snapshot, 64);
        }
        handle_key(KeyAction::Up, &mut view, &mut ui, &snapshot);
        assert_eq!(
            handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot),
            InputOutcome::focus(child),
            "repaint={repaint}"
        );
    }
}

#[test]
fn card_level_motions_and_search_clear_an_entry_even_without_a_card_move() {
    let snapshot = delegation_snapshot();
    let mut retained = Vec::new();
    for action in [
        KeyAction::WorktreeUp,
        KeyAction::WorktreeDown,
        KeyAction::Top,
        KeyAction::Bottom,
        KeyAction::PageUp,
        KeyAction::PageDown,
        KeyAction::ScreenTop,
        KeyAction::ScreenBottom,
        KeyAction::Slot(1),
        KeyAction::SearchNext,
        KeyAction::SearchPrev,
        KeyAction::Search,
    ] {
        let mut view = ViewState::default();
        let mut ui = UiState::default();
        handle_key(KeyAction::Down, &mut view, &mut ui, &snapshot);
        view.entry_cursor = Some(render::EntryCursor::SubAgent(
            "zellij:terminal_live_child".parse().unwrap(),
        ));
        handle_key(action, &mut view, &mut ui, &snapshot);
        retained.push(view.entry_cursor.is_some());
    }
    assert_eq!(retained, vec![false; 12]);
}

#[test]
fn a_fresh_stage_or_a_filter_invalidates_the_entry_and_a_new_prompt_keeps_it_listed() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for cause in ["prompt", "fresh", "filter", "cap"] {
        let mut snapshot = delegation_snapshot();
        let parent = pane_of(&snapshot, 0);
        let child: PaneId = "zellij:terminal_old_child".parse().unwrap();
        let card = std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )[0]
        .as_agent_mut()
        .unwrap();
        card.sub_agents[1].pane = Some(child.clone());
        let mut view = ViewState::default();
        page_in_finished(&mut view, &snapshot);
        let mut ui = UiState::default();
        handle_key(KeyAction::Down, &mut view, &mut ui, &snapshot);
        handle_key(KeyAction::Down, &mut view, &mut ui, &snapshot);
        actual.push(handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot));
        expected.push(InputOutcome::focus(child.clone()));
        let card = std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )[0]
        .as_agent_mut()
        .unwrap();
        match cause {
            "prompt" => {
                // The projection tags children launched before the new prompt.
                card.user_turn_started_at = Some(snapshot.now + std::time::Duration::from_secs(1));
                for child in &mut card.sub_agents {
                    child.prior_turn = true;
                }
            }
            "fresh" => {
                let children = std::mem::take(&mut card.sub_agents);
                *card = crate::store::snapshot::AgentCard {
                    sub_agents: children,
                    ..Default::default()
                };
            }
            "cap" => card.status = crate::agents::AgentStatus::Idle,
            _ => view.toggles.make_up_filter.query = Some("no-such-card".to_owned()),
        }
        if cause == "cap" {
            snapshot.focused_pane = None;
            let rows = std::sync::Arc::make_mut(
                &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
            );
            rows[0].unread = false;
            let parent = rows[0].clone();
            let prefix = (0..6)
                .map(|index| {
                    let mut row = parent.clone();
                    row.id = format!("idle-{index}");
                    row.pane.as_mut().unwrap().pane_id =
                        format!("zellij:terminal_idle_{index}").parse().unwrap();
                    let card = row.as_agent_mut().unwrap();
                    card.sub_agents.clear();
                    row
                })
                .collect::<Vec<_>>();
            rows.splice(0..0, prefix);
        }
        reconcile_selection(&mut view, &snapshot, None);
        paint(&mut view, &mut ui, &snapshot, 64);
        actual.push(handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot));
        // After a new prompt nothing is in flight, so the prior turn's children list under
        // the delegation title and the entry stays where the cursor left it.
        expected.push(match cause {
            "filter" | "cap" => InputOutcome::default(),
            "prompt" => InputOutcome::focus(child.clone()),
            _ => InputOutcome::focus(parent),
        });
    }
    assert_eq!(actual, expected);
}

/// Pages every card's finished delegation entries in, for a test about a finished child.
fn page_in_finished(view: &mut ViewState, snapshot: &SidebarSnapshot) {
    for row in snapshot.rows() {
        let Some(agent) = row.as_agent() else {
            continue;
        };
        view.toggles.delegation_pages.insert(
            row.id.clone(),
            render::DelegationPages {
                pages: std::num::NonZeroUsize::MIN,
                turn: agent.user_turn_started_at,
            },
        );
    }
}

fn delegation_snapshot() -> SidebarSnapshot {
    let mut snapshot = clickable_block_snapshot(&workspace());
    let now = snapshot.now;
    let card = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap();
    card.user_turn_started_at = Some(now);
    card.sub_agents = [
        ("live-child", "running", now),
        (
            "old-child",
            "success",
            now - std::time::Duration::from_secs(3_600),
        ),
    ]
    .into_iter()
    .map(|(name, status, last_activity)| {
        serde_json::from_value(serde_json::json!({
            "id": name, "kind": "claude", "name": name, "status": status, "last_activity": last_activity,
        }))
        .unwrap()
    })
    .collect();
    snapshot
}

#[test]
fn j_and_k_walk_live_children_but_skip_paneless_entries() {
    let mut snapshot = delegation_snapshot();
    let child: PaneId = "zellij:terminal_child".parse().unwrap();
    let now = snapshot.now;
    let card = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap();
    card.sub_agents[0].pane = Some(child.clone());
    card.sub_agents[0].status = crate::agents::AgentStatus::Success;
    card.sub_agents[1].last_activity = now;
    card.sub_agents[1].provider_native = true;
    let mut closed = card.sub_agents[1].clone();
    closed.id = "closed-child".to_owned();
    closed.provider_native = false;
    card.sub_agents.push(closed);
    let parent = pane_of(&snapshot, 0);
    let next = pane_of(&snapshot, 1);
    let row_id = snapshot.worktree_groups[0].rows[0].id.clone();
    let mut view = ViewState {
        toggles: PresentationToggles {
            delegation_overrides: std::collections::BTreeMap::from([
                render::DelegationPin::current(&snapshot, &row_id, true),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    page_in_finished(&mut view, &snapshot);
    let mut ui = UiState::default();
    let mut actual = Vec::new();
    for action in [
        KeyAction::Down,
        KeyAction::Down,
        KeyAction::Down,
        KeyAction::Up,
        KeyAction::Up,
    ] {
        let step = handle_key(action, &mut view, &mut ui, &snapshot);
        assert!(step.effects.is_empty(), "stepping never focuses");
        actual.push((
            view.selected_index,
            handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot),
        ));
    }
    assert_eq!(
        actual,
        vec![
            (Some(0), InputOutcome::focus(parent.clone())),
            (Some(0), InputOutcome::focus(child.clone())),
            (Some(1), InputOutcome::focus(next)),
            (Some(0), InputOutcome::focus(child)),
            (Some(0), InputOutcome::focus(parent)),
        ]
    );
}

#[test]
fn card_motions_leave_the_entry_and_m_marks_its_parent() {
    let mut snapshot = delegation_snapshot();
    let rows = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    );
    let row_id = rows[0].id.clone();
    rows[0].unread = false;
    let card = rows[0].as_agent_mut().unwrap();
    card.sub_agents.truncate(1);
    let child: PaneId = "zellij:terminal_child".parse().unwrap();
    card.sub_agents[0].pane = Some(child.clone());
    let parent = pane_of(&snapshot, 0);
    let mut actual = Vec::new();
    let mut marks = Vec::new();
    for action in [
        KeyAction::Top,
        KeyAction::WorktreeUp,
        KeyAction::WorktreeDown,
        KeyAction::Slot(1),
        KeyAction::SearchNext,
        KeyAction::SearchPrev,
    ] {
        let mut view = ViewState::default();
        let mut ui = UiState::default();
        handle_key(KeyAction::Down, &mut view, &mut ui, &snapshot);
        handle_key(KeyAction::Down, &mut view, &mut ui, &snapshot);
        actual.push(handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot));
        marks.push(handle_key(KeyAction::MarkToggle, &mut view, &mut ui, &snapshot).effects);
        handle_key(action, &mut view, &mut ui, &snapshot);
        actual.push(handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot));
    }
    assert_eq!(
        (actual, marks),
        (
            (0..6)
                .flat_map(|_| [
                    InputOutcome::focus(child.clone()),
                    InputOutcome::focus(parent.clone())
                ])
                .collect::<Vec<_>>(),
            vec![vec![InputEffect::MarkUnread(row_id)]; 6]
        )
    );
}

#[test]
fn child_focus_moves_the_cursor_but_sidebar_focus_and_unchanged_focus_hold_a_key_step() {
    let mut snapshot = delegation_snapshot();
    let parent = pane_of(&snapshot, 0);
    let children: [PaneId; 2] = [
        "zellij:terminal_child1".parse().unwrap(),
        "zellij:terminal_child2".parse().unwrap(),
    ];
    let card = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap();
    for (child, pane) in card.sub_agents.iter_mut().zip(&children) {
        child.pane = Some(pane.clone());
        child.status = crate::agents::AgentStatus::Running;
    }
    let mut view = ViewState::default();
    let mut ui = UiState::default();
    let mut actual = Vec::new();
    snapshot.focused_pane = Some(children[0].clone());
    reconcile_selection(&mut view, &snapshot, Some(parent.clone()));
    actual.push(handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot));
    snapshot.focused_pane = Some("zellij:terminal_sidebar".parse().unwrap());
    reconcile_selection(&mut view, &snapshot, None);
    actual.push(handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot));
    snapshot.focused_pane = Some(children[0].clone());
    handle_key(KeyAction::Up, &mut view, &mut ui, &snapshot);
    reconcile_selection(&mut view, &snapshot, Some(parent.clone()));
    actual.push(handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot));
    snapshot.focused_pane = Some("zellij:terminal_sidebar".parse().unwrap());
    reconcile_selection(&mut view, &snapshot, None);
    actual.push(handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot));
    snapshot.focused_pane = Some(children[1].clone());
    reconcile_selection(&mut view, &snapshot, Some(parent.clone()));
    actual.push(handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot));
    snapshot.focused_pane = Some(parent.clone());
    reconcile_selection(&mut view, &snapshot, Some(parent.clone()));
    actual.push(handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot));
    assert_eq!(
        actual,
        [
            InputOutcome::focus(children[0].clone()),
            InputOutcome::focus(children[0].clone()),
            InputOutcome::focus(parent.clone()),
            InputOutcome::focus(parent.clone()),
            InputOutcome::focus(children[1].clone()),
            InputOutcome::focus(parent)
        ]
    );
}

#[test]
fn losing_the_entry_pane_or_closing_its_section_returns_to_the_parent() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for close_pane in [true, false] {
        let mut snapshot = delegation_snapshot();
        let child: PaneId = "zellij:terminal_child".parse().unwrap();
        let row_id = snapshot.worktree_groups[0].rows[0].id.clone();
        std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )[0]
        .as_agent_mut()
        .unwrap()
        .sub_agents[0]
            .pane = Some(child.clone());
        let parent = pane_of(&snapshot, 0);
        let mut view = ViewState::default();
        let mut ui = UiState::default();
        handle_key(KeyAction::Down, &mut view, &mut ui, &snapshot);
        handle_key(KeyAction::Down, &mut view, &mut ui, &snapshot);
        actual.push(handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot));
        if close_pane {
            snapshot.remove_pane_rows(&child);
        } else {
            view.toggles
                .delegation_overrides
                .extend([render::DelegationPin::current(&snapshot, &row_id, false)]);
        }
        reconcile_selection(&mut view, &snapshot, None);
        actual.push(handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot));
        expected.extend([InputOutcome::focus(child), InputOutcome::focus(parent)]);
    }
    assert_eq!(actual, expected);
}

#[test]
fn both_child_entry_lines_select_the_parent_and_focus_the_child() {
    let mut snapshot = delegation_snapshot();
    let child = PaneId::from_parts(crate::MuxName::Zellij, "terminal_child");
    let now = snapshot.now;
    let card = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap();
    card.sub_agents[0].pane = Some(child.clone());
    card.sub_agents[0].model = Some("Haiku".to_owned());
    card.sub_agents[1].provider_native = true;
    card.sub_agents[1].last_activity = now;
    let parent = pane_of(&snapshot, 0);
    let other = pane_of(&snapshot, 1);
    let row_id = snapshot.worktree_groups[0].rows[0].id.clone();
    let mut ui = render::ViewState {
        selected_pane: Some(other.clone()),
        selected_index: Some(1),
        toggles: PresentationToggles {
            delegation_overrides: std::collections::BTreeMap::from([
                render::DelegationPin::current(&snapshot, &row_id, true),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    page_in_finished(&mut ui, &snapshot);
    let mut pane_ui = UiState::default();
    let theme = pane_ui.theme(&snapshot.theme);
    let composed = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    let first = composed
        .lines
        .iter()
        .position(|line| line.to_string().contains("live-child"))
        .unwrap();
    assert!(composed.lines[first + 1].to_string().contains("Haiku"));
    let native = composed
        .lines
        .iter()
        .position(|line| line.to_string().contains("old-child"))
        .unwrap();
    pane_ui.interactions = composed.interactions;
    remember_roster(&mut ui, &mut pane_ui, &snapshot);
    for line in [first, first + 1] {
        for column in [0, 53] {
            assert_eq!(
                handle_mouse_click(column, line as u16, &mut ui, &mut pane_ui, &snapshot),
                InputOutcome {
                    redraw: true,
                    effects: vec![InputEffect::Focus(child.clone())]
                }
            );
            assert_eq!(ui.selected_pane, Some(parent.clone()));
            assert_eq!(ui.selected_index, Some(0));
            assert_eq!(ui.browse.as_ref().map(|browse| &browse.pane), Some(&parent));
            assert_eq!(
                ui.entry_cursor,
                Some(render::EntryCursor::SubAgent(child.clone()))
            );
        }
    }
    assert_eq!(
        handle_mouse_click(10, native as u16, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome {
            redraw: true,
            effects: vec![InputEffect::Focus(parent.clone())]
        }
    );
    assert_eq!(ui.entry_cursor, None);
    let card = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap();
    card.sub_agents[0].pane = None;
    card.sub_agents[0].status = crate::agents::AgentStatus::Success;
    let composed = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    let closed = composed
        .lines
        .iter()
        .position(|line| line.to_string().contains("live-child"))
        .unwrap();
    assert!(
        composed
            .lines
            .get(closed + 1)
            .is_none_or(|line| !line.to_string().contains("Haiku")),
        "finished child is one line without model metadata"
    );
    pane_ui.interactions = composed.interactions;
    remember_roster(&mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        handle_mouse_click(10, closed as u16, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome {
            redraw: true,
            effects: vec![InputEffect::Focus(parent.clone())]
        }
    );
    assert_eq!(ui.selected_pane, Some(parent.clone()));
    assert_eq!(ui.selected_index, Some(0));
}

/// A fired booking with a live launch focuses that pane from its entry line, and every
/// other entry focuses the card's own pane from both of its lines; a click only ever
/// focuses.
#[test]
fn booking_entry_clicks_focus_the_launched_pane_or_the_card() {
    let mut snapshot = clickable_block_snapshot(&workspace());
    let parent = pane_of(&snapshot, 0);
    let launched = pane_of(&snapshot, 1);
    let rows = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    );
    let row_id = rows[0].id.clone();
    let open_pin = render::DelegationPin {
        open: true,
        turn: rows[0].as_agent().unwrap().user_turn_started_at,
    };
    let mut bookings = crate::sidebar::test_support::bookings_in_each_state(snapshot.now);
    bookings
        .retain(|booking| matches!(booking.task.as_str(), "lang-typed" | "spike" | "lang-docs"));
    if let crate::store::snapshot::BookingState::Fired(fire) = &mut bookings[0].state {
        fire.live.as_mut().unwrap().pane = Some(launched.clone());
    }
    rows[0].as_agent_mut().unwrap().bookings = bookings;
    let mut ui = render::ViewState {
        selected_pane: Some(parent.clone()),
        selected_index: Some(0),
        toggles: PresentationToggles {
            delegation_overrides: std::collections::BTreeMap::from([(row_id, open_pin)]),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    let theme = pane_ui.theme(&snapshot.theme);
    let composed = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    let line_of = |task: &str| {
        composed
            .lines
            .iter()
            .position(|line| line.to_string().contains(task))
            .unwrap_or_else(|| panic!("{task} is drawn"))
    };
    // A running agent's entry is one line; the others draw two.
    let cases = [
        (line_of("type the workflow language"), 1, launched.clone()),
        (line_of("try the parser"), 2, parent.clone()),
        (line_of("document the language"), 2, parent.clone()),
    ];
    pane_ui.interactions = composed.interactions;
    remember_roster(&mut ui, &mut pane_ui, &snapshot);
    for (first, count, focus) in cases {
        for line in first..first + count {
            for column in [0, 53] {
                let mut view = ui.clone();
                assert_eq!(
                    handle_mouse_click(column, line as u16, &mut view, &mut pane_ui, &snapshot),
                    InputOutcome {
                        redraw: true,
                        effects: vec![InputEffect::Focus(focus.clone())]
                    },
                    "line {line}"
                );
            }
        }
    }
}

#[test]
fn child_entry_uses_the_visible_parent_when_its_own_card_is_filtered() {
    let mut snapshot = delegation_snapshot();
    let child = PaneId::from_parts(MuxName::Zellij, "terminal_child");
    let rows = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    );
    rows[0].as_agent_mut().unwrap().sub_agents[0].pane = Some(child.clone());
    let parent = rows[0].pane.as_ref().unwrap().pane_id.clone();
    let parent_id = rows[0].id.clone();
    let mut own_card = rows[0].clone();
    own_card.id = "child-own-card".into();
    own_card.pane = Some(pane("terminal_child", "tab_0"));
    own_card.as_agent_mut().unwrap().status = crate::agents::AgentStatus::Idle;
    rows.push(own_card);
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            make_up_filter: BodyLens::from(BodyFilter::Status(crate::agents::AgentStatus::Running)),
            delegation_overrides: std::collections::BTreeMap::from([
                render::DelegationPin::current(&snapshot, &parent_id, true),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    assert!(
        ui.visible_roster(&snapshot)
            .ordinal_of_id("child-own-card")
            .is_none()
    );
    let theme = pane_ui.theme(&snapshot.theme);
    let composed = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    let line = composed
        .lines
        .iter()
        .position(|line| line.to_string().contains("live-child"))
        .unwrap();
    pane_ui.interactions = composed.interactions;
    remember_roster(&mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        handle_mouse_click(1, line as u16, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome {
            redraw: true,
            effects: vec![InputEffect::Focus(child)]
        }
    );
    assert_eq!(ui.selected_pane, Some(parent));
}

/// A fired entry whose launched card a filter hides selects and focuses the card that owns
/// the entry, as an entry without a pane does.
#[test]
fn booking_entry_whose_launched_card_is_filtered_focuses_the_owning_card() {
    let mut snapshot = clickable_block_snapshot(&workspace());
    let parent = pane_of(&snapshot, 0);
    let launched = PaneId::from_parts(MuxName::Zellij, "terminal_launched");
    let rows = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    );
    let row_id = rows[0].id.clone();
    let open_pin = render::DelegationPin {
        open: true,
        turn: rows[0].as_agent().unwrap().user_turn_started_at,
    };
    let mut bookings = crate::sidebar::test_support::bookings_in_each_state(snapshot.now);
    bookings.retain(|booking| booking.task == "lang-typed");
    if let crate::store::snapshot::BookingState::Fired(fire) = &mut bookings[0].state {
        fire.live.as_mut().unwrap().pane = Some(launched.clone());
    }
    rows[0].as_agent_mut().unwrap().bookings = bookings;
    let mut own_card = rows[0].clone();
    own_card.id = "launched-card".into();
    own_card.pane = Some(pane("terminal_launched", "tab_0"));
    let card = own_card.as_agent_mut().unwrap();
    card.status = crate::agents::AgentStatus::Idle;
    card.bookings.clear();
    rows.push(own_card);
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            make_up_filter: BodyLens::from(BodyFilter::Status(crate::agents::AgentStatus::Running)),
            delegation_overrides: std::collections::BTreeMap::from([(row_id, open_pin)]),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    assert!(
        ui.visible_roster(&snapshot)
            .ordinal_of_id("launched-card")
            .is_none()
    );
    let theme = pane_ui.theme(&snapshot.theme);
    let composed = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    let line = composed
        .lines
        .iter()
        .position(|line| line.to_string().contains("type the workflow language"))
        .expect("the entry is drawn");
    pane_ui.interactions = composed.interactions;
    remember_roster(&mut ui, &mut pane_ui, &snapshot);
    {
        let mut view = ui.clone();
        assert_eq!(
            handle_mouse_click(1, line as u16, &mut view, &mut pane_ui, &snapshot),
            InputOutcome {
                redraw: true,
                effects: vec![InputEffect::Focus(parent.clone())]
            },
            "line {line}"
        );
        assert_eq!(view.selected_pane, Some(parent.clone()));
    }
}

/// A running launched entry whose own card a filter hides selects and focuses the card that
/// launched it, as a fired booking's entry does.
#[test]
fn launched_entry_whose_agent_card_is_filtered_focuses_the_launching_card() {
    let mut snapshot = clickable_block_snapshot(&workspace());
    let parent = pane_of(&snapshot, 0);
    let launched = PaneId::from_parts(MuxName::Zellij, "terminal_launched");
    let now = snapshot.now;
    let rows = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    );
    let row_id = rows[0].id.clone();
    let open_pin = render::DelegationPin {
        open: true,
        turn: rows[0].as_agent().unwrap().user_turn_started_at,
    };
    rows[0].as_agent_mut().unwrap().launched = vec![crate::store::snapshot::SidebarLaunched {
        starts: crate::store::snapshot::BookingStarts::Profile("coder".to_owned()),
        kind: None,
        lane: None,
        description: Some("split the store".to_owned()),
        launches: vec!["launch-coder".to_owned()],
        at: now,
        live: Some(crate::store::snapshot::BookingLive {
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Idle,
            stage: None,
            description: None,
            pane: Some(launched.clone()),
        }),
        starting: false,
        finished_at: None,
        prior_turn: false,
        verdict: None,
        reopen_session: None,
        pr: crate::store::snapshot::BookingPr::Unread,
        team: None,
    }];
    let mut own_card = rows[0].clone();
    own_card.id = "launched-card".into();
    own_card.pane = Some(pane("terminal_launched", "tab_0"));
    let card = own_card.as_agent_mut().unwrap();
    card.status = crate::agents::AgentStatus::Idle;
    card.launched.clear();
    rows.push(own_card);
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            make_up_filter: BodyLens::from(BodyFilter::Status(crate::agents::AgentStatus::Running)),
            delegation_overrides: std::collections::BTreeMap::from([(row_id, open_pin)]),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    assert!(
        ui.visible_roster(&snapshot)
            .ordinal_of_id("launched-card")
            .is_none()
    );
    let theme = pane_ui.theme(&snapshot.theme);
    let composed = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    let line = composed
        .lines
        .iter()
        .position(|line| line.to_string().contains("split the store"))
        .expect("the entry is drawn");
    pane_ui.interactions = composed.interactions;
    remember_roster(&mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        handle_mouse_click(1, line as u16, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome {
            redraw: true,
            effects: vec![InputEffect::Focus(parent.clone())]
        },
        "line {line}"
    );
    assert_eq!(ui.selected_pane, Some(parent));
}

/// An awaited agent's entry whose own card a filter hides selects and focuses the card that
/// waits on it, as a fired booking's entry does.
#[test]
fn awaited_entry_whose_agent_card_is_filtered_focuses_the_waiting_card() {
    let mut snapshot = clickable_block_snapshot(&workspace());
    let parent = pane_of(&snapshot, 0);
    let awaited = PaneId::from_parts(MuxName::Zellij, "terminal_awaited");
    let now = snapshot.now;
    let rows = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    );
    let row_id = rows[0].id.clone();
    let open_pin = render::DelegationPin {
        open: true,
        turn: rows[0].as_agent().unwrap().user_turn_started_at,
    };
    rows[0].as_agent_mut().unwrap().awaited = vec![crate::store::snapshot::SidebarAwaitedAgent {
        status: Some(crate::agents::AgentStatus::Idle),
        phase: crate::agents::TurnPhase::Idle,
        compacting: false,
        pane: Some(awaited.clone()),
        since: Some(now),
        settled: Some("completed".to_owned()),
        profile: Some("coder".to_owned()),
        lane: None,
        description: None,
    }];
    let mut own_card = rows[0].clone();
    own_card.id = "awaited-card".into();
    own_card.pane = Some(pane("terminal_awaited", "tab_0"));
    let card = own_card.as_agent_mut().unwrap();
    card.status = crate::agents::AgentStatus::Idle;
    card.awaited.clear();
    rows.push(own_card);
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            make_up_filter: BodyLens::from(BodyFilter::Status(crate::agents::AgentStatus::Running)),
            delegation_overrides: std::collections::BTreeMap::from([(row_id, open_pin)]),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    assert!(
        ui.visible_roster(&snapshot)
            .ordinal_of_id("awaited-card")
            .is_none()
    );
    let theme = pane_ui.theme(&snapshot.theme);
    let composed = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    let line = composed
        .lines
        .iter()
        .position(|line| {
            line.to_string()
                .contains("coder · completed, report pending")
        })
        .expect("the entry is drawn");
    pane_ui.interactions = composed.interactions;
    remember_roster(&mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        handle_mouse_click(1, line as u16, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome {
            redraw: true,
            effects: vec![InputEffect::Focus(parent.clone())]
        }
    );
    assert_eq!(ui.selected_pane, Some(parent));
}

fn pane_of(snapshot: &SidebarSnapshot, row: usize) -> PaneId {
    snapshot.worktree_groups[0].rows[row]
        .pane
        .as_ref()
        .unwrap()
        .pane_id
        .clone()
}

fn shows(lines: &[ratatui::text::Line<'_>], text: &str) -> bool {
    lines.iter().any(|line| line.to_string().contains(text))
}

/// Click the delegation header of `row_id`, which must be painted with the
/// target that sets `open`.
fn click_delegation_header(
    ui: &mut ViewState,
    pane_ui: &mut UiState,
    snapshot: &SidebarSnapshot,
    interactions: render::FrameInteractions,
    row_id: &str,
    open: bool,
) {
    pane_ui.interactions = interactions;
    let target = HitTarget::ToggleDelegation {
        row: row_id.to_owned(),
        open,
    };
    let (_, line) = pane_ui.interactions.line_for_target(&target).unwrap();
    assert_eq!(
        handle_mouse_click(10, line, ui, pane_ui, snapshot),
        InputOutcome {
            redraw: true,
            effects: vec![InputEffect::Focus(pane_of(snapshot, 0))],
        }
    );
    assert_eq!(ui.selected_pane, Some(pane_of(snapshot, 0)));
    assert_eq!(ui.selected_index, Some(0));
}

#[test]
fn delegation_line_click_toggles_entries_and_focuses_parent() {
    let snapshot = delegation_snapshot();
    let other = pane_of(&snapshot, 1);
    let row_id = snapshot.worktree_groups[0].rows[0].id.clone();
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    reconcile_selection(&mut ui, &snapshot, Some(other.clone()));
    let theme = pane_ui.theme(&snapshot.theme);
    let compose = |ui: &ViewState, pane_ui: &UiState| {
        render::compose_lines(&snapshot, None, ui, pane_ui, theme.as_ref(), 54, 64)
    };

    let collapsed = compose(&ui, &pane_ui);
    assert!(!shows(&collapsed.lines, "live-child"));
    click_delegation_header(
        &mut ui,
        &mut pane_ui,
        &snapshot,
        collapsed.interactions,
        &row_id,
        true,
    );
    assert_eq!(ui.selected_pane, Some(pane_of(&snapshot, 0)));
    assert_eq!(ui.selected_index, Some(0));
    assert_eq!(
        ui.browse.as_ref().map(|browse| &browse.pane),
        ui.selected_pane.as_ref()
    );
    let opened = compose(&ui, &pane_ui);
    assert_eq!(opened.scroll_offset, collapsed.scroll_offset);
    assert!(shows(&opened.lines, "live-child"));
    assert!(shows(&opened.lines, "old-child"));
    click_delegation_header(
        &mut ui,
        &mut pane_ui,
        &snapshot,
        opened.interactions,
        &row_id,
        false,
    );
    assert!(!shows(&compose(&ui, &pane_ui).lines, "live-child"));

    // Selection opens by default, but a header click closes a selected card's
    // entries too, and the choice survives selection moving away and back.
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    reconcile_selection(&mut ui, &snapshot, Some(pane_of(&snapshot, 0)));
    let selected = compose(&ui, &pane_ui);
    assert!(shows(&selected.lines, "live-child"));
    click_delegation_header(
        &mut ui,
        &mut pane_ui,
        &snapshot,
        selected.interactions,
        &row_id,
        false,
    );
    assert!(!shows(&compose(&ui, &pane_ui).lines, "live-child"));
    reconcile_selection(&mut ui, &snapshot, Some(other.clone()));
    reconcile_selection(&mut ui, &snapshot, Some(pane_of(&snapshot, 0)));
    let closed = compose(&ui, &pane_ui);
    assert!(!shows(&closed.lines, "live-child"));

    click_delegation_header(
        &mut ui,
        &mut pane_ui,
        &snapshot,
        closed.interactions,
        &row_id,
        true,
    );
    let reopened = compose(&ui, &pane_ui);
    assert!(shows(&reopened.lines, "live-child"));
    assert!(shows(&reopened.lines, "old-child"));
    let mut ordinals = (0..reopened.interactions.line_count())
        .filter_map(|line| reopened.interactions.row_at_line(line))
        .collect::<Vec<_>>();
    ordinals.dedup();
    assert_eq!(ordinals, vec![0, 1]);
}

#[test]
fn delegation_click_without_a_parent_pane_only_toggles() {
    let mut snapshot = delegation_snapshot();
    let row_id = snapshot.worktree_groups[0].rows[0].id.clone();
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .pane = None;
    let other = pane_of(&snapshot, 1);
    let target = HitTarget::ToggleDelegation {
        row: row_id.clone(),
        open: true,
    };
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    reconcile_selection(&mut ui, &snapshot, Some(other.clone()));
    pane_ui.interactions = render::FrameInteractions::from_parts(
        Vec::new(),
        vec![render::HitRegion::whole_line(0, target)],
    );
    assert_eq!(
        handle_mouse_click(1, 0, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome::redraw()
    );
    assert_eq!(ui.selected_pane, Some(other));
    assert_eq!(
        ui.toggles
            .delegation_overrides
            .get(&row_id)
            .map(|pin| pin.open),
        Some(true)
    );
}

#[test]
fn a_delegation_pin_holds_for_the_parents_turn_and_lapses_when_it_moves() {
    for unstamped in [false, true] {
        let mut snapshot = delegation_snapshot();
        let row_id = snapshot.worktree_groups[0].rows[0].id.clone();
        let set_turn = |snapshot: &mut SidebarSnapshot, turn| {
            std::sync::Arc::make_mut(
                &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
            )[0]
            .as_agent_mut()
            .unwrap()
            .user_turn_started_at = turn;
        };
        if unstamped {
            set_turn(&mut snapshot, None);
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(54, 64)).unwrap();
        let mut pane_ui = UiState::default();
        let shows_child = |ui: &ViewState, pane_ui: &mut UiState, snapshot: &SidebarSnapshot| {
            let theme = pane_ui.theme(&snapshot.theme);
            let lines = render::compose_lines(snapshot, None, ui, pane_ui, theme.as_ref(), 54, 64);
            shows(&lines.lines, "live-child")
        };
        // Unselected, the card is closed by default; the pin opens it, and a
        // draw keeps the pin while the turn holds, `None` included.
        let mut ui = ViewState::default();
        set_delegation_open(&mut ui, &snapshot, row_id.clone(), true);
        render::draw_to_terminal(&mut terminal, &snapshot, None, &mut ui, &mut pane_ui).unwrap();
        assert!(
            shows_child(&ui, &mut pane_ui, &snapshot),
            "unstamped={unstamped}"
        );
        assert!(ui.toggles.delegation_overrides.contains_key(&row_id));
        let next_turn = snapshot.now + std::time::Duration::from_secs(1);
        set_turn(&mut snapshot, Some(next_turn));
        assert!(
            !shows_child(&ui, &mut pane_ui, &snapshot),
            "a pin from another turn is inert before pruning"
        );
        render::draw_to_terminal(&mut terminal, &snapshot, None, &mut ui, &mut pane_ui).unwrap();
        assert!(!ui.toggles.delegation_overrides.contains_key(&row_id));

        // Selected, the card is open by default; a closing pin lapses back to open.
        let mut ui = ViewState::default();
        reconcile_selection(&mut ui, &snapshot, Some(pane_of(&snapshot, 0)));
        set_delegation_open(&mut ui, &snapshot, row_id.clone(), false);
        assert!(!shows_child(&ui, &mut pane_ui, &snapshot));
        let next_turn = snapshot.now + std::time::Duration::from_secs(2);
        set_turn(&mut snapshot, Some(next_turn));
        assert!(shows_child(&ui, &mut pane_ui, &snapshot));

        // A pin taken in the current turn on a card with only prior-turn children
        // opens its section to the delegation title, and it drops with its row.
        set_delegation_open(&mut ui, &snapshot, row_id.clone(), true);
        let card = std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )[0]
        .as_agent_mut()
        .unwrap();
        for child in &mut card.sub_agents {
            child.prior_turn = true;
        }
        assert_eq!(
            ui.delegation_open(&snapshot, 0),
            Some((row_id.clone(), true))
        );
        std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )
        .remove(0);
        render::draw_to_terminal(&mut terminal, &snapshot, None, &mut ui, &mut pane_ui).unwrap();
        assert!(!ui.toggles.delegation_overrides.contains_key(&row_id));
    }
}

#[test]
fn width_keys_dispatch_without_redrawing() {
    let snapshot = snapshot(&workspace());
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();

    assert_eq!(
        handle_key(KeyAction::WidthNarrower, &mut ui, &mut pane_ui, &snapshot).effects,
        vec![InputEffect::Width(WidthAdjust::Narrower)],
    );
    assert_eq!(
        handle_key(KeyAction::WidthWider, &mut ui, &mut pane_ui, &snapshot).effects,
        vec![InputEffect::Width(WidthAdjust::Wider)],
    );
}

#[test]
fn every_line_of_an_agent_block_routes_to_that_agent() {
    // The user-visible contract: the whole multi-line agent card is one
    // click target, the worktree header that jumps into it routes there too,
    // the gaps and `+K more` are inert, and a process row's single line
    // routes to its own index.
    let ws = workspace();
    let snapshot = clickable_block_snapshot(&ws);
    // Select the agent so its deeper stats lines appear too.
    let interactions = interactions_for(&snapshot, 0);

    // Index 0 is the agent (a multi-line card) plus the worktree header that
    // jumps into it; index 1 is the process row.
    let agent_lines = (0..interactions.line_count())
        .filter(|line| interactions.row_at_line(*line) == Some(0))
        .count();
    assert!(
        agent_lines >= 4,
        "the worktree header plus the selected agent card (identity + \
             description + gauge + stats) route to row 0, not {agent_lines} lines",
    );
    let process_lines = (0..interactions.line_count())
        .filter(|line| interactions.row_at_line(*line) == Some(1))
        .count();
    assert_eq!(process_lines, 1, "a process row is a single line");

    // No content line of the agent block is missed: every map slot routes
    // through the hit-test to exactly the row it was tagged with.
    let pane_ui = UiState {
        interactions: interactions.clone(),
        ..UiState::default()
    };
    for i in 0..interactions.line_count() {
        let got = row_index_at_screen_position(&pane_ui, screen_row_for(i));
        assert_eq!(
            got,
            interactions.row_at_line(i),
            "screen row {i} mismatched its typed target"
        );
    }

    // The cockpit header, gaps, and the `+K more` hidden-count line are inert.
    assert!(
        (0..interactions.line_count()).any(|line| interactions.row_at_line(line).is_none()),
        "cockpit header / gaps / +K more stay inert"
    );

    // The structural chrome around the block stays inert, and the worktree
    // header jumps into its first row: the borderless title line at screen
    // row 0 is not clickable, the worktree header routes to its first row,
    // the process row beneath it follows, and the section gap just above the
    // header is inert.
    let header = pane_ui.interactions.line_for_row(0).unwrap();
    let row_below_header = header + 1;
    let process_row = pane_ui.interactions.line_for_row(1).unwrap();
    assert_eq!(
        row_index_at_screen_position(&pane_ui, 0),
        None,
        "the title line is not clickable content"
    );
    assert_eq!(
        row_index_at_screen_position(&pane_ui, screen_row_for(header)),
        Some(0),
        "the worktree header jumps into its first row"
    );
    assert_eq!(
        row_index_at_screen_position(&pane_ui, screen_row_for(row_below_header)),
        Some(0),
        "the agent card line below the header still routes to row 0"
    );
    assert_eq!(
        row_index_at_screen_position(&pane_ui, screen_row_for(process_row)),
        Some(1)
    );
    assert_eq!(
        row_index_at_screen_position(&pane_ui, screen_row_for(header - 1)),
        None,
        "the section gap is not a row"
    );
}

fn inactive_click_snapshot(open_groups: usize) -> (SidebarSnapshot, PaneId) {
    let mut snapshot = filterable_snapshot(&workspace());
    let template = snapshot.worktree_groups[0].clone();
    let groups = std::sync::Arc::make_mut(&mut snapshot.worktree_groups);
    for index in 0..open_groups {
        let mut group = template.clone();
        group.key = format!("open-{index}");
        group.label = group.key.clone();
        group.rows = vec![filter_row(
            true,
            &format!("open-{index}"),
            "claude",
            Some(crate::agents::AgentStatus::Running),
            &format!("terminal_open_{index}"),
            "/repo/main",
        )]
        .into();
        groups.push(group);
    }
    let selected = groups.last().unwrap().rows[0]
        .pane
        .as_ref()
        .unwrap()
        .pane_id
        .clone();
    let mut inactive = template;
    inactive.key = "inactive".to_owned();
    inactive.label = "inactive".to_owned();
    inactive.inactive = Some(crate::store::snapshot::SidebarInactive::Landed);
    inactive.cohort_effort = Some(Default::default());
    inactive.rows = vec![filter_row(
        true,
        "done",
        "claude",
        Some(crate::agents::AgentStatus::Success),
        "terminal_done",
        "/repo/inactive",
    )]
    .into();
    groups.push(inactive);
    (snapshot, selected)
}

#[test]
fn inactive_chip_count_breakdown_and_glyph_toggle_without_hiding_active_cards() {
    let (mut snapshot, _) = inactive_click_snapshot(2);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .last_mut()
        .unwrap()
        .inactive = Some(crate::store::snapshot::SidebarInactive::Unlanded);
    for group in std::sync::Arc::make_mut(&mut snapshot.worktree_groups) {
        for row in std::sync::Arc::make_mut(&mut group.rows) {
            row.name = row.id.clone();
        }
    }
    let mut view = ViewState::default();
    let mut ui = UiState::default();
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(54, 100)).unwrap();
    let mut frame = |view: &mut ViewState, ui: &mut UiState| {
        render::draw_to_terminal(&mut terminal, &snapshot, None, view, ui).unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .chunks(54)
            .map(|cells| cells.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
    };
    let mut lines = frame(&mut view, &mut ui);
    for (token, open) in [("1 inactive", true), ("1 unlanded", false), ("▸", true)] {
        let line = lines
            .iter()
            .position(|line| line.contains("1 inactive"))
            .unwrap();
        let byte = lines[line].find(token).unwrap();
        let column = unicode_width::UnicodeWidthStr::width(&lines[line][..byte]);
        let outcome = handle_mouse_click(column as u16, line as u16, &mut view, &mut ui, &snapshot);
        assert!(outcome.effects.is_empty());
        lines = frame(&mut view, &mut ui);
        let text = lines.join("\n");
        for group in snapshot
            .worktree_groups
            .iter()
            .filter(|group| group.inactive.is_none())
        {
            for row in group.rows.iter() {
                assert!(ui.painted_roster.contains(&row.id), "{text}");
                assert!(text.contains(&row.name), "{text}");
            }
            assert!(text.contains(&group.label), "{text}");
        }
        assert!(
            text.contains(if open {
                "[ ▾ 1 inactive"
            } else {
                "[ ▸ 1 inactive"
            }),
            "{text}"
        );
        assert_eq!(text.contains("done"), open, "{text}");
        assert!(view.toggles.make_up_filter.is_empty());
    }
}

#[test]
fn inactive_key_toggles_and_reveals_without_moving_selection() {
    use super::super::super::input::{InputMode, resolve_key};
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    let (snapshot, selected) = inactive_click_snapshot(14);
    let mut view = ViewState::default();
    let mut ui = UiState::default();
    reconcile_selection(&mut view, &snapshot, Some(selected));
    paint(&mut view, &mut ui, &snapshot, 24);
    let offset = view.scroll_offset;
    let selected = view.selected_pane.clone();
    let keymap = crate::config::keys::sidebar::SidebarKeymap::default();
    let mut pending = Vec::new();
    let mut action = KeyAction::Other;
    for key in ['z', 'i'] {
        let none = KeyModifiers::NONE;
        action = resolve_key(
            &keymap,
            InputMode::Normal,
            &mut pending,
            KeyCode::Char(key),
            none,
        );
    }
    assert_eq!(action, KeyAction::ToggleInactive);
    for open in [true, false] {
        handle_key(action, &mut view, &mut ui, &snapshot);
        assert_eq!(view.toggles.inactive_peek.is_some(), open);
        assert!(view.reveals_inactive());
        paint(&mut view, &mut ui, &snapshot, 24);
        if open {
            assert!(view.scroll_offset > offset);
            assert!(
                ui.interactions
                    .line_for_target(&HitTarget::ExpandGroup {
                        key: "inactive".into(),
                        row: "done".into(),
                    })
                    .is_some()
            );
        }
        assert!(
            ui.interactions
                .line_for_target(&HitTarget::ToggleInactive)
                .is_some()
        );
        assert_eq!(view.selected_pane, selected);
    }
    let keymap = crate::config::keys::sidebar::SidebarKeymap::rebound(&[("i", "fold.inactive")]);
    assert_eq!(
        resolve_key(
            &keymap,
            InputMode::Normal,
            &mut pending,
            KeyCode::Char('i'),
            KeyModifiers::NONE
        ),
        KeyAction::ToggleInactive
    );
}

#[test]
fn inactive_click_reveals_first_receipt_and_preserves_selection_and_row_ordinals() {
    let (snapshot, selected) = inactive_click_snapshot(6);
    let mut ui = render::ViewState {
        scroll_offset: usize::MAX,
        ..Default::default()
    };
    ui.request(ViewportIntent::Hold);
    let mut pane_ui = UiState::default();
    reconcile_selection(&mut ui, &snapshot, Some(selected));
    paint(&mut ui, &mut pane_ui, &snapshot, 24);
    let offset = ui.scroll_offset;
    assert!(offset > 0);
    let selection = ui.selected_index;
    let row_ids = ui
        .visible_roster(&snapshot)
        .rows()
        .iter()
        .map(|row| row.id.clone())
        .collect::<Vec<_>>();
    let selected_pane = ui.selected_pane.clone();
    for open in [true, false] {
        let (column, line) = pane_ui
            .interactions
            .line_for_target(&HitTarget::ToggleInactive)
            .expect("inactive chip click");
        assert_eq!(
            handle_mouse_click(column, line, &mut ui, &mut pane_ui, &snapshot),
            InputOutcome::redraw()
        );
        assert_eq!(ui.toggles.inactive_peek.is_some(), open);
        paint(&mut ui, &mut pane_ui, &snapshot, 24);
        assert_eq!(ui.scroll_offset, offset + if open { 4 } else { 0 });
        assert_eq!(Some(ui.scroll_offset), pane_ui.drawn_scroll_max);
        assert_eq!(ui.selected_index, selection);
        assert_eq!(ui.selected_pane, selected_pane);
        assert!(
            pane_ui
                .interactions
                .line_for_target(&HitTarget::ToggleInactive)
                .is_some(),
            "the chip stays on screen"
        );
        assert_eq!(
            ui.visible_roster(&snapshot)
                .rows()
                .iter()
                .map(|row| row.id.clone())
                .collect::<Vec<_>>(),
            row_ids
        );
    }
    ui.toggles.inactive_peek = Some(Default::default());
    ui.scroll_offset = usize::MAX;
    ui.request(ViewportIntent::Hold);
    paint(&mut ui, &mut pane_ui, &snapshot, 24);
    let (_, header) = pane_ui
        .interactions
        .line_for_target(&HitTarget::ExpandGroup {
            key: "inactive".into(),
            row: "done".into(),
        })
        .expect("singleton header/receipt hit");
    assert_eq!(
        handle_mouse_click(0, header, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome {
            redraw: true,
            effects: vec![InputEffect::Focus(PaneId::from_parts(
                MuxName::Zellij,
                "terminal_done"
            ))],
        }
    );
    assert!(ui.toggles.expanded_groups.contains("inactive"));
    paint(&mut ui, &mut pane_ui, &snapshot, 24);
    let (_, header) = pane_ui
        .interactions
        .line_for_target(&HitTarget::ToggleGroup("inactive".to_owned()))
        .unwrap();
    handle_mouse_click(0, header, &mut ui, &mut pane_ui, &snapshot);
    assert!(!ui.toggles.expanded_groups.contains("inactive"));
}

fn inactive_expansion_snapshot(open_groups: usize) -> (SidebarSnapshot, PaneId) {
    let (mut snapshot, selected) = inactive_click_snapshot(open_groups);
    let group = std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .last_mut()
        .unwrap();
    group.label = "inactive-click".into();
    std::sync::Arc::make_mut(&mut group.rows).push(filter_row(
        true,
        "second",
        "claude",
        Some(crate::agents::AgentStatus::Success),
        "terminal_second",
        "/repo/inactive",
    ));
    (snapshot, selected)
}

#[test]
fn inactive_receipt_unfold_survives_focus_entering_and_leaving_the_group() {
    let (mut snapshot, selected) = inactive_expansion_snapshot(0);
    let mut view = ViewState {
        toggles: PresentationToggles {
            inactive_peek: Some(Default::default()),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ui = UiState::default();
    reconcile_selection(&mut view, &snapshot, Some(selected.clone()));
    paint(&mut view, &mut ui, &snapshot, 64);
    let receipt = HitTarget::ExpandGroup {
        key: "inactive".into(),
        row: "done".into(),
    };
    let (column, line) = ui.interactions.line_for_target(&receipt).unwrap();
    let focused = PaneId::from_parts(MuxName::Zellij, "terminal_done");
    let outcome = handle_mouse_click(column, line, &mut view, &mut ui, &snapshot);
    assert_eq!(outcome.effects, vec![InputEffect::Focus(focused.clone())]);

    snapshot.focused_pane = Some(focused);
    paint(&mut view, &mut ui, &snapshot, 64);
    assert!(
        view.toggles.expanded_groups.contains("inactive"),
        "the user's unfold must survive the click's own focus change"
    );

    snapshot.focused_pane = Some(selected);
    paint(&mut view, &mut ui, &snapshot, 64);
    assert!(view.toggles.expanded_groups.contains("inactive"));
    assert!(ui.interactions.line_for_target(&receipt).is_none());
    let roster = view.visible_roster(&snapshot);
    for id in ["done", "second"] {
        let ordinal = roster.ordinal_of_id(id).unwrap();
        assert!(ui.interactions.line_for_row(ordinal).is_some());
    }
}

#[test]
fn revealed_inactive_header_never_creates_an_expansion() {
    for reveal in ["focus", "hold", "lens"] {
        let (mut snapshot, _) = inactive_expansion_snapshot(0);
        let mut view = ViewState {
            toggles: PresentationToggles {
                inactive_peek: Some(Default::default()),
                ..Default::default()
            },
            ..Default::default()
        };
        match reveal {
            "focus" => {
                snapshot.focused_pane = Some(PaneId::from_parts(MuxName::Zellij, "terminal_done"));
            }
            "hold" => {
                view.freeze = Some(render::LayoutFreeze {
                    frozen: render::FrozenOrder {
                        visible: std::collections::HashSet::from(["done".into()]),
                        ..Default::default()
                    },
                    armed_ms: snapshot.now.as_millisecond(),
                });
            }
            "lens" => {
                view.toggles.make_up_filter.query = Some("inactive-click".into());
            }
            _ => unreachable!(),
        }
        let mut ui = UiState::default();
        paint(&mut view, &mut ui, &snapshot, 64);
        let (column, line) = ui
            .interactions
            .line_for_target(&HitTarget::ToggleGroup("inactive".into()))
            .unwrap();
        assert!(!view.toggles.expanded_groups.contains("inactive"));
        let outcome = handle_mouse_click(column, line, &mut view, &mut ui, &snapshot);
        assert!(outcome.effects.is_empty());
        assert!(
            !view.toggles.expanded_groups.contains("inactive"),
            "{reveal} must not create a hidden unfold"
        );
    }
}

#[test]
fn inactive_unfold_drops_when_the_group_leaves_or_has_nothing_left_to_fold() {
    for removed in [true, false] {
        let (mut snapshot, _) = inactive_expansion_snapshot(0);
        let mut view = ViewState {
            toggles: PresentationToggles {
                inactive_peek: Some(Default::default()),
                expanded_groups: std::collections::BTreeSet::from(["inactive".into()]),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut ui = UiState::default();
        paint(&mut view, &mut ui, &snapshot, 64);
        assert!(view.toggles.expanded_groups.contains("inactive"));
        let groups = std::sync::Arc::make_mut(&mut snapshot.worktree_groups);
        if removed {
            groups.pop();
        } else {
            groups.last_mut().unwrap().inactive = None;
        }
        paint(&mut view, &mut ui, &snapshot, 64);
        assert!(
            !view.toggles.expanded_groups.contains("inactive"),
            "removed={removed}"
        );
    }
}

#[test]
fn closed_inactive_section_drops_a_key_carried_from_an_active_group() {
    let (snapshot, _) = inactive_expansion_snapshot(0);
    let mut view = ViewState {
        toggles: PresentationToggles {
            expanded_groups: std::collections::BTreeSet::from(["inactive".into()]),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ui = UiState::default();
    paint(&mut view, &mut ui, &snapshot, 64);
    assert!(!view.toggles.expanded_groups.contains("inactive"));
    let roster = view.visible_roster(&snapshot);
    for id in ["done", "second"] {
        assert!(
            roster.ordinal_of_id(id).is_none(),
            "{id} drawn below the chip"
        );
    }
}

fn inactive_pages_snapshot() -> (SidebarSnapshot, PaneId) {
    let (mut snapshot, selected) = inactive_click_snapshot(0);
    let groups = std::sync::Arc::make_mut(&mut snapshot.worktree_groups);
    let template = groups.pop().unwrap();
    for index in 1..=25 {
        let mut group = template.clone();
        group.key = format!("old-{index:02}");
        group.label = group.key.clone();
        let row = &mut std::sync::Arc::make_mut(&mut group.rows)[0];
        row.id = group.key.clone();
        row.name = group.key.clone();
        row.last_activity = snapshot.now - Duration::from_secs(7200 + index * 60);
        row.pane.as_mut().unwrap().pane_id =
            PaneId::from_parts(MuxName::Zellij, format!("terminal_old_{index}"));
        groups.push(group);
    }
    (snapshot, selected)
}

fn inactive_frame(
    view: &ViewState,
    ui: &mut UiState,
    snapshot: &SidebarSnapshot,
    height: u16,
) -> Vec<String> {
    let theme = ui.theme(&snapshot.theme);
    render::compose_lines(snapshot, None, view, ui, theme.as_ref(), 54, height)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[test]
fn inactive_pages_keep_the_viewport_and_reset_on_close() {
    let (snapshot, selected) = inactive_pages_snapshot();
    let mut view = ViewState::default();
    let mut ui = UiState::default();
    reconcile_selection(&mut view, &snapshot, Some(selected.clone()));
    handle_key(KeyAction::ToggleInactive, &mut view, &mut ui, &snapshot);
    paint(&mut view, &mut ui, &snapshot, 40);
    for shown in [10, 20, 25] {
        let lines = inactive_frame(&view, &mut ui, &snapshot, 300);
        let text = lines.join("\n");
        for index in 1..=25 {
            assert_eq!(
                text.contains(&format!("old-{index:02}")),
                index <= shown,
                "{text}"
            );
        }
        assert_eq!(text.contains(" older"), shown < 25, "{text}");
        if shown == 25 {
            break;
        }
        let label = format!("+{} older", 25 - shown);
        view.scroll_offset = usize::MAX;
        view.request(ViewportIntent::Hold);
        paint(&mut view, &mut ui, &snapshot, 40);
        let offset = view.scroll_offset;
        let roster = ui.painted_roster.clone();
        let lines = inactive_frame(&view, &mut ui, &snapshot, 40);
        let line = lines.iter().position(|line| line.contains(&label)).unwrap();
        let outcome = handle_mouse_click(1, line as u16, &mut view, &mut ui, &snapshot);
        assert!(outcome.effects.is_empty());
        paint(&mut view, &mut ui, &snapshot, 40);
        assert_eq!(view.scroll_offset, offset);
        assert_eq!(view.selected_pane.as_ref(), Some(&selected));
        assert_eq!(ui.painted_roster, roster);
    }
    for _ in 0..2 {
        handle_key(KeyAction::ToggleInactive, &mut view, &mut ui, &snapshot);
        paint(&mut view, &mut ui, &snapshot, 40);
    }
    let text = inactive_frame(&view, &mut ui, &snapshot, 300).join("\n");
    assert!(
        text.contains("+15 older") && !text.contains("old-11"),
        "{text}"
    );
}

#[test]
fn closing_inactive_from_the_bottom_drops_its_expansions_and_reveals_the_chip() {
    let (snapshot, selected) = inactive_pages_snapshot();
    let mut view = ViewState {
        toggles: PresentationToggles {
            expanded_groups: std::collections::BTreeSet::from(["old-25".into()]),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ui = UiState::default();
    reconcile_selection(&mut view, &snapshot, Some(selected.clone()));
    handle_key(KeyAction::ToggleInactive, &mut view, &mut ui, &snapshot);
    paint(&mut view, &mut ui, &snapshot, 24);
    view.scroll_offset = usize::MAX;
    view.request(ViewportIntent::Hold);
    paint(&mut view, &mut ui, &snapshot, 24);
    assert!(
        ui.interactions
            .line_for_target(&HitTarget::ToggleInactive)
            .is_none()
    );
    handle_key(KeyAction::ToggleInactive, &mut view, &mut ui, &snapshot);
    paint(&mut view, &mut ui, &snapshot, 24);
    assert!(
        ui.interactions
            .line_for_target(&HitTarget::ToggleInactive)
            .is_some()
    );
    assert!(!view.toggles.expanded_groups.contains("old-25"));
    assert_eq!(view.selected_pane, Some(selected));
    assert!(view.scroll_offset <= ui.drawn_scroll_max.unwrap());
}
#[test]
fn folded_inactive_header_and_receipt_lines_expand_and_focus_first_member() {
    let (snapshot, selected) = inactive_expansion_snapshot(0);
    let mut results = Vec::new();
    for line_offset in 0..3 {
        let mut ui = render::ViewState {
            toggles: PresentationToggles {
                inactive_peek: Some(Default::default()),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pane_ui = UiState::default();
        reconcile_selection(&mut ui, &snapshot, Some(selected.clone()));
        assert!(ui.visible_roster(&snapshot).ordinal_of_id("done").is_none());
        let theme = pane_ui.theme(&snapshot.theme);
        let composed =
            render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
        let header = composed
            .lines
            .iter()
            .position(|line| line.to_string().contains("inactive-click"))
            .unwrap();
        pane_ui.interactions = composed.interactions;
        remember_roster(&mut ui, &mut pane_ui, &snapshot);
        let outcome = handle_mouse_click(
            0,
            (header + line_offset) as u16,
            &mut ui,
            &mut pane_ui,
            &snapshot,
        );
        assert!(ui.toggles.expanded_groups.contains("inactive"));
        results.push((
            outcome,
            ui.selected_pane.clone(),
            ui.browse.map(|browse| browse.pane),
        ));
    }
    let first = PaneId::from_parts(MuxName::Zellij, "terminal_done");
    assert_eq!(
        results,
        vec![
            (
                InputOutcome {
                    redraw: true,
                    effects: vec![InputEffect::Focus(first.clone())]
                },
                Some(first.clone()),
                Some(first)
            );
            3
        ]
    );
}

#[test]
fn folded_inactive_receipt_member_and_separator_clicks_focus_their_targets() {
    let (snapshot, selected) = inactive_expansion_snapshot(0);
    assert!(
        snapshot
            .rows()
            .find(|row| row.id == "second")
            .unwrap()
            .pane
            .is_some()
    );
    for (column, member) in [(13, "second"), (12, "done")] {
        let mut ui = render::ViewState {
            toggles: PresentationToggles {
                inactive_peek: Some(Default::default()),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pane_ui = UiState::default();
        reconcile_selection(&mut ui, &snapshot, Some(selected.clone()));
        let theme = pane_ui.theme(&snapshot.theme);
        let composed =
            render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
        let receipt = composed
            .lines
            .iter()
            .position(|line| line.to_string().starts_with(" ▸ ✓ claude  ✓ claude"))
            .expect("both member chips fit at width 54");
        pane_ui.interactions = composed.interactions;
        remember_roster(&mut ui, &mut pane_ui, &snapshot);
        let expected = PaneId::from_parts(MuxName::Zellij, format!("terminal_{member}"));
        assert_eq!(
            handle_mouse_click(column, receipt as u16, &mut ui, &mut pane_ui, &snapshot),
            InputOutcome {
                redraw: true,
                effects: vec![InputEffect::Focus(expected.clone())],
            }
        );
        assert!(ui.toggles.expanded_groups.contains("inactive"));
        assert_eq!(ui.selected_pane, Some(expected));
        assert_eq!(ui.revealed_row(), Some(member));
        assert!(ui.toggles.inactive_peek.is_some());
    }
}

#[test]
fn folded_inactive_receipt_member_without_a_pane_expands_without_focus() {
    let (mut snapshot, selected) = inactive_expansion_snapshot(0);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
            .last_mut()
            .unwrap()
            .rows,
    )[1]
    .pane = None;
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            inactive_peek: Some(Default::default()),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    reconcile_selection(&mut ui, &snapshot, Some(selected.clone()));
    let theme = pane_ui.theme(&snapshot.theme);
    let composed = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    let receipt = composed
        .lines
        .iter()
        .position(|line| line.to_string().starts_with(" ▸ ✓ claude  ✓ claude"))
        .expect("both member chips fit at width 54");
    pane_ui.interactions = composed.interactions;
    remember_roster(&mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        handle_mouse_click(13, receipt as u16, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome::redraw()
    );
    assert!(ui.toggles.expanded_groups.contains("inactive"));
    assert_eq!(ui.selected_pane, Some(selected));
    assert_eq!(ui.revealed_row(), None);
    assert!(ui.toggles.inactive_peek.is_some());
}

#[test]
fn folded_inactive_click_without_first_members_pane_expands_without_focus() {
    let (mut snapshot, selected) = inactive_expansion_snapshot(0);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
            .last_mut()
            .unwrap()
            .rows,
    )[0]
    .pane = None;
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            inactive_peek: Some(Default::default()),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    reconcile_selection(&mut ui, &snapshot, Some(selected.clone()));
    pane_ui.interactions = render::FrameInteractions::from_parts(
        Vec::new(),
        vec![render::HitRegion::whole_line(
            0,
            HitTarget::ExpandGroup {
                key: "inactive".into(),
                row: "done".into(),
            },
        )],
    );
    assert_eq!(
        handle_mouse_click(1, 0, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome::redraw()
    );
    assert!(ui.toggles.expanded_groups.contains("inactive"));
    assert_eq!(ui.selected_pane, Some(selected));
    assert_eq!(ui.revealed_row(), None);
}

#[test]
fn stale_folded_target_keeps_an_already_expanded_group_open() {
    let (snapshot, _) = inactive_expansion_snapshot(0);
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            expanded_groups: std::collections::BTreeSet::from(["inactive".into()]),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState {
        interactions: render::FrameInteractions::from_parts(
            Vec::new(),
            vec![render::HitRegion::whole_line(
                0,
                HitTarget::ExpandGroup {
                    key: "inactive".into(),
                    row: "done".into(),
                },
            )],
        ),
        ..Default::default()
    };
    assert_eq!(
        handle_mouse_click(1, 0, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome {
            redraw: true,
            effects: vec![InputEffect::Focus(PaneId::from_parts(
                MuxName::Zellij,
                "terminal_done"
            ))],
        }
    );
    assert!(ui.toggles.expanded_groups.contains("inactive"));
}

#[test]
fn folded_header_on_viewports_last_line_reveals_focused_member() {
    let (snapshot, selected) = inactive_expansion_snapshot(6);
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            inactive_peek: Some(Default::default()),
            ..Default::default()
        },
        ..Default::default()
    };
    ui.request(ViewportIntent::Hold);
    let mut pane_ui = UiState::default();
    reconcile_selection(&mut ui, &snapshot, Some(selected));
    let theme = pane_ui.theme(&snapshot.theme);
    let full = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 128);
    let header = full
        .lines
        .iter()
        .position(|line| line.to_string().contains("inactive-click"))
        .unwrap();
    let height = (header + 1 + full.bottom_height) as u16;
    paint(&mut ui, &mut pane_ui, &snapshot, height);
    assert!(pane_ui.interactions.target_at(0, header as u16).is_some());
    handle_mouse_click(0, header as u16, &mut ui, &mut pane_ui, &snapshot);
    paint(&mut ui, &mut pane_ui, &snapshot, height);
    let member = ui.visible_roster(&snapshot).ordinal_of_id("done").unwrap();
    assert!(
        pane_ui.interactions.line_for_row(member).is_some(),
        "the focused card must enter the viewport after unfolding"
    );
}

#[test]
fn inactive_click_keeps_viewport_when_first_receipt_already_fits() {
    let (mut snapshot, _) = inactive_click_snapshot(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups).remove(0);
    let mut ui = render::ViewState {
        ..Default::default()
    };
    ui.request(ViewportIntent::Hold);
    let mut pane_ui = UiState::default();
    paint(&mut ui, &mut pane_ui, &snapshot, 24);
    assert_eq!(ui.scroll_offset, 0);
    let (column, line) = pane_ui
        .interactions
        .line_for_target(&HitTarget::ToggleInactive)
        .unwrap();
    handle_mouse_click(column, line, &mut ui, &mut pane_ui, &snapshot);
    paint(&mut ui, &mut pane_ui, &snapshot, 24);
    assert_eq!(ui.scroll_offset, 0);
    assert_eq!(pane_ui.drawn_scroll_max, Some(0));
    assert_eq!(
        pane_ui
            .interactions
            .line_for_target(&HitTarget::ToggleInactive),
        Some((column, line))
    );
}

#[test]
fn inactive_click_pins_chip_when_receipt_outgrows_viewport() {
    let (snapshot, selected) = inactive_click_snapshot(6);
    let mut ui = render::ViewState {
        scroll_offset: usize::MAX,
        ..Default::default()
    };
    ui.request(ViewportIntent::Hold);
    let mut pane_ui = UiState::default();
    reconcile_selection(&mut ui, &snapshot, Some(selected));
    let theme = pane_ui.theme(&snapshot.theme);
    let frame = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 24);
    let height = (frame.top_height + frame.bottom_height + 4) as u16;
    paint(&mut ui, &mut pane_ui, &snapshot, height);
    let (column, line) = pane_ui
        .interactions
        .line_for_target(&HitTarget::ToggleInactive)
        .unwrap();
    handle_mouse_click(column, line, &mut ui, &mut pane_ui, &snapshot);
    paint(&mut ui, &mut pane_ui, &snapshot, height);
    let (_, chip) = pane_ui
        .interactions
        .line_for_target(&HitTarget::ToggleInactive)
        .unwrap();
    assert_eq!(usize::from(chip), pane_ui.scroll_zone_top);
    let painted = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, height);
    assert_eq!(
        painted.top_height + painted.bottom_height + 4,
        usize::from(height),
        "the scroll zone must stay 4 rows, shorter than chip plus receipt"
    );
}

#[test]
fn more_line_click_toggles_group_expansion_and_ordinals_stay_in_lockstep() {
    let ws = workspace();
    let panes = (0..9)
        .map(|index| pane(&format!("terminal_{index}"), "tab_0"))
        .collect::<Vec<_>>();
    let snapshot = snapshot_with_panes(&ws, panes);
    let group_key = snapshot.worktree_groups[0].key.clone();
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    let theme = pane_ui.theme(&snapshot.theme);
    let composed = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    pane_ui.interactions = composed.interactions;
    assert_eq!(
        roster_len(&snapshot, &BodyLens::default(), &ui.toggles.expanded_groups),
        6,
        "collapsed body exposes the capped row ordinals"
    );
    let (_, more_line) = pane_ui
        .interactions
        .line_for_target(&HitTarget::ToggleGroup(group_key.clone()))
        .expect("more hit");

    let outcome = handle_mouse_click(0, more_line, &mut ui, &mut pane_ui, &snapshot);

    assert_eq!(outcome, InputOutcome::redraw());
    assert!(ui.toggles.expanded_groups.contains(&group_key));
    assert_eq!(ui.scroll_offset, 0);
    assert_eq!(
        roster_len(&snapshot, &BodyLens::default(), &ui.toggles.expanded_groups),
        9,
        "expanded body exposes every row ordinal"
    );

    let theme = pane_ui.theme(&snapshot.theme);
    let expanded = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    let mut ordinals = (0..expanded.interactions.line_count())
        .filter_map(|line| expanded.interactions.row_at_line(line))
        .collect::<Vec<_>>();
    ordinals.dedup();
    assert_eq!(ordinals, (0..9).collect::<Vec<_>>());

    pane_ui.interactions = expanded.interactions;
    let (_, less_line) = pane_ui
        .interactions
        .line_for_target(&HitTarget::ToggleGroup(group_key.clone()))
        .expect("less hit");
    let outcome = handle_mouse_click(0, less_line, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::redraw());
    assert!(!ui.toggles.expanded_groups.contains(&group_key));
}

#[test]
fn more_unfold_survives_focus_entering_and_leaving_the_capped_tail() {
    let panes = (0..7)
        .map(|index| pane(&format!("terminal_{index}"), "tab_0"))
        .collect();
    let mut snapshot = snapshot_with_panes(&workspace(), panes);
    let group_key = snapshot.worktree_groups[0].key.clone();
    let mut view = ViewState::default();
    let mut ui = UiState::default();
    paint(&mut view, &mut ui, &snapshot, 64);
    let target = HitTarget::ToggleGroup(group_key.clone());
    let (column, line) = ui.interactions.line_for_target(&target).unwrap();
    handle_mouse_click(column, line, &mut view, &mut ui, &snapshot);

    snapshot.focused_pane = Some(PaneId::from_parts(MuxName::Zellij, "terminal_6"));
    paint(&mut view, &mut ui, &snapshot, 64);
    assert!(
        view.toggles.expanded_groups.contains(&group_key),
        "focus on the only calm overflow row must not erase an unfold"
    );

    snapshot.focused_pane = Some(PaneId::from_parts(MuxName::Zellij, "terminal_0"));
    paint(&mut view, &mut ui, &snapshot, 64);
    assert!(view.toggles.expanded_groups.contains(&group_key));
    assert_eq!(view.visible_roster(&snapshot).len(), 7);
    for ordinal in 0..7 {
        assert!(ui.interactions.line_for_row(ordinal).is_some());
    }
    let text = inactive_frame(&view, &mut ui, &snapshot, 64).join("\n");
    assert!(text.contains("− less"), "{text}");
}

#[test]
fn process_only_inactive_group_keeps_its_more_unfold_below_the_closed_chip() {
    let panes = (0..7)
        .map(|index| pane(&format!("terminal_{index}"), "tab_0"))
        .collect();
    let mut snapshot = snapshot_with_panes(&workspace(), panes);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].inactive =
        Some(crate::store::snapshot::SidebarInactive::Landed);
    let group_key = snapshot.worktree_groups[0].key.clone();
    let mut view = ViewState::default();
    let mut ui = UiState::default();
    paint(&mut view, &mut ui, &snapshot, 64);
    let target = HitTarget::ToggleGroup(group_key.clone());
    let (column, line) = ui.interactions.line_for_target(&target).unwrap();
    handle_mouse_click(column, line, &mut view, &mut ui, &snapshot);

    paint(&mut view, &mut ui, &snapshot, 64);
    assert!(view.toggles.expanded_groups.contains(&group_key));
    let text = inactive_frame(&view, &mut ui, &snapshot, 64).join("\n");
    assert!(text.contains("− less"), "{text}");
}

#[test]
fn more_unfold_drops_when_the_tail_is_unread_or_non_idle() {
    for unread in [true, false] {
        let panes = (0..7)
            .map(|index| pane(&format!("terminal_{index}"), "tab_0"))
            .collect();
        let mut snapshot = snapshot_with_panes(&workspace(), panes);
        let group_key = snapshot.worktree_groups[0].key.clone();
        let mut view = ViewState {
            toggles: PresentationToggles {
                expanded_groups: std::collections::BTreeSet::from([group_key.clone()]),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut ui = UiState::default();
        paint(&mut view, &mut ui, &snapshot, 64);
        assert!(view.toggles.expanded_groups.contains(&group_key));
        let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
        let tail = &mut std::sync::Arc::make_mut(&mut group.rows)[6];
        tail.unread = unread;
        if !unread {
            tail.card = crate::store::snapshot::RowCard::Agent(Default::default());
            tail.as_agent_mut().unwrap().status = crate::agents::AgentStatus::Running;
        }
        paint(&mut view, &mut ui, &snapshot, 64);
        assert!(
            !view.toggles.expanded_groups.contains(&group_key),
            "unread={unread}"
        );
    }
}

#[test]
fn group_toggle_preserves_the_wheel_offset() {
    let ws = workspace();
    let selected = PaneId::from_parts(MuxName::Zellij, "terminal_0");
    let panes = (0..9)
        .map(|index| pane(&format!("terminal_{index}"), "tab_0"))
        .collect::<Vec<_>>();
    let snapshot = snapshot_with_panes(&ws, panes);
    let group_key = snapshot.worktree_groups[0].key.clone();
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    reconcile_selection(&mut ui, &snapshot, Some(selected.clone()));
    let theme = pane_ui.theme(&snapshot.theme);
    pane_ui.interactions =
        render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64).interactions;
    handle_scroll(true, &mut ui, &mut pane_ui);
    let offset = ui.scroll_offset;
    let (_, more_line) = pane_ui
        .interactions
        .line_for_target(&HitTarget::ToggleGroup(group_key.clone()))
        .expect("more hit");

    handle_mouse_click(0, more_line, &mut ui, &mut pane_ui, &snapshot);

    assert!(ui.toggles.expanded_groups.contains(&group_key));
    assert_eq!(ui.scroll_offset, offset);
    paint(&mut ui, &mut pane_ui, &snapshot, 13);
    assert_eq!(
        ui.scroll_offset, offset,
        "the selection above does not pull the toggle viewport"
    );
}

#[test]
fn group_toggle_preserves_the_viewport_through_a_selection_fold() {
    let ws = workspace();
    let selected = PaneId::from_parts(MuxName::Zellij, "terminal_0");
    let next = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let panes = (0..9)
        .map(|index| pane(&format!("terminal_{index}"), "tab_0"))
        .collect::<Vec<_>>();
    let snapshot = snapshot_with_panes(&ws, panes);
    let group_key = snapshot.worktree_groups[0].key.clone();
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    reconcile_selection(&mut ui, &snapshot, Some(selected.clone()));
    let theme = pane_ui.theme(&snapshot.theme);
    pane_ui.interactions =
        render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64).interactions;
    let (_, more_line) = pane_ui
        .interactions
        .line_for_target(&HitTarget::ToggleGroup(group_key))
        .expect("more hit");

    handle_mouse_click(0, more_line, &mut ui, &mut pane_ui, &snapshot);

    paint(&mut ui, &mut pane_ui, &snapshot, 64);
    assert_eq!(ui.scroll_offset, 0);
    reconcile_selection(&mut ui, &snapshot, Some(next));
    paint(&mut ui, &mut pane_ui, &snapshot, 64);
    assert_eq!(ui.scroll_offset, 0);
}

#[test]
fn collapsing_the_selected_group_preserves_the_viewport_with_no_selection() {
    let ws = workspace();
    let selected = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let mut snapshot = snapshot_with_panes(
        &ws,
        vec![pane("terminal_0", "tab_0"), pane("terminal_1", "tab_0")],
    );
    for row in std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    ) {
        row.card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::default());
    }
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].inactive =
        Some(crate::store::snapshot::SidebarInactive::Landed);
    let group_key = snapshot.worktree_groups[0].key.clone();
    let mut ui = render::ViewState {
        baseline_pane: Some(selected.clone()),
        browse: Some(browse(&selected, Some(&selected))),
        toggles: PresentationToggles {
            expanded_groups: std::collections::BTreeSet::from([group_key.clone()]),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    reconcile_selection(&mut ui, &snapshot, Some(selected.clone()));
    assert_eq!(ui.selected_pane, Some(selected.clone()));
    let theme = pane_ui.theme(&snapshot.theme);
    pane_ui.interactions =
        render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64).interactions;
    let (_, header_line) = pane_ui
        .interactions
        .line_for_target(&HitTarget::ToggleGroup(group_key.clone()))
        .expect("inactive group header hit");

    assert_eq!(
        handle_mouse_click(0, header_line, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome::redraw()
    );

    assert!(!ui.toggles.expanded_groups.contains(&group_key));
    assert_eq!(ui.selected_pane, None);
    paint(&mut ui, &mut pane_ui, &snapshot, 64);
    assert_eq!(ui.scroll_offset, 0);
    reconcile_selection(&mut ui, &snapshot, Some(selected));
    assert_eq!(ui.selected_pane, None);
    paint(&mut ui, &mut pane_ui, &snapshot, 64);
    assert_eq!(ui.scroll_offset, 0);
}

#[test]
fn row_click_selects_and_browses_before_focus_confirmation() {
    let ws = workspace();
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let snapshot = snapshot_with_panes(
        &ws,
        vec![pane("terminal_1", "tab_0"), pane("terminal_2", "tab_0")],
    );

    let mut ui = render::ViewState {
        selected_index: Some(0),
        animation_phase: 0,
        toggles: PresentationToggles {
            help_visible: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState {
        interactions: interactions_for(&snapshot, 0),
        ..Default::default()
    };
    remember_roster(&mut ui, &mut pane_ui, &snapshot);
    let row1 = pane_ui.interactions.line_for_row(1).unwrap();
    let outcome = handle_mouse_click(1, screen_row_for(row1), &mut ui, &mut pane_ui, &snapshot);
    assert!(outcome.redraw, "the click itself paints the new selection");
    assert_eq!(outcome.effects, vec![InputEffect::Focus(target.clone())]);
    assert_eq!(ui.selected_index, Some(1));
    assert_eq!(ui.selected_pane, Some(target.clone()));
    assert_eq!(ui.browse.as_ref().map(|browse| &browse.pane), Some(&target));
}

#[test]
fn slot_and_last_keys_select_through_the_reducer_and_refuse_into_the_notice() {
    let ws = workspace();
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let mut snapshot = snapshot_with_panes(
        &ws,
        vec![pane("terminal_2", "tab_0"), pane("terminal_1", "tab_0")],
    );

    // Birth slot 2 is the first visible row, even when a lens hides it.
    let groups = std::sync::Arc::make_mut(&mut snapshot.worktree_groups);
    std::sync::Arc::make_mut(&mut groups[0].rows).reverse();
    let mut ui = ViewState::default();
    ui.toggles.make_up_filter.query = Some("no matches".into());
    let mut pane_ui = UiState::default();
    let outcome = handle_key(KeyAction::Slot(2), &mut ui, &mut pane_ui, &snapshot);
    assert!(outcome.redraw);
    assert_eq!(outcome.effects, vec![InputEffect::Focus(target.clone())]);
    assert_eq!(ui.selected_index, None, "the lens hides the slot's row");
    assert_eq!(ui.selected_pane, Some(target.clone()), "the slot selects");
    assert_eq!(ui.notice, None);

    // An empty slot refuses into the pane notice.
    let outcome = handle_key(KeyAction::Slot(9), &mut ui, &mut pane_ui, &snapshot);
    assert!(outcome.effects.is_empty());
    assert_eq!(
        ui.notice,
        Some(PaneNotice::Refused(PaneRefusal::SlotEmpty(9)))
    );
    assert_eq!(ui.notice.as_ref().unwrap().chip_text(), "slot 9 empty");

    // Tab with no previous card, then with one that left the room.
    let outcome = handle_key(KeyAction::LastCard, &mut ui, &mut pane_ui, &snapshot);
    assert!(outcome.effects.is_empty());
    assert_eq!(
        ui.notice,
        Some(PaneNotice::Refused(PaneRefusal::NoPreviousCard))
    );
    assert_eq!(ui.notice.as_ref().unwrap().chip_text(), "no previous card");
    ui.previous_card = Some(PaneId::from_parts(MuxName::Zellij, "terminal_gone"));
    handle_key(KeyAction::LastCard, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        ui.notice,
        Some(PaneNotice::Refused(PaneRefusal::PreviousCardLeft))
    );
    assert_eq!(
        ui.notice.as_ref().unwrap().chip_text(),
        "previous card left"
    );
    let other = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    ui.previous_card = Some(other.clone());
    let outcome = handle_key(KeyAction::LastCard, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome.effects, vec![InputEffect::Focus(other.clone())]);
    assert_eq!(ui.selected_pane, Some(other));
    assert_eq!(ui.notice, None, "the next key cleared the notice");

    // Enter focuses the selected pane and reads, never writes, the selection.
    let mut ui = render::ViewState {
        selected_index: Some(1),
        selected_pane: Some(target.clone()),
        animation_phase: 0,
        toggles: PresentationToggles {
            help_visible: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    let outcome = handle_key(KeyAction::Enter, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::focus(target.clone()));
    assert_eq!(ui.selected_index, Some(1));
    assert_eq!(
        ui.selected_pane,
        Some(target.clone()),
        "Enter reads, never writes"
    );

    // With nothing selected there is no target and nothing happens.
    ui.selected_pane = None;
    ui.selected_index = None;
    let outcome = handle_key(KeyAction::Enter, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::default());

    // The inbox keys triage to the next attention row, firing focus without
    // selecting. With one attention row, `n` (forward) and `N` (reverse) both
    // land on it.
    let mut snapshot = snapshot_with_panes(
        &ws,
        vec![pane("terminal_1", "tab_0"), pane("terminal_2", "tab_0")],
    );
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1]
    .name = "claude".to_owned();
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1]
    .card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::new(
        crate::store::snapshot::AgentCard {
            status: crate::agents::AgentStatus::Waiting,
            phase: crate::agents::TurnPhase::Idle,
            ..crate::store::snapshot::AgentCard::default()
        },
    ));
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    let outcome = handle_key(KeyAction::SearchNext, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::focus(target.clone()));
    assert_eq!(ui.selected_index, None, "the triage key moves no selection");
    assert_eq!(ui.selected_pane, None);

    let outcome = handle_key(KeyAction::SearchPrev, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        outcome,
        InputOutcome::focus(target),
        "N walks the inbox in reverse"
    );
    assert_eq!(
        ui.selected_index, None,
        "the reverse triage key moves no selection"
    );
}
#[test]
fn arrow_key_reports_immediate_ui_change() {
    let ws = workspace();
    let snapshot = snapshot_with_panes(
        &ws,
        vec![pane("terminal_1", "tab_0"), pane("terminal_2", "tab_0")],
    );
    let mut ui = render::ViewState {
        selected_index: Some(0),
        animation_phase: 0,
        toggles: PresentationToggles {
            help_visible: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();

    let outcome = handle_key(KeyAction::Down, &mut ui, &mut pane_ui, &snapshot);

    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(ui.selected_index, Some(1));
    assert!(ui.browse.is_some(), "an arrow begins a browse pick");
}
#[test]
fn worktree_keys_browse_to_neighboring_worktree_heads() {
    let ws = workspace();
    let snapshot = filterable_snapshot(&ws);
    let feature = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let main = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let mut ui = render::ViewState {
        selected_index: Some(0),
        selected_pane: Some(main.clone()),
        baseline_pane: Some(main.clone()),
        ..Default::default()
    };
    let mut pane_ui = UiState::default();

    let outcome = handle_key(KeyAction::WorktreeDown, &mut ui, &mut pane_ui, &snapshot);

    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(ui.selected_index, Some(2));
    assert_eq!(ui.selected_pane, Some(feature));
    assert!(ui.browse.is_some(), "a worktree jump is a browse pick");

    let outcome = handle_key(KeyAction::WorktreeDown, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::default(), "no wrap at the end");
    assert_eq!(ui.selected_index, Some(2));

    let outcome = handle_key(KeyAction::WorktreeUp, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(ui.selected_index, Some(0));
    assert_eq!(ui.selected_pane, Some(main));
}
#[test]
fn dismiss_key_requests_alert_dismissal() {
    let ws = workspace();
    let snapshot = snapshot_with_panes(&ws, vec![pane("terminal_1", "tab_0")]);
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();

    let outcome = handle_key(KeyAction::Cancel, &mut ui, &mut pane_ui, &snapshot);

    assert_eq!(outcome, InputOutcome::dismiss());
    assert_eq!(outcome.effects, vec![InputEffect::DismissAlert]);
    assert!(outcome.redraw);
    // Dismiss never moves the selection.
    assert_eq!(ui.selected_index, None);
}

#[test]
fn wheel_scroll_clamps_to_the_drawn_range_before_reversing() {
    let mut ui = ViewState::default();
    let mut pane_ui = UiState {
        drawn_scroll_max: Some(5),
        ..Default::default()
    };
    for _ in 0..4 {
        handle_scroll(true, &mut ui, &mut pane_ui);
        assert!(ui.scroll_offset <= 5);
    }
    assert_eq!(ui.scroll_offset, 5);
    handle_scroll(false, &mut ui, &mut pane_ui);
    assert_eq!(ui.scroll_offset, 5 - SCROLL_STEP);
}

#[test]
fn wheel_scroll_steps_the_offset_without_moving_selection() {
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();

    let outcome = handle_scroll(true, &mut ui, &mut pane_ui);

    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(ui.scroll_offset, SCROLL_STEP);
    assert_eq!(
        ui.selected_index, None,
        "the wheel never moves the selection"
    );

    handle_scroll(true, &mut ui, &mut pane_ui);
    assert_eq!(ui.scroll_offset, 2 * SCROLL_STEP);

    // Scrolling back above the top clamps at zero rather than wrapping.
    handle_scroll(false, &mut ui, &mut pane_ui);
    handle_scroll(false, &mut ui, &mut pane_ui);
    handle_scroll(false, &mut ui, &mut pane_ui);
    assert_eq!(ui.scroll_offset, 0);
}

#[test]
fn banner_without_a_lead_falls_back_to_top_without_focusing() {
    let ws = workspace();
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let snapshot = snapshot_with_panes(&ws, vec![pane("terminal_1", "tab_0")]);
    let mut ui = render::ViewState {
        scroll_offset: 42,
        selected_pane: Some(target),
        ..Default::default()
    };
    let mut pane_ui = UiState {
        interactions: render::FrameInteractions::from_parts(
            vec![None; 3],
            vec![render::HitRegion::whole_line(2, HitTarget::UnreadBanner)],
        ),
        ..Default::default()
    };

    let outcome = handle_mouse_click(0, 2, &mut ui, &mut pane_ui, &snapshot);

    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(ui.scroll_offset, 0);
    paint(&mut ui, &mut pane_ui, &snapshot, 20);
    assert_eq!(ui.scroll_offset, 0);
    assert_eq!(outcome.effects, Vec::new());
}

#[test]
fn banner_reveals_the_frozen_lead_where_it_sits_without_changing_selection() {
    let ws = workspace();
    let mut snapshot = snapshot_with_panes(
        &ws,
        (0..24)
            .map(|index| pane(&format!("terminal_{index}"), "tab_0"))
            .collect(),
    );
    let agent = clickable_block_snapshot(&ws).worktree_groups[0].rows[0].clone();
    let rows = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    );
    rows[1].card = agent.card.clone();
    rows[18].card = agent.card;
    rows[18].as_agent_mut().unwrap().status = crate::agents::AgentStatus::Waiting;
    rows[18].unread = true;
    let selected = pane_of(&snapshot, 0);
    let mut ui = render::ViewState {
        freeze: Some(render::LayoutFreeze {
            frozen: Default::default(),
            armed_ms: 1,
        }),
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    ui.toggles
        .expanded_groups
        .insert(snapshot.worktree_groups[0].key.clone());
    reconcile_selection(&mut ui, &snapshot, Some(selected.clone()));
    paint(&mut ui, &mut pane_ui, &snapshot, 18);
    assert!(pane_ui.interactions.line_for_row(18).is_none());
    let (column, row) = pane_ui
        .interactions
        .line_for_target(&HitTarget::UnreadBanner)
        .unwrap();
    assert_eq!(
        handle_mouse_click(column, row, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome::redraw()
    );
    paint(&mut ui, &mut pane_ui, &snapshot, 18);
    assert!(
        pane_ui.interactions.line_for_row(18).is_some(),
        "reveal the lead, not producer rank zero"
    );
    assert!(ui.scroll_offset > 0);
    assert_eq!(ui.selected_pane, Some(selected.clone()));
    assert_eq!(ui.revealed_row(), None, "one draw consumes the reveal");

    ui.toggles.make_up_filter =
        BodyLens::from(BodyFilter::Status(crate::agents::AgentStatus::Running));
    paint(&mut ui, &mut pane_ui, &snapshot, 18);
    let (column, row) = pane_ui
        .interactions
        .line_for_target(&HitTarget::UnreadBanner)
        .unwrap();
    ui.scroll_offset = 42;
    assert_eq!(
        handle_mouse_click(column, row, &mut ui, &mut pane_ui, &snapshot),
        InputOutcome::redraw()
    );
    assert_eq!(
        ui.scroll_offset, 0,
        "a filter-hidden full-roster lead falls back to top"
    );
    assert_eq!(ui.selected_pane, Some(selected));
    paint(&mut ui, &mut pane_ui, &snapshot, 18);
    assert_eq!(ui.revealed_row(), None);
}
#[test]
fn only_own_input_ends_the_wheel_peek_on_selection_change() {
    let ws = workspace();
    let first = PaneId::from_parts(MuxName::Zellij, "terminal_0");
    let second = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let snapshot = snapshot_with_panes(
        &ws,
        (0..20)
            .map(|index| pane(&format!("terminal_{index}"), "tab_0"))
            .collect(),
    );
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    ui.toggles
        .expanded_groups
        .insert(snapshot.worktree_groups[0].key.clone());
    reconcile_selection(&mut ui, &snapshot, Some(first.clone()));
    paint(&mut ui, &mut pane_ui, &snapshot, 14);
    for _ in 0..4 {
        handle_scroll(true, &mut ui, &mut pane_ui);
    }
    paint(&mut ui, &mut pane_ui, &snapshot, 14);
    ui.frame_ms = crate::sidebar_pane::render::FrameTime::from_millis(100);
    paint(&mut ui, &mut pane_ui, &snapshot, 14);
    let offset = ui.scroll_offset;

    // An unchanged selection keeps the peek.
    reconcile_selection(&mut ui, &snapshot, Some(first));
    paint(&mut ui, &mut pane_ui, &snapshot, 14);
    assert_eq!(
        ui.scroll_offset, offset,
        "unchanged selection leaves the peek alone"
    );

    // A native focus move keeps the peek; only this sidebar's input reveals.
    let peek = pane_ui.painted_rows.clone();
    reconcile_selection(&mut ui, &snapshot, Some(second));
    paint(&mut ui, &mut pane_ui, &snapshot, 14);
    assert_eq!(pane_ui.painted_rows, peek);
    ui.request(ViewportIntent::OwnInput);
    paint(&mut ui, &mut pane_ui, &snapshot, 14);
    assert!(ui.scroll_offset < offset);
    assert!(pane_ui.interactions.line_for_row(1).is_some());
}
#[test]
fn arrow_browse_reveals_an_offscreen_pick() {
    let ws = workspace();
    let snapshot = snapshot_with_panes(
        &ws,
        vec![pane("terminal_1", "tab_0"), pane("terminal_2", "tab_0")],
    );
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    handle_scroll(true, &mut ui, &mut pane_ui);

    handle_key(KeyAction::Down, &mut ui, &mut pane_ui, &snapshot);

    paint(&mut ui, &mut pane_ui, &snapshot, 20);
    assert!(
        pane_ui
            .interactions
            .line_for_row(ui.selected_index.unwrap())
            .is_some()
    );
}
#[test]
fn help_key_opens_without_touching_the_viewport() {
    let ws = workspace();
    let snapshot = snapshot_with_panes(&ws, vec![pane("terminal_1", "tab_0")]);
    let mut ui = render::ViewState {
        scroll_offset: 6,
        ..Default::default()
    };
    ui.request(ViewportIntent::Hold);
    let mut pane_ui = UiState::default();

    handle_key(KeyAction::Help, &mut ui, &mut pane_ui, &snapshot);

    assert!(ui.toggles.help_visible);
    assert_eq!(ui.scroll_offset, 6);
}

#[test]
fn other_key_is_noop_when_help_is_closed() {
    let ws = workspace();
    let snapshot = snapshot_with_panes(&ws, vec![pane("terminal_1", "tab_0")]);
    let mut ui = render::ViewState {
        selected_index: Some(1),
        scroll_offset: 6,
        ..Default::default()
    };
    let mut pane_ui = UiState::default();

    let outcome = handle_key(KeyAction::Other, &mut ui, &mut pane_ui, &snapshot);

    assert_eq!(outcome, InputOutcome::default());
    assert_eq!(ui.selected_index, Some(1));
    assert_eq!(ui.scroll_offset, 6);
}

#[test]
fn top_and_bottom_keys_browse_to_the_ends() {
    let ws = workspace();
    let snapshot = snapshot_with_panes(
        &ws,
        vec![
            pane("terminal_1", "tab_0"),
            pane("terminal_2", "tab_0"),
            pane("terminal_3", "tab_0"),
        ],
    );
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();

    // G jumps to the last visible row as a browse pick — selection only.
    let outcome = handle_key(KeyAction::Bottom, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(ui.selected_index, Some(2));
    assert_eq!(outcome.effects, Vec::new(), "the end jump never focuses");
    assert!(ui.browse.is_some(), "G begins a browse pick");

    // G again at the bottom is a no-op.
    let outcome = handle_key(KeyAction::Bottom, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::default());

    // g jumps back to the first row.
    let outcome = handle_key(KeyAction::Top, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(ui.selected_index, Some(0));
}

#[test]
fn screen_edge_keys_browse_to_the_painted_window_edges() {
    let ws = workspace();
    let panes = (1..=12)
        .map(|index| pane(&format!("terminal_{index}"), "tab_0"))
        .collect();
    let snapshot = snapshot_with_panes(&ws, panes);
    let mut ui = render::ViewState {
        scroll_offset: 3,
        ..Default::default()
    };
    ui.request(ViewportIntent::Hold);
    ui.toggles
        .expanded_groups
        .insert(snapshot.worktree_groups[0].key.clone());
    let mut pane_ui = UiState::default();
    paint(&mut ui, &mut pane_ui, &snapshot, 20);
    let (first, last) = pane_ui.interactions.visible_row_span().unwrap();
    assert!(
        first > 0 && last < 11 && last > first + 1,
        "{first}..={last}"
    );
    ui.selected_index = Some(first + 1);

    let outcome = handle_key(KeyAction::ScreenTop, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(ui.selected_index, Some(first));
    assert_eq!(ui.selected_pane, Some(pane_of(&snapshot, first)));
    assert!(ui.browse.is_some(), "screen-edge jump is a browse pick");

    let outcome = handle_key(KeyAction::ScreenBottom, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(ui.selected_index, Some(last));
    assert_eq!(ui.selected_pane, Some(pane_of(&snapshot, last)));
}

#[test]
fn page_keys_step_by_whole_and_half_visible_row_counts_and_clamp() {
    let ws = workspace();
    let snapshot = snapshot_with_panes(
        &ws,
        vec![
            pane("terminal_1", "tab_0"),
            pane("terminal_2", "tab_0"),
            pane("terminal_3", "tab_0"),
            pane("terminal_4", "tab_0"),
            pane("terminal_5", "tab_0"),
            pane("terminal_6", "tab_0"),
        ],
    );
    let mut ui = render::ViewState {
        selected_index: Some(1),
        ..Default::default()
    };
    let mut pane_ui = UiState {
        interactions: render::FrameInteractions::from_parts(
            vec![None, Some(1), Some(2), Some(3), None],
            Vec::new(),
        ),
        ..Default::default()
    };

    let outcome = handle_key(KeyAction::PageDown, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(ui.selected_index, Some(4));
    assert_eq!(
        ui.selected_pane,
        Some(PaneId::from_parts(MuxName::Zellij, "terminal_5"))
    );

    let outcome = handle_key(KeyAction::PageUp, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(ui.selected_index, Some(1));

    ui.selected_index = Some(4);
    let outcome = handle_key(KeyAction::PageDown, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(
        ui.selected_index,
        Some(5),
        "page down clamps at the last row"
    );

    let outcome = handle_key(KeyAction::PageDown, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::default(), "already at bottom");

    let outcome = handle_key(KeyAction::PageUp, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(ui.selected_index, Some(2));

    let outcome = handle_key(KeyAction::PageUp, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::redraw());
    assert_eq!(
        ui.selected_index,
        Some(0),
        "page up clamps at the first row"
    );

    // Three rows are painted, so half a page is one row.
    for (action, expected) in [
        (KeyAction::HalfPageDown, 1),
        (KeyAction::HalfPageDown, 2),
        (KeyAction::HalfPageUp, 1),
        (KeyAction::HalfPageUp, 0),
    ] {
        handle_key(action, &mut ui, &mut pane_ui, &snapshot);
        assert_eq!(ui.selected_index, Some(expected), "{action:?}");
    }
    let outcome = handle_key(KeyAction::HalfPageUp, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::default(), "half page up clamps");

    // H, M and L land on the painted span's top, middle and bottom rows.
    remember_roster(&mut ui, &mut pane_ui, &snapshot);
    for (action, expected) in [
        (KeyAction::ScreenMiddle, 2),
        (KeyAction::ScreenBottom, 3),
        (KeyAction::ScreenTop, 1),
    ] {
        handle_key(action, &mut ui, &mut pane_ui, &snapshot);
        assert_eq!(ui.selected_index, Some(expected), "{action:?}");
    }
}

#[test]
fn page_and_screen_edge_keys_noop_before_first_paint() {
    let ws = workspace();
    let snapshot = snapshot_with_panes(&ws, vec![pane("terminal_1", "tab_0")]);
    for action in [
        KeyAction::PageUp,
        KeyAction::PageDown,
        KeyAction::ScreenTop,
        KeyAction::ScreenBottom,
    ] {
        let mut ui = render::ViewState {
            selected_index: Some(0),
            ..Default::default()
        };
        let mut pane_ui = UiState::default();
        let outcome = handle_key(action, &mut ui, &mut pane_ui, &snapshot);
        assert_eq!(outcome, InputOutcome::default(), "{action:?}");
        assert_eq!(ui.selected_index, Some(0));
    }
}

#[test]
fn mark_keys_name_the_selected_agent_row_without_focus() {
    // `m` toggles the selected agent row's read state, and `U` names the global
    // mark-all path. They never focus, and they don't redraw here — the loop clears the
    // row and repaints once after the durable write, so the frame never flashes
    // the pre-clear state.
    let ws = workspace();
    let mut snapshot = filterable_snapshot(&ws);
    // Index 0 is the running `claude` agent row (the inbox participant).
    let mut ui = render::ViewState {
        selected_index: Some(0),
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    let row_id = snapshot.worktree_groups[0].rows[0].id.clone();

    let outcome = handle_key(KeyAction::MarkToggle, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        outcome.effects,
        vec![InputEffect::MarkUnread(row_id.clone())]
    );
    assert!(!outcome.redraw, "the loop owns the repaint after the write");
    assert_eq!(
        ui.selected_index,
        Some(0),
        "marking unread moves no selection"
    );

    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    let outcome = handle_key(KeyAction::MarkToggle, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome.effects, vec![InputEffect::MarkRead(row_id.clone())]);
    assert!(!outcome.redraw, "the loop owns the repaint after the write");
    assert_eq!(
        ui.selected_index,
        Some(0),
        "marking read moves no selection"
    );

    let outcome = handle_key(KeyAction::MarkAllRead, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome.effects, vec![InputEffect::MarkAllRead]);
}

#[test]
fn mark_keys_ignore_process_rows() {
    // A process row has no status and can never be unread, so `m` on one is a
    // no-op — never naming the row. This guards the downstream `opened_unread`
    // invariant: were the id passed through, the unread write would panic on a
    // statusless row. (Regression: R1-01.)
    let ws = workspace();
    let snapshot = filterable_snapshot(&ws);
    // Index 1 is the `zsh` process row in the `main` group.
    assert!(
        snapshot.worktree_groups[0].rows[1].status().is_none(),
        "fixture index 1 is the statusless process row",
    );
    let mut ui = render::ViewState {
        selected_index: Some(1),
        ..Default::default()
    };
    let mut pane_ui = UiState::default();

    let outcome = handle_key(KeyAction::MarkToggle, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::default());
}
#[test]
fn a_fresh_unread_lead_never_steals_the_viewport_from_the_selection() {
    use crate::agents::AgentStatus;
    // A tall room: a lead actionable unread row, then nine calm rows.
    let ws = workspace();
    let mut snapshot = snapshot(&ws);
    snapshot.panes_produced_at_ms = Some(1);
    let mut lead = filter_row(
        true,
        "agent-lead",
        "claude",
        Some(AgentStatus::Waiting),
        "terminal_1",
        "/repo/main",
    );
    lead.unread = true;
    let mut rows = vec![lead];
    for n in 2..=10 {
        rows.push(filter_row(
            true,
            &format!("agent-{n}"),
            "claude",
            Some(AgentStatus::Running),
            &format!("terminal_{n}"),
            "/repo/main",
        ));
    }
    snapshot.worktree_groups = vec![crate::store::snapshot::SidebarWorktreeGroup {
        stalled_since: None,
        pr_stack: Default::default(),
        key: "/repo/main".to_owned(),
        label: "main".to_owned(),
        label_qualifier: None,
        branch: None,
        kind: crate::store::snapshot::SidebarWorktreeKind::Worktree,
        team: None,
        cohort_effort: None,
        pipeline: None,
        workflows: Vec::new(),
        status_counts: Vec::new(),
        rows: rows.into(),
        diff_added: None,
        diff_removed: None,
        commits_ahead: None,
        commits_behind: None,
        trunk: None,
        place: None,
        root_lane: false,
        inactive: None,
        clean: None,
        landed: None,
        trunk_sync: None,
        pr_state: None,
        pr_queue: None,
        pr_conflicting: false,
        ci: None,
        pr_number: None,
        pr_url: None,
    }]
    .into();

    // Selecting the last row keeps it visible in the short viewport while the
    // fresh unread lead stays reachable through the jump banner.
    let mut ui = render::ViewState {
        selected_index: Some(9),
        ..Default::default()
    };
    ui.request(ViewportIntent::OwnInput);
    let mut pane_ui = UiState::default();
    let theme = pane_ui.theme(&snapshot.theme);
    let following =
        render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 40, 15).scroll_offset;
    assert!(
        following > 0,
        "a fresh unread lead must not displace the bottom selection",
    );
}

#[test]
fn fold_keys_toggle_the_selected_cards_entries_and_every_group() {
    let snapshot = delegation_snapshot();
    let row_id = snapshot.worktree_groups[0].rows[0].id.clone();
    let mut view = ViewState::default();
    let mut ui = UiState::default();
    reconcile_selection(&mut view, &snapshot, Some(pane_of(&snapshot, 0)));
    let (_, open) = view.delegation_open(&snapshot, 0).unwrap();
    for expected in [!open, open] {
        let outcome = handle_key(KeyAction::FoldToggle, &mut view, &mut ui, &snapshot);
        assert_eq!(outcome, InputOutcome::redraw());
        assert_eq!(
            view.delegation_open(&snapshot, 0),
            Some((row_id.clone(), expected))
        );
    }

    let groups = snapshot
        .worktree_groups
        .iter()
        .map(|group| group.key.clone());
    let groups = groups.collect::<std::collections::BTreeSet<_>>();
    for (action, expected) in [
        (KeyAction::FoldOpenAll, groups.clone()),
        (KeyAction::FoldCloseAll, Default::default()),
    ] {
        let outcome = handle_key(action, &mut view, &mut ui, &snapshot);
        assert_eq!(outcome, InputOutcome::redraw());
        let open = view
            .toggles
            .expanded_groups
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(open, expected);
        let again = handle_key(action, &mut view, &mut ui, &snapshot);
        assert_eq!(
            again,
            InputOutcome::default(),
            "{action:?} repeats as a no-op"
        );
    }
}

#[test]
fn effect_keys_carry_the_selected_rows_pane_or_their_own_effect() {
    let snapshot = filterable_snapshot(&workspace());
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    let close = handle_key(KeyAction::Close, &mut ui, &mut pane_ui, &snapshot);
    assert!(close.effects.is_empty(), "no row is selected");
    assert_eq!(
        ui.notice,
        Some(PaneNotice::Refused(PaneRefusal::NoCardToClose))
    );
    assert_eq!(ui.notice.as_ref().unwrap().chip_text(), "no card to close");
    ui.selected_index = Some(1);
    ui.selected_pane = Some(pane_of(&snapshot, 1));
    let row_pane = pane_of(&snapshot, 1);
    assert_eq!(
        handle_key(KeyAction::Close, &mut ui, &mut pane_ui, &snapshot).effects,
        vec![InputEffect::Close(row_pane.clone())]
    );
    for (action, args) in [
        (SidebarKeyAction::Commands, &["--mode", "commands"][..]),
        (SidebarKeyAction::Repeat, &["--repeat"][..]),
    ] {
        assert_eq!(
            handle_key(
                KeyAction::Palette { action, args },
                &mut ui,
                &mut pane_ui,
                &snapshot,
            )
            .effects,
            vec![InputEffect::Palette {
                action,
                args: args.iter().map(|&arg| arg.to_owned()).collect(),
                from_pane: Some(row_pane.clone()),
            }]
        );
    }
    assert_eq!(
        handle_key(KeyAction::WidthReset, &mut ui, &mut pane_ui, &snapshot).effects,
        vec![InputEffect::WidthReset]
    );
    let back = pane_of(&snapshot, 0);
    pane_ui.return_pane = Some(back.clone());
    assert_eq!(
        handle_key(KeyAction::PaneReturn, &mut ui, &mut pane_ui, &snapshot).effects,
        vec![InputEffect::Return(back)]
    );
    assert!(
        handle_key(KeyAction::PaneReturn, &mut ui, &mut pane_ui, &snapshot)
            .effects
            .is_empty(),
        "the return pane is read once per press"
    );
    assert_eq!(
        ui.notice,
        Some(PaneNotice::Refused(PaneRefusal::NoWorkPaneHere))
    );
    assert_eq!(ui.notice.as_ref().unwrap().chip_text(), "no work pane here");
    let redraw = handle_key(KeyAction::Redraw, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(redraw.effects, vec![InputEffect::Repaint]);
    assert!(redraw.redraw, "a repaint paints at once");
}

/// Row 1 is an agent with a child entry, row 18 the waiting unread lead, and a closed
/// inactive group follows, so the selection, a row reveal and an inactive reveal each place
/// the viewport somewhere else.
fn reveal_step_snapshot() -> SidebarSnapshot {
    let mut snapshot = snapshot_with_panes(
        &workspace(),
        (0..24)
            .map(|index| pane(&format!("terminal_{index}"), "tab_0"))
            .collect(),
    );
    let agent = delegation_snapshot().worktree_groups[0].rows[0].clone();
    let groups = std::sync::Arc::make_mut(&mut snapshot.worktree_groups);
    let rows = std::sync::Arc::make_mut(&mut groups[0].rows);
    rows[1].card = agent.card.clone();
    rows[1].as_agent_mut().unwrap().sub_agents[0].pane =
        Some("zellij:terminal_child".parse().unwrap());
    rows[18].card = agent.card;
    rows[18].as_agent_mut().unwrap().status = crate::agents::AgentStatus::Waiting;
    rows[18].unread = true;
    let mut inactive = groups[0].clone();
    inactive.key = "inactive".to_owned();
    inactive.label = "inactive".to_owned();
    inactive.inactive = Some(crate::store::snapshot::SidebarInactive::Landed);
    inactive.cohort_effort = Some(Default::default());
    inactive.rows = vec![filter_row(
        true,
        "done",
        "claude",
        Some(crate::agents::AgentStatus::Success),
        "terminal_done",
        "/repo/inactive",
    )]
    .into();
    groups.push(inactive);
    snapshot
}

/// A settled viewport four wheel ticks down with row 1 selected: row 1, row 18 and the
/// inactive chip are all off screen.
fn revealing_view(snapshot: &SidebarSnapshot) -> (ViewState, UiState) {
    let parent = snapshot.worktree_groups[0].rows[1].id.clone();
    let mut view = ViewState {
        toggles: PresentationToggles {
            delegation_overrides: std::collections::BTreeMap::from([
                render::DelegationPin::current(snapshot, &parent, true),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    view.toggles
        .expanded_groups
        .insert(snapshot.worktree_groups[0].key.clone());
    let mut ui = UiState::default();
    reconcile_selection(&mut view, snapshot, Some(pane_of(snapshot, 1)));
    paint(&mut view, &mut ui, snapshot, 18);
    for _ in 0..4 {
        handle_scroll(true, &mut view, &mut ui);
    }
    paint(&mut view, &mut ui, snapshot, 18);
    view.frame_ms = crate::sidebar_pane::render::FrameTime::from_millis(100);
    paint(&mut view, &mut ui, snapshot, 18);
    let shown = composed(&view, &mut ui, snapshot);
    assert!(shown.1.line_for_row(1).is_none());
    assert!(shown.1.line_for_row(18).is_none());
    assert!(
        shown
            .1
            .line_for_target(&HitTarget::ToggleInactive)
            .is_none()
    );
    (view, ui)
}

/// The offset and hit map the next paint would draw, without writing anything back.
fn composed(
    view: &ViewState,
    ui: &mut UiState,
    snapshot: &SidebarSnapshot,
) -> (usize, render::FrameInteractions) {
    let theme = ui.theme(&snapshot.theme);
    let frame = render::compose_lines(snapshot, None, view, ui, theme.as_ref(), 54, 18);
    (frame.scroll_offset, frame.interactions)
}

fn click_target(
    target: HitTarget,
    view: &mut ViewState,
    ui: &mut UiState,
    snapshot: &SidebarSnapshot,
) {
    let painted = std::mem::replace(
        &mut ui.interactions,
        render::FrameInteractions::from_parts(
            vec![None],
            vec![render::HitRegion::whole_line(0, target)],
        ),
    );
    handle_mouse_click(0, 0, view, ui, snapshot);
    ui.interactions = painted;
}

/// Step into row 1's child entry, which withdraws an authoritative offset.
fn entry_step(view: &mut ViewState, ui: &mut UiState, snapshot: &SidebarSnapshot) {
    let before = view.entry_cursor.clone();
    handle_key(KeyAction::Down, view, ui, snapshot);
    assert_ne!(view.entry_cursor, before, "the step changed the entry");
}

#[test]
fn an_entry_step_leaves_a_row_reveal_dormant_until_the_next_wheel_tick() {
    let snapshot = reveal_step_snapshot();
    let (mut view, mut ui) = revealing_view(&snapshot);
    click_target(HitTarget::UnreadBanner, &mut view, &mut ui, &snapshot);
    let (revealed, hits) = composed(&view, &mut ui, &snapshot);
    assert!(hits.line_for_row(18).is_some());
    entry_step(&mut view, &mut ui, &snapshot);
    assert!(composed(&view, &mut ui, &snapshot).0 < revealed);
    handle_scroll(false, &mut view, &mut ui);
    assert_eq!(composed(&view, &mut ui, &snapshot).0, revealed);
}

#[test]
fn an_entry_step_leaves_an_inactive_reveal_dormant_until_the_next_wheel_tick() {
    let snapshot = reveal_step_snapshot();
    let (mut view, mut ui) = revealing_view(&snapshot);
    handle_key(KeyAction::ToggleInactive, &mut view, &mut ui, &snapshot);
    let (revealed, hits) = composed(&view, &mut ui, &snapshot);
    assert!(hits.line_for_target(&HitTarget::ToggleInactive).is_some());
    entry_step(&mut view, &mut ui, &snapshot);
    assert!(composed(&view, &mut ui, &snapshot).0 < revealed);
    handle_scroll(false, &mut view, &mut ui);
    assert_eq!(composed(&view, &mut ui, &snapshot).0, revealed);
}

#[test]
fn a_later_row_reveal_replaces_a_dormant_one_even_with_none() {
    let snapshot = reveal_step_snapshot();
    let group = snapshot.worktree_groups[0].key.clone();
    for marker in [true, false] {
        let (mut view, mut ui) = revealing_view(&snapshot);
        click_target(HitTarget::UnreadBanner, &mut view, &mut ui, &snapshot);
        let replacement = if marker {
            HitTarget::FocusMarker
        } else {
            HitTarget::ExpandGroup {
                key: group.clone(),
                row: "absent".to_owned(),
            }
        };
        click_target(replacement, &mut view, &mut ui, &snapshot);
        let (replaced, hits) = composed(&view, &mut ui, &snapshot);
        assert!(hits.line_for_row(18).is_none(), "marker {marker}");
        assert_eq!(hits.line_for_row(1).is_some(), marker, "marker {marker}");
        entry_step(&mut view, &mut ui, &snapshot);
        handle_scroll(false, &mut view, &mut ui);
        let expected = if marker { replaced } else { view.scroll_offset };
        assert_eq!(
            composed(&view, &mut ui, &snapshot).0,
            expected,
            "marker {marker}"
        );
    }
}

/// Row 0 of `delegation_snapshot` with `count` reopenable children of an earlier turn,
/// rested a minute apart, newest `prior-1`.
fn prior_children_snapshot(count: usize) -> (SidebarSnapshot, String) {
    let mut snapshot = delegation_snapshot();
    let base = snapshot.now;
    let row0 = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0];
    let row0_id = row0.id.clone();
    let card = row0.as_agent_mut().unwrap();
    card.prompt = Some("build feature".to_owned());
    card.user_turn_started_at = Some(base);
    card.sub_agents = (1..=count)
        .map(|n| {
            let rested = base - std::time::Duration::from_secs(60 * n as u64);
            serde_json::from_value(serde_json::json!({
                "id": format!("prior-{n}"),
                "kind": "claude",
                "name": "coder",
                "status": "success",
                "last_activity": rested,
                "description": "earlier work",
                "prior_turn": true,
                "reopenable": true,
                "rested_at": rested,
            }))
            .unwrap()
        })
        .collect();
    (snapshot, row0_id)
}

#[test]
fn the_done_pager_pages_by_click_and_enter_without_moving_focus() {
    let (snapshot, row0_id) = prior_children_snapshot(22);
    let mut view = ViewState::default();
    let mut ui = UiState::default();
    reconcile_selection(&mut view, &snapshot, Some(pane_of(&snapshot, 0)));
    paint(&mut view, &mut ui, &snapshot, 60);
    let pager = |ui: &UiState| {
        ui.interactions
            .regions()
            .iter()
            .find_map(|region| match &region.target {
                HitTarget::PageDelegation { row, pages } if *row == row0_id => Some((
                    (region.columns.start, region.rows.start as u16),
                    pages.pages.get(),
                )),
                _ => None,
            })
    };
    let pages = |view: &ViewState| {
        view.toggles
            .delegation_pages
            .get(&row0_id)
            .map(|pages| pages.pages.get())
    };

    let reopen = |n: usize| EntryCursor::ReopenSubAgent(format!("prior-{n}"));

    // With an empty current round the open section lists the first ten unasked, and the cursor
    // walks them, newest first, then the pager.
    assert_eq!(pages(&view), None);
    for n in 1..=10 {
        handle_key(KeyAction::Down, &mut view, &mut ui, &snapshot);
        assert_eq!(view.entry_cursor, Some(reopen(n)));
    }
    handle_key(KeyAction::Down, &mut view, &mut ui, &snapshot);
    assert_eq!(view.entry_cursor, Some(EntryCursor::DelegationPage));
    // Enter before any paint with the cursor on the line pages from the line that paint drew.
    let (mut entered, mut entered_ui) = (view.clone(), ui.clone());
    assert!(handle_key(KeyAction::Enter, &mut entered, &mut entered_ui, &snapshot).redraw);
    assert_eq!(pages(&entered), Some(2));

    // The first click shows entries eleven to twenty, keeps the card's selection, and moves no
    // focus.
    let (at, next) = pager(&ui).expect("pager line");
    assert_eq!(
        next, 2,
        "the painted pager stores the page past the implicit first"
    );
    let outcome = handle_mouse_click(at.0, at.1, &mut view, &mut ui, &snapshot);
    assert!(outcome.redraw);
    assert!(outcome.effects.is_empty(), "{:?}", outcome.effects);
    assert_eq!(view.selected_index, Some(0));
    assert_eq!(pages(&view), Some(2));
    paint(&mut view, &mut ui, &snapshot, 60);
    let stops = view.entry_stops(&snapshot, 0);
    assert_eq!(
        stops,
        (1..=20)
            .map(reopen)
            .chain([EntryCursor::DelegationPage])
            .collect::<Vec<_>>()
    );

    // Enter on it shows the last two, and the line is gone with nothing left to show.
    let outcome = handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot);
    assert!(outcome.redraw);
    assert!(outcome.effects.is_empty(), "{:?}", outcome.effects);
    assert_eq!(view.selected_index, Some(0));
    assert_eq!(pages(&view), Some(3));
    paint(&mut view, &mut ui, &snapshot, 60);
    assert!(pager(&ui).is_none());
    assert_ne!(view.entry_cursor, Some(EntryCursor::DelegationPage));
    let stops = view.entry_stops(&snapshot, 0);
    assert!(stops.contains(&reopen(22)));
}

#[test]
fn enter_pages_a_pager_the_wheel_scrolled_off_screen_from_its_painted_count() {
    for (count, wheel_down) in [(27, false), (13, false), (27, true), (13, true)] {
        let (mut snapshot, row0_id) = prior_children_snapshot(count);
        // Cards below the selected one give the wheel room to carry its pager above the top edge.
        let below = snapshot_with_panes(
            &workspace(),
            (0..8)
                .map(|index| pane(&format!("terminal_{index}"), "tab_0"))
                .collect(),
        );
        std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )
        .extend(below.worktree_groups[0].rows.iter().cloned());
        let base = snapshot.now;
        let mut view = ViewState::default();
        let mut ui = UiState::default();
        reconcile_selection(&mut view, &snapshot, Some(pane_of(&snapshot, 0)));
        paint(&mut view, &mut ui, &snapshot, 16);
        for _ in 0..11 {
            entry_step(&mut view, &mut ui, &snapshot);
        }
        assert_eq!(view.entry_cursor, Some(EntryCursor::DelegationPage));
        // The loop asks the paint after an entry step to reveal its stop.
        view.request(ViewportIntent::OwnInput);
        paint(&mut view, &mut ui, &snapshot, 16);
        let pager_row = |ui: &UiState| {
            ui.interactions
                .regions()
                .iter()
                .find_map(|region| match &region.target {
                    HitTarget::PageDelegation { row, .. } if *row == row0_id => {
                        Some(region.rows.start)
                    }
                    _ => None,
                })
        };
        // The reveal brings the line up from below the viewport to its bottom edge.
        let bottom_edge = pager_row(&ui);
        assert!(bottom_edge.is_some());
        // Landed wheel ticks carry the line off screen, the cursor still on it.
        for _ in 0..if wheel_down { 6 } else { 1 } {
            handle_scroll(wheel_down, &mut view, &mut ui);
            view.scroll_ease.cancel();
            paint(&mut view, &mut ui, &snapshot, 16);
        }
        assert_eq!(ui.interactions.delegation_pager(&row0_id), None);
        assert_eq!(view.entry_cursor, Some(EntryCursor::DelegationPage));

        // A child starts before the Enter lands, unpainted, as in the on-screen race.
        let mut started = snapshot.clone();
        std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut started.worktree_groups)[0].rows,
        )[0]
        .as_agent_mut()
        .unwrap()
        .sub_agents
        .push(
            serde_json::from_value(serde_json::json!({
                "id": "started",
                "kind": "claude",
                "name": "coder",
                "status": "running",
                "last_activity": base,
            }))
            .unwrap(),
        );
        let outcome = handle_key(KeyAction::Enter, &mut view, &mut ui, &started);
        assert!(outcome.redraw);
        assert_eq!(
            view.toggles
                .delegation_pages
                .get(&row0_id)
                .map(|pages| (pages.pages.get(), pages.turn)),
            Some((2, Some(base))),
            "Enter pages past the first page the last paint drew"
        );
        paint(&mut view, &mut ui, &started, 16);
        // The done pile ends the card, and the paint after the Enter brings the card's last line
        // to the bottom edge, the page above it: two pages list twenty, so the pager still ends a
        // longer pile, and the oldest entry ends a shorter one.
        let card_end = if count > 20 {
            pager_row(&ui)
        } else {
            ui.interactions
                .line_for_target(&HitTarget::ReopenSubAgent(format!("prior-{count}")))
                .map(|(_, row)| usize::from(row))
        };
        assert_eq!(card_end, bottom_edge, "wheel down: {wheel_down}");
    }
}

#[test]
fn delegation_pages_reset_when_the_parent_turn_moves_or_the_section_closes() {
    let (mut snapshot, row0_id) = prior_children_snapshot(7);
    let t0 = snapshot.now;
    let t1 = jiff::Timestamp::from_second(t0.as_second() + 60).unwrap();
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(54, 40)).unwrap();
    let mut view = ViewState::default();
    let mut pane_ui = UiState::default();
    reconcile_selection(&mut view, &snapshot, Some(pane_of(&snapshot, 0)));
    let page = |view: &mut ViewState, turn| {
        view.toggles.delegation_pages.insert(
            row0_id.clone(),
            render::DelegationPages {
                pages: std::num::NonZeroUsize::MIN,
                turn: Some(turn),
            },
        );
    };
    let mut draw = |snapshot: &SidebarSnapshot, view: &mut ViewState| {
        render::draw_to_terminal(&mut terminal, snapshot, None, view, &mut pane_ui).unwrap();
        view.toggles.delegation_pages.contains_key(&row0_id)
    };
    page(&mut view, t0);
    assert!(
        draw(&snapshot, &mut view),
        "an open section keeps its pages"
    );

    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap()
    .user_turn_started_at = Some(t1);
    assert!(
        !draw(&snapshot, &mut view),
        "the parent's next turn closes the pages"
    );

    // A pin closing the section drops them.
    page(&mut view, t1);
    assert!(draw(&snapshot, &mut view));
    view.toggles.delegation_overrides.insert(
        row0_id.clone(),
        render::DelegationPin {
            open: false,
            turn: Some(t1),
        },
    );
    assert!(
        !draw(&snapshot, &mut view),
        "closing the section closes the pages"
    );

    // So does the selection leaving, which closes an unpinned section.
    view.toggles.delegation_overrides.clear();
    page(&mut view, t1);
    assert!(draw(&snapshot, &mut view));
    reconcile_selection(&mut view, &snapshot, Some(pane_of(&snapshot, 1)));
    assert!(
        !draw(&snapshot, &mut view),
        "a selection leaving the card closes the pages"
    );
}

#[test]
fn enter_and_click_reopen_closed_launched_peer_and_skip_inert_entries() {
    let (mut snapshot, _) = prior_children_snapshot(0);
    let base = snapshot.now;
    let row0 = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0];
    let card = row0.as_agent_mut().unwrap();
    card.prompt = Some("coordinate".to_owned());
    card.user_turn_started_at = Some(base);
    card.sub_agents.clear();
    card.launched = vec![
        serde_json::from_value(serde_json::json!({
            "starts": {"kind": "profile", "name": "reviewer"},
            "description": "review parser",
            "launches": ["l-reopen"],
            "at": base - Duration::from_secs(600),
            "finished_at": base - Duration::from_secs(60),
            "prior_turn": false,
            "verdict": "success",
            "reopen_session": "peer-sess-1",
            "pr": {"pr": "unread"},
        }))
        .unwrap(),
        serde_json::from_value(serde_json::json!({
            "starts": {"kind": "profile", "name": "gone"},
            "description": "missing cwd",
            "launches": ["l-gone"],
            "at": base - Duration::from_secs(900),
            "finished_at": base - Duration::from_secs(120),
            "prior_turn": false,
            "verdict": "success",
            "reopen_session": null,
            "pr": {"pr": "unread"},
        }))
        .unwrap(),
        serde_json::from_value(serde_json::json!({
            "starts": {"kind": "team", "name": "forge"},
            "launches": ["l-team"],
            "at": base - Duration::from_secs(1200),
            "finished_at": base - Duration::from_secs(180),
            "prior_turn": false,
            "verdict": "success",
            "reopen_session": null,
            "pr": {"pr": "unread"},
        }))
        .unwrap(),
    ];
    let mut view = ViewState::default();
    let mut ui = UiState::default();
    reconcile_selection(&mut view, &snapshot, Some(pane_of(&snapshot, 0)));
    paint(&mut view, &mut ui, &snapshot, 30);

    // Only the reopenable peer is a cursor stop; closed non-reopenable solo and closed team
    // are skipped.
    assert_eq!(
        view.entry_stops(&snapshot, 0),
        vec![EntryCursor::ReopenSubAgent("peer-sess-1".to_owned())]
    );
    handle_key(KeyAction::Down, &mut view, &mut ui, &snapshot);
    assert_eq!(
        view.entry_cursor,
        Some(EntryCursor::ReopenSubAgent("peer-sess-1".to_owned()))
    );
    let enter_outcome = handle_key(KeyAction::Enter, &mut view, &mut ui, &snapshot);
    assert_eq!(
        enter_outcome.effects,
        vec![InputEffect::ReopenSubAgent("peer-sess-1".to_owned())]
    );

    // Clicking the reopenable peer produces ReopenSubAgent too.
    let pos = ui
        .interactions
        .line_for_target(&HitTarget::ReopenSubAgent("peer-sess-1".to_owned()))
        .expect("reopenable launched peer hit target");
    let click_outcome = handle_mouse_click(pos.0, pos.1, &mut view, &mut ui, &snapshot);
    assert_eq!(
        click_outcome.effects,
        vec![InputEffect::ReopenSubAgent("peer-sess-1".to_owned())]
    );
}
