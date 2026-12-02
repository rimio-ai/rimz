use super::*;
use crate::sidebar_pane::render::PresentationToggles;
use std::time::Duration;

#[test]
fn needs_you_toggle_and_empty_auto_clear_keep_the_query() {
    let mut snapshot = filtered_team_snapshot();
    let mut ui = ViewState::default();
    ui.toggles.make_up_filter.query = Some("team".into());
    assert!(toggle_make_up_filter(
        &mut ui,
        &snapshot,
        BodyFilter::NeedsYou
    ));
    assert_eq!(ui.toggles.make_up_filter.filter, Some(BodyFilter::NeedsYou));
    assert_eq!(ui.visible_roster(&snapshot).len(), 2);
    assert!(toggle_make_up_filter(
        &mut ui,
        &snapshot,
        BodyFilter::NeedsYou
    ));
    assert_eq!(ui.toggles.make_up_filter.filter, None);
    assert!(toggle_make_up_filter(
        &mut ui,
        &snapshot,
        BodyFilter::NeedsYou
    ));
    for group in std::sync::Arc::make_mut(&mut snapshot.worktree_groups) {
        for row in std::sync::Arc::make_mut(&mut group.rows) {
            row.as_agent_mut().unwrap().status = crate::agents::AgentStatus::Paused;
        }
    }
    reconcile_selection(&mut ui, &snapshot, None);
    assert_eq!(ui.toggles.make_up_filter.filter, None);
    assert_eq!(ui.toggles.make_up_filter.query.as_deref(), Some("team"));
    assert!(!toggle_make_up_filter(
        &mut ui,
        &snapshot,
        BodyFilter::NeedsYou
    ));
}

fn filtered_team_snapshot() -> SidebarSnapshot {
    use crate::agents::AgentStatus;
    let mut snapshot = filterable_snapshot(&workspace());
    for (group_index, group) in std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .enumerate()
    {
        let rows = [
            AgentStatus::Waiting,
            AgentStatus::Running,
            AgentStatus::Idle,
            AgentStatus::Running,
            AgentStatus::Idle,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, status)| {
            let id = format!("team-{group_index}-{index}");
            let mut row = filter_row(true, &id, &id, Some(status), &id, &group.key);
            row.as_agent_mut().unwrap().team = Some("crew".to_owned());
            row.unread = status == AgentStatus::Waiting;
            row
        })
        .collect();
        group.rows = std::sync::Arc::new(rows);
        group.status_counts = crate::sidebar::test_support::status_counts_from_rows(&group.rows);
    }
    snapshot
}

#[test]
fn selection_walkers_reach_every_shown_row() {
    use crate::agents::AgentStatus;
    let snapshot = filtered_team_snapshot();
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    reconcile_selection(
        &mut ui,
        &snapshot,
        Some(
            snapshot.worktree_groups[0].rows[1]
                .pane
                .as_ref()
                .unwrap()
                .pane_id
                .clone(),
        ),
    );
    set_make_up_filter(
        &mut ui,
        &snapshot,
        BodyLens::from(BodyFilter::Status(AgentStatus::Running)),
    );
    for (action, expected) in [
        (KeyAction::Down, 2),
        (KeyAction::Up, 1),
        (KeyAction::Bottom, 9),
        (KeyAction::Top, 0),
        (KeyAction::WorktreeDown, 5),
        (KeyAction::WorktreeUp, 0),
    ] {
        handle_key(action, &mut ui, &mut pane_ui, &snapshot);
        assert_eq!(ui.selected_index, Some(expected), "{action:?}");
    }
    paint(&mut ui, &mut pane_ui, &snapshot, 64);
    for action in [KeyAction::PageDown, KeyAction::ScreenBottom] {
        handle_key(action, &mut ui, &mut pane_ui, &snapshot);
        assert_eq!(ui.selected_index, Some(9), "{action:?}");
    }
    for action in [KeyAction::PageUp, KeyAction::ScreenTop] {
        handle_key(action, &mut ui, &mut pane_ui, &snapshot);
        assert_eq!(ui.selected_index, Some(0), "{action:?}");
    }
}

#[test]
fn lens_change_keeps_a_shown_selection_without_starting_browse() {
    use crate::agents::AgentStatus;
    let snapshot = filtered_team_snapshot();
    let context = snapshot.worktree_groups[0].rows[0]
        .pane
        .as_ref()
        .unwrap()
        .pane_id
        .clone();
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    reconcile_selection(&mut ui, &snapshot, Some(context.clone()));
    set_make_up_filter(
        &mut ui,
        &snapshot,
        BodyLens::from(BodyFilter::Status(AgentStatus::Running)),
    );
    assert_eq!(ui.selected_index, Some(0));
    assert_eq!(ui.browse, None, "a lens change is not a browse pick");
    reconcile_selection(&mut ui, &snapshot, Some(context.clone()));
    assert_eq!(ui.selected_index, Some(0));
    paint(&mut ui, &mut pane_ui, &snapshot, 64);
    let row = (0..64)
        .find(|row| pane_ui.interactions.target_at(1, *row) == Some(HitTarget::Row(0)))
        .expect("context card is clickable");
    assert_eq!(
        handle_mouse_click(1, row, &mut ui, &mut pane_ui, &snapshot).effects,
        vec![InputEffect::Focus(context.clone())]
    );
    assert_eq!(
        handle_key(KeyAction::Slot(1), &mut ui, &mut pane_ui, &snapshot).effects,
        vec![InputEffect::Focus(context.clone())]
    );
    assert_eq!(
        handle_key(KeyAction::SearchNext, &mut ui, &mut pane_ui, &snapshot).effects,
        vec![InputEffect::Focus(
            snapshot.worktree_groups[1].rows[0]
                .pane
                .as_ref()
                .unwrap()
                .pane_id
                .clone()
        )]
    );
    ui.browse = None;
    reconcile_selection(&mut ui, &snapshot, Some(context.clone()));
    assert_eq!(
        ui.selected_index,
        Some(0),
        "a focused context row stays selected on fold"
    );
    assert_eq!(
        handle_key(KeyAction::Enter, &mut ui, &mut pane_ui, &snapshot).effects,
        vec![InputEffect::Focus(context)]
    );
}

#[test]
fn draft_search_under_a_status_lens_highlights_the_first_shown_row() {
    use crate::agents::AgentStatus;
    use ratatui::crossterm::event::KeyCode;
    let snapshot = filtered_team_snapshot();
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    set_make_up_filter(
        &mut ui,
        &snapshot,
        BodyLens::from(BodyFilter::Status(AgentStatus::Running)),
    );
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
    for ch in "main".chars() {
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char(ch));
    }
    assert_eq!(ui.selected_index, Some(0));
    assert_search_selection(&ui, &snapshot);
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Esc);
    let selected = ui.selected_index.expect("cancel keeps a selection");
    assert!(ui.visible_roster(&snapshot).row(selected).is_some());
}

fn assert_search_selection(ui: &ViewState, snapshot: &SidebarSnapshot) {
    assert_eq!(
        ui.selected_index
            .and_then(|index| ui.visible_roster(snapshot).pane_at_ordinal(index)),
        ui.selected_pane,
        "Enter must focus the highlighted match"
    );
}

fn search_press(
    ui: &mut ViewState,
    pane_ui: &mut UiState,
    snapshot: &SidebarSnapshot,
    code: ratatui::crossterm::event::KeyCode,
    mods: ratatui::crossterm::event::KeyModifiers,
) -> InputOutcome {
    super::super::super::loop_state::handle_wakeup(
        super::super::super::input::Wakeup::Press { code, mods },
        ui,
        pane_ui,
        snapshot,
        &crate::config::keys::sidebar::SidebarKeymap::rebound(&[("Ctrl+b", "width.wider")]),
        false,
    )
}

fn search_key(
    ui: &mut ViewState,
    pane_ui: &mut UiState,
    snapshot: &SidebarSnapshot,
    code: ratatui::crossterm::event::KeyCode,
) -> InputOutcome {
    search_press(
        ui,
        pane_ui,
        snapshot,
        code,
        ratatui::crossterm::event::KeyModifiers::NONE,
    )
}

#[test]
fn active_alert_blocks_search_but_keeps_normal_commands_and_help() {
    use super::super::super::input::Wakeup;
    use super::super::super::loop_state::handle_wakeup;
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};

    let snapshot = clickable_block_snapshot(&workspace());
    let keymap = crate::config::keys::sidebar::SidebarKeymap::default();
    for (ch, expected) in [
        ('/', InputOutcome::default()),
        (
            'R',
            InputOutcome {
                effects: vec![InputEffect::Reload],
                ..Default::default()
            },
        ),
    ] {
        let mut ui = ViewState::default();
        let mut pane_ui = UiState::default();
        let outcome = handle_wakeup(
            Wakeup::Press {
                code: KeyCode::Char(ch),
                mods: KeyModifiers::NONE,
            },
            &mut ui,
            &mut pane_ui,
            &snapshot,
            &keymap,
            true,
        );
        assert_eq!(outcome, expected, "active-alert key {ch}");
        assert_eq!(ui.toggles.search_draft, None);
    }
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    let esc = Wakeup::Press {
        code: KeyCode::Esc,
        mods: KeyModifiers::NONE,
    };
    assert_eq!(
        handle_wakeup(esc, &mut ui, &mut pane_ui, &snapshot, &keymap, true),
        InputOutcome::dismiss(),
        "Esc with nothing else to peel dismisses the alert"
    );
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            help_visible: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    assert_eq!(
        handle_wakeup(
            Wakeup::Key(KeyAction::Search),
            &mut ui,
            &mut pane_ui,
            &snapshot,
            &keymap,
            true
        ),
        InputOutcome::redraw(),
    );
    assert!(!ui.toggles.help_visible);
    assert_eq!(ui.toggles.search_draft, None);
}

#[test]
fn search_typing_swallows_commands_and_rebound_chords() {
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    let snapshot = clickable_block_snapshot(&workspace());
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
    assert_eq!(ui.toggles.search_draft.as_deref(), Some(""));
    for ch in "njqr?A1é".chars() {
        let outcome = search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char(ch));
        assert!(outcome.effects.is_empty(), "typing {ch} must not act");
    }
    search_press(
        &mut ui,
        &mut pane_ui,
        &snapshot,
        KeyCode::Char('b'),
        KeyModifiers::CONTROL,
    );
    assert_eq!(ui.toggles.search_draft.as_deref(), Some("njqr?A1é"));
    assert!(!ui.toggles.help_visible);
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::default(),
        "draft is not committed"
    );
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Backspace);
    assert_eq!(ui.toggles.search_draft.as_deref(), Some("njqr?A1"));
}

#[test]
fn search_edits_select_first_match_and_commit_focuses_it() {
    use ratatui::crossterm::event::KeyCode;
    let snapshot = clickable_block_snapshot(&workspace());
    let mut ui = render::ViewState {
        selected_index: Some(1),
        selected_pane: Some(PaneId::from_parts(MuxName::Zellij, "terminal_10")),
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
    for ch in "cla".chars() {
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char(ch));
    }
    let top = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    assert_eq!(ui.selected_pane, Some(top.clone()));
    assert_eq!(ui.selected_index, Some(0));
    assert_eq!(ui.browse, None);
    assert_eq!(ui.visible_roster(&snapshot).len(), 1);
    reconcile_selection(
        &mut ui,
        &snapshot,
        Some(PaneId::from_parts(MuxName::Zellij, "terminal_10")),
    );
    assert_search_selection(&ui, &snapshot);
    assert_eq!(
        ui.selected_pane,
        Some(top.clone()),
        "fold must preserve the draft selection"
    );
    let outcome = search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Enter);
    assert_eq!(ui.toggles.search_draft, None);
    assert_eq!(
        outcome.effects,
        vec![
            InputEffect::SyncFilter(BodyLens {
                query: Some("cla".to_owned()),
                ..Default::default()
            }),
            InputEffect::Focus(top)
        ]
    );
}

#[test]
fn search_cancel_with_no_committed_query_reanchors_without_a_sync() {
    use ratatui::crossterm::event::KeyCode;
    let snapshot = clickable_block_snapshot(&workspace());
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    let baseline = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    reconcile_selection(&mut ui, &snapshot, Some(baseline.clone()));
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
    for ch in "zsh".chars() {
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char(ch));
    }
    let matched = PaneId::from_parts(MuxName::Zellij, "terminal_10");
    assert_eq!(ui.selected_pane, Some(matched.clone()));
    assert_eq!(ui.selected_index, Some(0));

    let outcome = search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Esc);
    assert!(outcome.redraw);
    assert_eq!(
        outcome.effects,
        vec![],
        "an unchanged lens is not republished"
    );
    assert_eq!(ui.selected_pane, Some(baseline));
    assert_eq!(
        ui.selected_index,
        Some(0),
        "cancel follows the baseline like own-pane unfocus"
    );
}

#[test]
fn search_fold_removing_selected_row_reseats_enter_target() {
    use crate::agents::AgentStatus;
    use ratatui::crossterm::event::KeyCode;
    let mut snapshot = clickable_block_snapshot(&workspace());
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1]
    .card = snapshot.worktree_groups[0].rows[0].card.clone();
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.status_counts = crate::sidebar::test_support::status_counts_from_rows(&group.rows);
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('f'));
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('w'));
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
    for ch in "main".chars() {
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char(ch));
    }
    assert_search_selection(&ui, &snapshot);

    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap()
    .status = AgentStatus::Success;
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.status_counts = crate::sidebar::test_support::status_counts_from_rows(&group.rows);
    reconcile_selection(&mut ui, &snapshot, None);
    assert_search_selection(&ui, &snapshot);
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_10");
    assert_eq!(ui.selected_pane, Some(target.clone()));
    let outcome = search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Enter);
    assert_eq!(outcome.effects.last(), Some(&InputEffect::Focus(target)));
}

#[test]
fn search_peer_lens_hiding_selected_row_reseats_enter_target() {
    use ratatui::crossterm::event::KeyCode;
    let mut snapshot = clickable_block_snapshot(&workspace());
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1]
    .unread = true;
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
    for ch in "main".chars() {
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char(ch));
    }
    set_make_up_filter(&mut ui, &snapshot, BodyLens::from(BodyFilter::Unread));
    assert_search_selection(&ui, &snapshot);
    reconcile_selection(&mut ui, &snapshot, None);
    assert_search_selection(&ui, &snapshot);
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_10");
    assert_eq!(ui.selected_pane, Some(target.clone()));
    let outcome = search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Enter);
    assert_eq!(outcome.effects.last(), Some(&InputEffect::Focus(target)));
}

#[test]
fn search_zero_match_then_fold_reseats_enter_target() {
    use ratatui::crossterm::event::KeyCode;
    let mut snapshot = clickable_block_snapshot(&workspace());
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
    for ch in "incoming".chars() {
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char(ch));
    }
    reconcile_selection(&mut ui, &snapshot, None);
    assert_search_selection(&ui, &snapshot);
    assert_eq!(ui.selected_pane, None);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1]
    .name = "incoming".to_owned();
    reconcile_selection(&mut ui, &snapshot, None);
    assert_search_selection(&ui, &snapshot);
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_10");
    assert_eq!(ui.selected_pane, Some(target.clone()));
    let outcome = search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Enter);
    assert_eq!(outcome.effects.last(), Some(&InputEffect::Focus(target)));
}

#[test]
fn search_enter_focuses_navigated_match() {
    use ratatui::crossterm::event::KeyCode;
    let snapshot = clickable_block_snapshot(&workspace());
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
    for ch in "main".chars() {
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char(ch));
    }
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Down);
    assert_search_selection(&ui, &snapshot);
    let outcome = search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Enter);
    assert_eq!(
        outcome.effects.last(),
        Some(&InputEffect::Focus(PaneId::from_parts(
            MuxName::Zellij,
            "terminal_10"
        )))
    );
}

#[test]
fn search_draft_composes_with_an_active_status_pick() {
    use ratatui::crossterm::event::KeyCode;
    let snapshot = filterable_snapshot(&workspace());
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('f'));
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('w'));
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
    for ch in "main".chars() {
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char(ch));
    }
    assert_eq!(ui.visible_roster(&snapshot).len(), 1);
    assert_search_selection(&ui, &snapshot);
    assert_eq!(ui.toggles.make_up_filter.query, None, "draft stays local");
    assert_eq!(
        ui.selected_pane,
        Some(PaneId::from_parts(MuxName::Zellij, "terminal_1"))
    );
}

#[test]
fn pick_click_toggle_preserves_committed_query() {
    use crate::agents::AgentStatus;
    let snapshot = filterable_snapshot(&workspace());
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            make_up_filter: BodyLens {
                query: Some("main".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState {
        interactions: render::FrameInteractions::from_parts(
            vec![None],
            vec![render::HitRegion::line(
                0,
                0..3,
                HitTarget::BodyFilter(BodyFilter::Status(AgentStatus::Running)),
            )],
        ),
        ..Default::default()
    };
    for filter in [Some(BodyFilter::Status(AgentStatus::Running)), None] {
        let outcome = handle_mouse_click(1, 0, &mut ui, &mut pane_ui, &snapshot);
        let lens = BodyLens {
            filter,
            query: Some("main".to_owned()),
        };
        assert_eq!(ui.toggles.make_up_filter, lens);
        assert_eq!(outcome.effects, vec![InputEffect::SyncFilter(lens)]);
    }
}

#[test]
fn search_escape_keeps_the_query_and_empty_exits_clear_only_it() {
    use ratatui::crossterm::event::KeyCode;
    let snapshot = clickable_block_snapshot(&workspace());
    for exit in [KeyCode::Esc, KeyCode::Backspace, KeyCode::Enter] {
        let mut ui = render::ViewState {
            toggles: PresentationToggles {
                make_up_filter: BodyLens {
                    filter: Some(BodyFilter::Status(crate::agents::AgentStatus::Running)),
                    query: Some("cla".to_owned()),
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pane_ui = UiState::default();
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
        assert_eq!(ui.toggles.search_draft.as_deref(), Some("cla"));
        if exit != KeyCode::Esc {
            for _ in 0..3 {
                search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Backspace);
            }
        }
        let outcome = search_key(&mut ui, &mut pane_ui, &snapshot, exit);
        assert_eq!(ui.toggles.search_draft, None);
        if exit == KeyCode::Esc {
            assert_eq!(ui.toggles.make_up_filter.query.as_deref(), Some("cla"));
            assert_eq!(outcome, InputOutcome::redraw(), "Esc drops only the draft");
            continue;
        }
        assert_eq!(ui.toggles.make_up_filter.query, None);
        assert_eq!(
            outcome.effects,
            vec![InputEffect::SyncFilter(BodyLens::from(BodyFilter::Status(
                crate::agents::AgentStatus::Running
            )))]
        );
    }
}

#[test]
fn normal_escape_peels_the_query_before_the_alert_even_during_an_alert() {
    use super::super::super::input::Wakeup;
    use super::super::super::loop_state::handle_wakeup;
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};

    let snapshot = clickable_block_snapshot(&workspace());
    let keymap = crate::config::keys::sidebar::SidebarKeymap::default();
    let filter = BodyFilter::Status(crate::agents::AgentStatus::Running);
    for alert_active in [false, true] {
        let mut ui = render::ViewState {
            toggles: PresentationToggles {
                make_up_filter: BodyLens {
                    filter: Some(filter),
                    query: Some("no match".to_owned()),
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pane_ui = UiState::default();
        let baseline = PaneId::from_parts(MuxName::Zellij, "terminal_9");
        reconcile_selection(&mut ui, &snapshot, Some(baseline.clone()));
        for expected in [
            InputOutcome::sync_filter(BodyLens::from(filter)),
            InputOutcome::dismiss(),
        ] {
            let outcome = handle_wakeup(
                Wakeup::Press {
                    code: KeyCode::Esc,
                    mods: KeyModifiers::NONE,
                },
                &mut ui,
                &mut pane_ui,
                &snapshot,
                &keymap,
                alert_active,
            );
            assert_eq!(outcome, expected);
            assert_eq!(ui.toggles.make_up_filter, BodyLens::from(filter));
            assert_eq!(ui.selected_pane, Some(baseline.clone()));
            assert_eq!(ui.selected_index, Some(0));
        }
    }
}

#[test]
fn draft_focus_click_clears_query_after_resolving_painted_target() {
    use super::super::super::input::Wakeup;
    use super::super::super::loop_state::handle_wakeup;

    let snapshot = clickable_block_snapshot(&workspace());
    let keymap = crate::config::keys::sidebar::SidebarKeymap::default();
    let pane = PaneId::from_parts(MuxName::Zellij, "terminal_10");
    for target in [
        HitTarget::Row(0),
        HitTarget::SubAgentPane(pane.clone()),
        HitTarget::ToggleDelegation {
            row: "agent-1".into(),
            open: true,
        },
        HitTarget::ExpandGroup {
            key: "/repo/main".into(),
            row: "agent-1".into(),
        },
    ] {
        for query in [None, Some("cla".to_owned())] {
            let mut ui = render::ViewState {
                toggles: PresentationToggles {
                    make_up_filter: BodyLens {
                        query: query.clone(),
                        ..Default::default()
                    },
                    search_draft: Some(
                        if matches!(target, HitTarget::Row(_) | HitTarget::SubAgentPane(_)) {
                            "zsh"
                        } else {
                            "cla"
                        }
                        .to_owned(),
                    ),
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pane_ui = UiState::default();
            let theme = pane_ui.theme(&snapshot.theme);
            pane_ui.interactions =
                render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64)
                    .interactions;
            let row = pane_ui.interactions.line_for_row(0).unwrap();
            remember_roster(&mut ui, &mut pane_ui, &snapshot);
            if !matches!(target, HitTarget::Row(_)) {
                pane_ui.interactions = render::FrameInteractions::from_parts(
                    Vec::new(),
                    vec![render::HitRegion::whole_line(row, target.clone())],
                );
            }
            let outcome = handle_wakeup(
                Wakeup::MouseClick {
                    column: 1,
                    row: screen_row_for(row),
                },
                &mut ui,
                &mut pane_ui,
                &snapshot,
                &keymap,
                false,
            );
            assert_eq!(ui.toggles.search_draft, None);
            assert_eq!(ui.toggles.make_up_filter.query, None);
            let mut effects = Vec::new();
            if query.is_some() {
                effects.push(InputEffect::SyncFilter(BodyLens::default()));
            }
            let expected = if matches!(target, HitTarget::Row(_) | HitTarget::SubAgentPane(_)) {
                pane.clone()
            } else {
                PaneId::from_parts(MuxName::Zellij, "terminal_9")
            };
            effects.push(InputEffect::Focus(expected));
            assert_eq!(outcome.effects, effects);
            assert!(outcome.redraw);
        }
    }
}

#[test]
fn departed_painted_row_click_does_not_commit_a_search() {
    use super::super::super::input::Wakeup;
    use super::super::super::loop_state::handle_wakeup;
    let snapshot = clickable_block_snapshot(&workspace());
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            search_draft: Some("cla".to_owned()),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState {
        painted_roster: vec!["departed".into()],
        interactions: render::FrameInteractions::from_parts(vec![Some(0)], Vec::new()),
        ..Default::default()
    };
    let keymap = crate::config::keys::sidebar::SidebarKeymap::default();
    let outcome = handle_wakeup(
        Wakeup::MouseClick { column: 1, row: 0 },
        &mut ui,
        &mut pane_ui,
        &snapshot,
        &keymap,
        false,
    );
    assert_eq!(outcome, InputOutcome::default());
    assert_eq!(ui.toggles.search_draft.as_deref(), Some("cla"));
    assert_eq!(ui.selected_pane, None);
}

#[test]
fn nonfocus_clicks_commit_draft_and_committed_row_clicks_keep_query() {
    use super::super::super::input::Wakeup;
    use super::super::super::loop_state::handle_wakeup;
    use ratatui::crossterm::event::KeyCode;

    let snapshot = clickable_block_snapshot(&workspace());
    let keymap = crate::config::keys::sidebar::SidebarKeymap::default();
    let filter = BodyFilter::Status(crate::agents::AgentStatus::Running);
    for target in [
        HitTarget::BodyFilter(filter),
        HitTarget::Hyperlink("https://example.test".into()),
        HitTarget::ToggleGroup("/repo/main".into()),
    ] {
        let mut ui = render::ViewState {
            toggles: PresentationToggles {
                search_draft: Some("cla".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pane_ui = UiState {
            interactions: render::FrameInteractions::from_parts(
                Vec::new(),
                vec![render::HitRegion::whole_line(0, target.clone())],
            ),
            ..Default::default()
        };
        let outcome = handle_wakeup(
            Wakeup::MouseClick { column: 1, row: 0 },
            &mut ui,
            &mut pane_ui,
            &snapshot,
            &keymap,
            false,
        );
        let committed = BodyLens {
            query: Some("cla".to_owned()),
            ..Default::default()
        };
        let mut effects = vec![InputEffect::SyncFilter(committed.clone())];
        let mut expected = committed;
        if matches!(target, HitTarget::BodyFilter(_)) {
            expected.filter = Some(filter);
            effects.push(InputEffect::SyncFilter(expected.clone()));
        }
        assert_eq!(ui.toggles.search_draft, None);
        assert_eq!(ui.toggles.make_up_filter, expected);
        assert_eq!(outcome.effects, effects);
    }

    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
    for ch in "zsh".chars() {
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char(ch));
    }
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Enter);
    pane_ui.interactions = render::FrameInteractions::from_parts(vec![Some(0)], Vec::new());
    remember_roster(&mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        handle_wakeup(
            Wakeup::MouseClick { column: 1, row: 0 },
            &mut ui,
            &mut pane_ui,
            &snapshot,
            &keymap,
            false
        ),
        InputOutcome {
            redraw: true,
            effects: vec![InputEffect::Focus(PaneId::from_parts(
                MuxName::Zellij,
                "terminal_10"
            ))]
        }
    );
    assert_eq!(ui.toggles.make_up_filter.query.as_deref(), Some("zsh"));
}

#[test]
fn search_navigation_click_scroll_and_zero_match_commit() {
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    let snapshot = clickable_block_snapshot(&workspace());
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
    for code in [KeyCode::Down, KeyCode::Char('n')] {
        search_press(
            &mut ui,
            &mut pane_ui,
            &snapshot,
            code,
            if code == KeyCode::Down {
                KeyModifiers::NONE
            } else {
                KeyModifiers::CONTROL
            },
        );
        assert_eq!(ui.selected_index, Some(1));
        search_press(
            &mut ui,
            &mut pane_ui,
            &snapshot,
            KeyCode::Char('p'),
            KeyModifiers::CONTROL,
        );
        assert_eq!(ui.selected_index, Some(0));
    }
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Down);
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Up);
    assert_eq!(ui.selected_index, Some(0));
    assert_eq!(
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Left),
        InputOutcome::default()
    );
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('c'));
    super::super::super::loop_state::handle_wakeup(
        super::super::super::input::Wakeup::Scroll { down: true },
        &mut ui,
        &mut pane_ui,
        &snapshot,
        &crate::config::keys::sidebar::SidebarKeymap::rebound(&[("Ctrl+b", "width.wider")]),
        false,
    );
    assert_eq!(ui.toggles.search_draft.as_deref(), Some("c"));
    pane_ui.interactions = render::FrameInteractions::from_parts(vec![Some(0)], Vec::new());
    remember_roster(&mut ui, &mut pane_ui, &snapshot);
    let outcome = super::super::super::loop_state::handle_wakeup(
        super::super::super::input::Wakeup::MouseClick { column: 1, row: 0 },
        &mut ui,
        &mut pane_ui,
        &snapshot,
        &crate::config::keys::sidebar::SidebarKeymap::rebound(&[("Ctrl+b", "width.wider")]),
        false,
    );
    assert_eq!(ui.toggles.search_draft, None);
    assert_eq!(
        outcome.effects,
        vec![InputEffect::Focus(PaneId::from_parts(
            MuxName::Zellij,
            "terminal_9"
        ))]
    );
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('!'));
    let outcome = search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Enter);
    assert_eq!(ui.toggles.make_up_filter.query.as_deref(), Some("!"));
    assert_eq!(
        outcome.effects.len(),
        1,
        "zero matches commits without focus"
    );
}

#[test]
fn n_walks_the_searched_roster_and_the_inbox_without_a_search() {
    use ratatui::crossterm::event::KeyCode;
    let mut snapshot = clickable_block_snapshot(&workspace());
    let mut waiting = snapshot.worktree_groups[0].rows[0].clone();
    waiting.id = "waiting".to_owned();
    waiting.pane = Some(pane("terminal_11", "tab_0"));
    waiting.as_agent_mut().unwrap().status = crate::agents::AgentStatus::Waiting;
    let mut outside = waiting.clone();
    outside.id = "outside".to_owned();
    outside.name = "other".to_owned();
    outside.pane = Some(pane("terminal_12", "tab_0"));
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)
        .extend([waiting, outside]);
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('/'));
    for ch in "cla".chars() {
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char(ch));
    }
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Enter);
    assert_eq!(ui.toggles.make_up_filter.query.as_deref(), Some("cla"));
    let panes: Vec<PaneId> = ui
        .visible_roster(&snapshot)
        .rows()
        .iter()
        .filter_map(|row| row.pane.as_ref().map(|pane| pane.pane_id.clone()))
        .collect();
    assert!(panes.len() >= 2, "{panes:?}");
    let outside = PaneId::from_parts(MuxName::Zellij, "terminal_12");
    assert!(!panes.contains(&outside), "the search hides the other card");
    let start = panes
        .iter()
        .position(|pane| ui.selected_pane.as_ref() == Some(pane))
        .expect("the committed search selects a match");
    for step in 1..=panes.len() {
        let target = panes[(start + step) % panes.len()].clone();
        let outcome = search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('n'));
        assert_eq!(outcome.effects, vec![InputEffect::Focus(target.clone())]);
        assert_eq!(ui.selected_pane, Some(target), "n step {step} wraps");
    }
    let back = panes[(start + panes.len() - 1) % panes.len()].clone();
    let outcome = search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('N'));
    assert_eq!(outcome.effects, vec![InputEffect::Focus(back)]);
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('f'));
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('w'));
    assert_eq!(ui.visible_roster(&snapshot).len(), 1);
    assert_eq!(ui.toggles.make_up_filter.query.as_deref(), Some("cla"));
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('F'));
    assert_eq!(ui.toggles.make_up_filter, BodyLens::default());
    let inbox = [PaneId::from_parts(MuxName::Zellij, "terminal_11"), outside];
    let outcome = search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('n'));
    assert!(
        matches!(&outcome.effects[..], [InputEffect::Focus(pane)] if inbox.contains(pane)),
        "without a search n walks the cards that need you: {outcome:?}"
    );
}

#[test]
fn escape_peels_the_draft_then_the_search_then_the_notice() {
    use ratatui::crossterm::event::KeyCode;
    let snapshot = clickable_block_snapshot(&workspace());
    let mut ui = render::ViewState {
        notice: Some(PaneNotice::Refused(PaneRefusal::NoPreviousCard)),
        toggles: PresentationToggles {
            make_up_filter: BodyLens {
                query: Some("cla".to_owned()),
                ..Default::default()
            },
            search_draft: Some("clax".to_owned()),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    assert_eq!(
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Esc),
        InputOutcome::redraw()
    );
    assert_eq!(ui.toggles.search_draft, None);
    assert_eq!(ui.toggles.make_up_filter.query.as_deref(), Some("cla"));
    assert!(ui.notice.is_some());
    assert_eq!(
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Esc),
        InputOutcome::sync_filter(BodyLens::default())
    );
    assert_eq!(ui.toggles.make_up_filter.query, None);
    assert!(ui.notice.is_some());
    assert_eq!(
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Esc),
        InputOutcome::redraw()
    );
    assert_eq!(ui.notice, None);
    assert_eq!(
        search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Esc),
        InputOutcome::dismiss(),
        "the last layer is the alert"
    );
}

#[test]
fn n_over_an_empty_search_shows_the_walk_refusal() {
    use ratatui::crossterm::event::KeyCode;
    let snapshot = clickable_block_snapshot(&workspace());
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            make_up_filter: BodyLens {
                query: Some("no match".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    let outcome = search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('n'));
    assert!(outcome.redraw);
    assert!(outcome.effects.is_empty());
    assert_eq!(
        ui.notice,
        Some(PaneNotice::Refused(PaneRefusal::NoVisibleCards))
    );
    assert_eq!(ui.notice.as_ref().unwrap().chip_text(), "no visible cards");
    search_key(&mut ui, &mut pane_ui, &snapshot, KeyCode::Char('j'));
    assert_eq!(ui.notice, None, "the next key clears the notice");
}

#[test]
fn show_all_clears_both_pick_and_query() {
    let snapshot = filterable_snapshot(&workspace());
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            make_up_filter: BodyLens {
                filter: Some(BodyFilter::Unread),
                query: Some("auth".to_owned()),
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    let outcome = handle_key(KeyAction::Filter(None), &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(ui.toggles.make_up_filter, BodyLens::default());
    assert_eq!(
        outcome.effects,
        vec![InputEffect::SyncFilter(BodyLens::default())]
    );
}

#[test]
fn empty_pick_auto_clear_preserves_the_query() {
    let snapshot = filterable_snapshot(&workspace());
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            make_up_filter: BodyLens {
                filter: Some(BodyFilter::Status(crate::agents::AgentStatus::Waiting)),
                query: Some("auth".to_owned()),
            },
            ..Default::default()
        },
        ..Default::default()
    };
    reconcile_selection(&mut ui, &snapshot, None);
    assert_eq!(ui.toggles.make_up_filter.filter, None);
    assert_eq!(ui.toggles.make_up_filter.query.as_deref(), Some("auth"));
}

#[test]
fn zero_match_query_stays_set_with_an_empty_roster() {
    let snapshot = filterable_snapshot(&workspace());
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            make_up_filter: BodyLens {
                query: Some("no such row".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    reconcile_selection(&mut ui, &snapshot, None);
    assert_eq!(ui.visible_roster(&snapshot).len(), 0);
    assert_eq!(
        ui.toggles.make_up_filter.query.as_deref(),
        Some("no such row")
    );
}

#[test]
fn worktree_keys_respect_the_make_up_filter() {
    use crate::agents::AgentStatus;
    let ws = workspace();
    let snapshot = filterable_snapshot(&ws);
    let failed = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let mut ui = render::ViewState {
        selected_index: Some(0),
        selected_pane: Some(failed),
        toggles: PresentationToggles {
            make_up_filter: BodyLens::from(BodyFilter::Status(AgentStatus::Failed)),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();

    let outcome = handle_key(KeyAction::WorktreeDown, &mut ui, &mut pane_ui, &snapshot);

    assert_eq!(outcome, InputOutcome::default());
    assert_eq!(
        ui.selected_index,
        Some(0),
        "only one group remains under the failed filter"
    );
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::from(BodyFilter::Status(AgentStatus::Failed))
    );
}
#[test]
fn make_up_click_picks_switches_and_clears_the_filter() {
    use crate::agents::AgentStatus;
    let ws = workspace();
    let snapshot = filterable_snapshot(&ws);
    let mut ui = ViewState::default();
    let mut pane_ui = UiState {
        interactions: render::FrameInteractions::from_parts(
            vec![None; 6],
            vec![
                render::HitRegion::line(
                    5,
                    5..8,
                    HitTarget::BodyFilter(BodyFilter::Status(AgentStatus::Failed)),
                ),
                render::HitRegion::line(
                    5,
                    28..31,
                    HitTarget::BodyFilter(BodyFilter::Status(AgentStatus::Running)),
                ),
            ],
        ),
        ..Default::default()
    };

    // A bucket click filters in place — a repaint, never a jump.
    let outcome = handle_mouse_click(6, 5, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        outcome,
        InputOutcome {
            redraw: true,
            effects: vec![InputEffect::SyncFilter(BodyLens::from(BodyFilter::Status(
                AgentStatus::Failed,
            )))],
        }
    );
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::from(BodyFilter::Status(AgentStatus::Failed))
    );

    // A click on another bucket switches the pick in place.
    handle_mouse_click(28, 5, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::from(BodyFilter::Status(AgentStatus::Running))
    );

    // A second click on the active bucket clears back to show-all.
    handle_mouse_click(28, 5, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(ui.toggles.make_up_filter, BodyLens::default());

    // The hit range is half-open: the cell past the bucket falls through to
    // the row hit-test (and lands nowhere on this chrome line).
    let outcome = handle_mouse_click(8, 5, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::default());
    assert_eq!(ui.toggles.make_up_filter, BodyLens::default());
}
#[test]
fn make_up_filter_keys_pick_toggle_clear_and_ignore_empty_buckets() {
    use crate::agents::AgentStatus;
    let ws = workspace();
    let snapshot = filterable_snapshot(&ws);
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();

    let outcome = handle_key(
        KeyAction::Filter(Some(BodyFilter::Status(AgentStatus::Failed))),
        &mut ui,
        &mut pane_ui,
        &snapshot,
    );
    assert_eq!(
        outcome,
        InputOutcome::sync_filter(BodyLens::from(BodyFilter::Status(AgentStatus::Failed)))
    );
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::from(BodyFilter::Status(AgentStatus::Failed))
    );

    let outcome = handle_key(
        KeyAction::Filter(Some(BodyFilter::Status(AgentStatus::Failed))),
        &mut ui,
        &mut pane_ui,
        &snapshot,
    );
    assert_eq!(outcome, InputOutcome::sync_filter(BodyLens::default()));
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::default(),
        "the active key toggles to all"
    );

    let outcome = handle_key(
        KeyAction::Filter(Some(BodyFilter::Status(AgentStatus::Waiting))),
        &mut ui,
        &mut pane_ui,
        &snapshot,
    );
    assert_eq!(
        outcome,
        InputOutcome::default(),
        "zero-count buckets are inert from keys too"
    );
    assert_eq!(ui.toggles.make_up_filter, BodyLens::default());

    handle_key(
        KeyAction::Filter(Some(BodyFilter::Status(AgentStatus::Running))),
        &mut ui,
        &mut pane_ui,
        &snapshot,
    );
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::from(BodyFilter::Status(AgentStatus::Running))
    );

    let outcome = handle_key(KeyAction::Filter(None), &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        outcome.effects,
        vec![InputEffect::SyncFilter(BodyLens::default())]
    );
    assert_eq!(ui.toggles.make_up_filter, BodyLens::default());

    let outcome = handle_key(KeyAction::Filter(None), &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::default());
}
#[test]
fn make_up_hits_land_on_the_painted_buckets_through_the_real_frame() {
    use crate::agents::AgentStatus;
    let ws = workspace();
    let snapshot = filterable_snapshot(&ws);
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();

    // The absolute translation — the cockpit's line base plus the chrome
    // gutter — is what the synthetic-hit test above takes on faith; the real
    // composed frame proves each hit's footprint covers exactly the bucket it
    // filters by, zero buckets emitting none.
    let theme = pane_ui.theme(&snapshot.theme);
    let composed = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    let texts: Vec<String> = composed
        .lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        })
        .collect();
    let footprints: Vec<(BodyFilter, String)> = composed
        .interactions
        .regions()
        .iter()
        .filter_map(|hit| {
            let HitTarget::BodyFilter(filter) = &hit.target else {
                return None;
            };
            let text = text_cell_range(&texts[hit.rows.start], hit.columns.start, hit.columns.end);
            Some((*filter, text))
        })
        .collect();
    assert_eq!(
        footprints,
        vec![
            (BodyFilter::Status(AgentStatus::Failed), "! 1".to_owned()),
            (BodyFilter::Status(AgentStatus::Running), "⢿ 1".to_owned()),
        ],
        "one hit per non-zero bucket, each covering its painted text"
    );

    // The same composed hits drive the click path — the draw's write-back,
    // then a click inside the failed bucket's footprint picks it.
    pane_ui.interactions = composed.interactions;
    let target = HitTarget::BodyFilter(BodyFilter::Status(AgentStatus::Failed));
    let (column, row) = pane_ui
        .interactions
        .line_for_target(&target)
        .expect("failed hit");
    let outcome = handle_mouse_click(column, row, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        outcome.effects,
        vec![InputEffect::SyncFilter(BodyLens::from(BodyFilter::Status(
            AgentStatus::Failed,
        )))]
    );
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::from(BodyFilter::Status(AgentStatus::Failed))
    );
}

#[test]
fn pr_count_click_toggles_the_open_pr_lens() {
    let ws = workspace();
    let mut snapshot = filterable_snapshot(&ws);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].pr_state =
        Some(crate::store::snapshot::WorktreePrState::Open);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].pr_number = Some(91);
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    let theme = pane_ui.theme(&snapshot.theme);
    let composed = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    let texts: Vec<String> = composed
        .lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        })
        .collect();
    let pr_hit = composed
        .interactions
        .regions()
        .iter()
        .find(|hit| hit.target == HitTarget::BodyFilter(BodyFilter::OpenPr))
        .expect("open PR count emits a hit when an open PR lane exists");
    assert_eq!(
        text_cell_range(
            &texts[pr_hit.rows.start],
            pr_hit.columns.start,
            pr_hit.columns.end
        ),
        "⑃ 1",
        "open PR hit covers only the glyph and count, not its leading space"
    );
    let pr_column = pr_hit.columns.start;
    let pr_row = u16::try_from(pr_hit.rows.start).unwrap();

    pane_ui.interactions = composed.interactions;
    let outcome = handle_mouse_click(pr_column, pr_row, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        outcome,
        InputOutcome::sync_filter(BodyLens::from(BodyFilter::OpenPr))
    );
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::from(BodyFilter::OpenPr)
    );

    let theme = pane_ui.theme(&snapshot.theme);
    let picked = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    let glyph_index = picked.lines[usize::from(pr_row)]
        .spans
        .iter()
        .position(|span| span.content.as_ref() == "⑃")
        .expect("picked open PR glyph is its own span");
    for span in &picked.lines[usize::from(pr_row)].spans[glyph_index..=glyph_index + 1] {
        assert!(
            span.style.bg.is_some()
                || span
                    .style
                    .add_modifier
                    .contains(ratatui::style::Modifier::REVERSED),
            "picked open PR glyph and count read as one chip"
        );
        assert!(
            span.style
                .add_modifier
                .contains(ratatui::style::Modifier::BOLD),
            "picked open PR chip keeps the count weight"
        );
    }

    let outcome = handle_mouse_click(pr_column, pr_row, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::sync_filter(BodyLens::default()));
    assert_eq!(ui.toggles.make_up_filter, BodyLens::default());

    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].pr_state = None;
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].pr_number = None;
    let ui = ViewState::default();
    let mut pane_ui = UiState::default();
    let theme = pane_ui.theme(&snapshot.theme);
    let composed = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    assert!(
        composed
            .interactions
            .regions()
            .iter()
            .all(|hit| hit.target != HitTarget::BodyFilter(BodyFilter::OpenPr)),
        "zero open PR lanes leave the cockpit count inert"
    );
}

#[test]
fn pr_count_click_keeps_a_rowless_lens_open() {
    let run = crate::sidebar::scenario::Scenario::parse("workflow", "preset workflow")
        .unwrap()
        .at(Duration::ZERO);
    let mut open_pr = run.clone();
    std::sync::Arc::make_mut(&mut open_pr.worktree_groups)[0]
        .workflows
        .clear();
    for (snapshot, shown) in [(run, "merge queue watching"), (open_pr, "merge-lane")] {
        pr_count_click_keeps_a_rowless_lens_open_in(&snapshot, shown);
    }
}

fn pr_count_click_keeps_a_rowless_lens_open_in(snapshot: &SidebarSnapshot, shown: &str) {
    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    let theme = pane_ui.theme(&snapshot.theme);
    let frame = render::compose_lines(snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 32);
    let hit = frame
        .interactions
        .regions()
        .iter()
        .find(|hit| hit.target == HitTarget::BodyFilter(BodyFilter::OpenPr))
        .unwrap()
        .clone();
    pane_ui.interactions = frame.interactions;
    handle_mouse_click(
        hit.columns.start,
        hit.rows.start as u16,
        &mut ui,
        &mut pane_ui,
        snapshot,
    );
    assert_eq!(ui.toggles.make_up_filter, BodyFilter::OpenPr.into());
    let theme = pane_ui.theme(&snapshot.theme);
    let frame = render::compose_lines(snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 32);
    assert!(
        frame
            .lines
            .iter()
            .any(|line| line.to_string().contains(shown))
    );
    assert!(ui.visible_roster(snapshot).rows().is_empty());
}

fn text_cell_range(text: &str, start: u16, end: u16) -> String {
    let start = byte_index_at_cell(text, usize::from(start));
    let end = byte_index_at_cell(text, usize::from(end));
    text[start..end].to_owned()
}

fn byte_index_at_cell(text: &str, target: usize) -> usize {
    let mut cells = 0;
    for (index, ch) in text.char_indices() {
        let width = ratatui::text::Span::raw(ch.to_string()).width();
        if cells >= target && width > 0 {
            return index;
        }
        cells += width;
    }
    text.len()
}

#[test]
fn make_up_filter_auto_clears_when_its_bucket_empties() {
    use crate::agents::AgentStatus;
    let ws = workspace();
    let snapshot = filterable_snapshot(&ws);

    // The waiting bucket reads 0 in this room, so a stale waiting filter ends
    // on the fold — the body's twin of a tab pick whose panel left.
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            make_up_filter: BodyLens::from(BodyFilter::Status(AgentStatus::Waiting)),
            ..Default::default()
        },
        ..Default::default()
    };
    reconcile_selection(&mut ui, &snapshot, None);
    assert_eq!(ui.toggles.make_up_filter, BodyLens::default());

    // A filter whose bucket still counts holds through the fold.
    ui.toggles.make_up_filter = BodyLens::from(BodyFilter::Status(AgentStatus::Failed));
    reconcile_selection(&mut ui, &snapshot, None);
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::from(BodyFilter::Status(AgentStatus::Failed))
    );

    ui.toggles.make_up_filter = BodyLens::from(BodyFilter::OpenPr);
    reconcile_selection(&mut ui, &snapshot, None);
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::default(),
        "a stale open PR lens clears after its last PR resolves"
    );

    let mut snapshot = snapshot.clone();
    let groups = std::sync::Arc::make_mut(&mut snapshot.worktree_groups);
    for group in groups.iter_mut() {
        for row in std::sync::Arc::make_mut(&mut group.rows) {
            if let Some(agent) = row.as_agent_mut() {
                agent.status = AgentStatus::Success;
            }
        }
        group.status_counts = crate::sidebar::test_support::status_counts_from_rows(&group.rows);
    }
    groups[1].inactive = Some(crate::store::snapshot::SidebarInactive::Landed);
    ui.toggles.make_up_filter = BodyLens::from(BodyFilter::Status(AgentStatus::Success));
    reconcile_selection(&mut ui, &snapshot, None);
    assert_eq!(
        ui.visible_roster(&snapshot).len(),
        1,
        "landed results are outside the review lens"
    );
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].inactive =
        Some(crate::store::snapshot::SidebarInactive::Landed);
    reconcile_selection(&mut ui, &snapshot, None);
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::default(),
        "landing the last review result clears the pick"
    );
}
#[test]
fn make_up_filter_narrows_ordinals_in_lockstep_with_frame_targets() {
    use crate::agents::AgentStatus;
    let ws = workspace();
    let snapshot = filterable_snapshot(&ws);
    let filter = BodyLens::from(BodyFilter::Status(AgentStatus::Failed));

    // The selection walk and the rendered line map share one predicate, so
    // their ordinals can never drift: the filtered universe is exactly the
    // contiguous 0..count the body's hit-test entries carry.
    assert_eq!(
        roster_len(&snapshot, &BodyLens::default(), &Default::default()),
        3
    );
    assert_eq!(roster_len(&snapshot, &filter, &Default::default()), 1);
    let failed = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let running = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    assert_eq!(row_index_of_pane(&snapshot, &filter, &failed), Some(0));
    assert_eq!(row_index_of_pane(&snapshot, &filter, &running), None);
    assert_eq!(
        row_index_of_pane(&snapshot, &BodyLens::default(), &failed),
        Some(2)
    );

    let ui = render::ViewState {
        toggles: PresentationToggles {
            make_up_filter: filter.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    let theme = pane_ui.theme(&snapshot.theme);
    let interactions =
        render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64).interactions;
    let mut ordinals = (0..interactions.line_count())
        .filter_map(|line| interactions.row_at_line(line))
        .collect::<Vec<_>>();
    ordinals.dedup();
    assert_eq!(
        ordinals,
        (0..roster_len(&snapshot, &filter, &Default::default())).collect::<Vec<_>>(),
        "the line map carries exactly the filtered walk's ordinals"
    );
}
#[test]
fn next_attention_jump_respects_the_filter() {
    use crate::agents::AgentStatus;
    let ws = workspace();
    let snapshot = filterable_snapshot(&ws);

    // Unfiltered, `n` finds the failed row at its body ordinal.
    assert_eq!(
        next_attention_index(&snapshot, &BodyLens::default(), 0),
        Some(2)
    );
    // Filtered to a calm status, the universe holds nothing actionable.
    assert_eq!(
        next_attention_index(
            &snapshot,
            &BodyLens::from(BodyFilter::Status(AgentStatus::Running)),
            0
        ),
        None
    );
    // Filtered to the attention status, the jump cycles the filtered rows.
    assert_eq!(
        next_attention_index(
            &snapshot,
            &BodyLens::from(BodyFilter::Status(AgentStatus::Failed)),
            0
        ),
        Some(0)
    );
}

#[test]
fn unread_filter_narrows_to_unread_rows() {
    let ws = workspace();
    let mut snapshot = filterable_snapshot(&ws);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].rows,
    )[0]
    .unread = true;
    let filter = BodyLens::from(BodyFilter::Unread);

    assert_eq!(
        roster_len(&snapshot, &BodyLens::default(), &Default::default()),
        3
    );
    assert_eq!(roster_len(&snapshot, &filter, &Default::default()), 2);

    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    let outcome = handle_key(
        KeyAction::Filter(Some(BodyFilter::Unread)),
        &mut ui,
        &mut pane_ui,
        &snapshot,
    );
    assert_eq!(outcome, InputOutcome::sync_filter(filter.clone()));
    assert_eq!(ui.toggles.make_up_filter, filter);

    let failed = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let running = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    assert_eq!(row_index_of_pane(&snapshot, &filter, &running), Some(0));
    assert_eq!(row_index_of_pane(&snapshot, &filter, &failed), Some(1));
    assert_eq!(
        next_attention_index(&snapshot, &filter, 0),
        Some(1),
        "only the unread failed row is an unread needs-a-look target"
    );

    let outcome = handle_key(
        KeyAction::Filter(Some(BodyFilter::Unread)),
        &mut ui,
        &mut pane_ui,
        &snapshot,
    );
    assert_eq!(outcome, InputOutcome::sync_filter(BodyLens::default()));
    assert_eq!(ui.toggles.make_up_filter, BodyLens::default());

    for row in std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .flat_map(|group| std::sync::Arc::make_mut(&mut group.rows).iter_mut())
    {
        row.unread = false;
    }
    let outcome = handle_key(
        KeyAction::Filter(Some(BodyFilter::Unread)),
        &mut ui,
        &mut pane_ui,
        &snapshot,
    );
    assert_eq!(outcome, InputOutcome::default());
    assert_eq!(ui.toggles.make_up_filter, BodyLens::default());
}

#[test]
fn next_attention_jump_targets_unread_before_read_attention() {
    use crate::agents::AgentStatus;
    let ws = workspace();
    let mut snapshot = filterable_snapshot(&ws);
    let read_failed = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].rows,
    )[0];
    read_failed.last_activity = snapshot.now - Duration::from_secs(3_600);

    let unread_running = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0];
    unread_running.unread = true;
    unread_running.last_activity = snapshot.now - Duration::from_secs(7_200);

    let unread_success = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1];
    unread_success.name = "claude".to_owned();
    unread_success.card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::new(
        crate::store::snapshot::AgentCard {
            status: AgentStatus::Success,
            phase: crate::agents::TurnPhase::Idle,
            ..crate::store::snapshot::AgentCard::default()
        },
    ));
    unread_success.unread = true;
    unread_success.last_activity = snapshot.now - Duration::from_secs(900);

    assert_eq!(
        next_attention_index(&snapshot, &BodyLens::default(), 0),
        Some(1),
        "unread calm/running rows are filtered out, unread needs-a-look rows lead"
    );
    assert_eq!(
        next_attention_index(&snapshot, &BodyLens::default(), 1),
        Some(2),
        "read actionable rows follow after unread episodes"
    );
    assert_eq!(
        next_attention_index(&snapshot, &BodyLens::default(), 2),
        Some(1),
        "the triage list cycles by attention priority"
    );
}

#[test]
fn next_attention_jump_orders_unread_episodes_by_age() {
    use crate::agents::AgentStatus;
    let ws = workspace();
    let mut snapshot = filterable_snapshot(&ws);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .last_activity = snapshot.now - Duration::from_secs(7_200);

    let success = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1];
    success.name = "claude".to_owned();
    success.card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::new(
        crate::store::snapshot::AgentCard {
            status: AgentStatus::Success,
            phase: crate::agents::TurnPhase::Idle,
            ..crate::store::snapshot::AgentCard::default()
        },
    ));
    success.unread = true;
    success.last_activity = snapshot.now - Duration::from_secs(3_600);

    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].rows)
        .push(filter_row(
            true,
            "agent-3",
            "pi",
            Some(AgentStatus::Paused),
            "terminal_4",
            "/repo/feature",
        ));
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].rows,
    )[1]
    .unread = true;
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].rows,
    )[1]
    .last_activity = snapshot.now - Duration::from_secs(1_800);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].rows,
    )[0]
    .unread = true;
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].rows,
    )[0]
    .last_activity = snapshot.now - Duration::from_secs(600);

    assert_eq!(
        next_attention_index(&snapshot, &BodyLens::default(), 0),
        Some(1),
        "oldest unread episode leads when the selection is outside the triage list"
    );
    assert_eq!(
        next_attention_index(&snapshot, &BodyLens::default(), 1),
        Some(3),
        "paused unread episodes stay in the unread pass"
    );
    assert_eq!(
        next_attention_index(&snapshot, &BodyLens::default(), 3),
        Some(2),
        "newer unread episodes follow"
    );
}
#[test]
fn step_attention_index_reverses_the_inbox_walk() {
    use crate::agents::AgentStatus;
    let ws = workspace();
    let mut snapshot = filterable_snapshot(&ws);
    let read_failed = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].rows,
    )[0];
    read_failed.last_activity = snapshot.now - Duration::from_secs(3_600);

    let unread_success = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1];
    unread_success.name = "claude".to_owned();
    unread_success.card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::new(
        crate::store::snapshot::AgentCard {
            status: AgentStatus::Success,
            phase: crate::agents::TurnPhase::Idle,
            ..crate::store::snapshot::AgentCard::default()
        },
    ));
    unread_success.unread = true;
    unread_success.last_activity = snapshot.now - Duration::from_secs(900);

    let mut landed = snapshot.worktree_groups[0].clone();
    landed.key = "/repo/landed".to_owned();
    landed.label = "landed".to_owned();
    landed.inactive = Some(crate::store::snapshot::SidebarInactive::Landed);
    landed.rows = vec![filter_row(
        true,
        "landed-unread",
        "claude",
        Some(AgentStatus::Success),
        "terminal_landed",
        "/repo/landed",
    )]
    .into();
    std::sync::Arc::make_mut(&mut landed.rows)[0].unread = true;
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups).push(landed);

    // The forward triage order is [unread success @1, read failed @2]; reverse
    // inverts every step and enters at the last row from outside the list.
    assert_eq!(
        step_attention_index(
            &snapshot,
            &BodyLens::default(),
            &Default::default(),
            1,
            false
        ),
        Some(2),
        "reverse from the first candidate wraps to the last"
    );
    assert_eq!(
        step_attention_index(
            &snapshot,
            &BodyLens::default(),
            &Default::default(),
            2,
            false
        ),
        Some(1),
        "reverse steps to the previous candidate"
    );
    assert_eq!(
        step_attention_index(
            &snapshot,
            &BodyLens::default(),
            &Default::default(),
            0,
            false
        ),
        Some(2),
        "a selection outside the list enters at the last row going backward"
    );
}
#[test]
fn filtered_out_selection_drops_and_reseats_from_the_held_baseline() {
    use crate::agents::AgentStatus;
    let ws = workspace();
    let snapshot = filterable_snapshot(&ws);
    let running = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let mut ui = ViewState::default();
    reconcile_selection(&mut ui, &snapshot, Some(running.clone()));
    assert_eq!(ui.selected_pane, Some(running.clone()));

    // Filtering to `failed` leaves the running highlight no row: the visible
    // pick drops its index, but the baseline — room membership, not
    // body membership — holds through every fold.
    toggle_make_up_filter(&mut ui, &snapshot, BodyFilter::Status(AgentStatus::Failed));
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::from(BodyFilter::Status(AgentStatus::Failed))
    );
    assert_eq!(ui.selected_pane, None);
    assert_eq!(ui.selected_index, None);
    reconcile_selection(&mut ui, &snapshot, None);
    assert_eq!(ui.baseline_pane, Some(running.clone()));
    assert_eq!(ui.selected_pane, None, "the hidden highlight stays dropped");

    // Clearing the filter re-seats the highlight on the held baseline.
    toggle_make_up_filter(&mut ui, &snapshot, BodyFilter::Status(AgentStatus::Failed));
    assert_eq!(ui.toggles.make_up_filter, BodyLens::default());
    reconcile_selection(&mut ui, &snapshot, None);
    assert_eq!(ui.selected_pane, Some(running));
    assert_eq!(ui.selected_index, Some(0));
}
#[test]
fn focus_jumps_keep_the_make_up_filter() {
    use crate::agents::AgentStatus;
    let ws = workspace();
    let snapshot = filterable_snapshot(&ws);
    let failed = PaneId::from_parts(MuxName::Zellij, "terminal_3");

    // A birth slot selects and focuses its card without changing the active lens.
    let mut ui = render::ViewState {
        toggles: PresentationToggles {
            make_up_filter: BodyLens::from(BodyFilter::Status(AgentStatus::Failed)),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    let outcome = handle_key(KeyAction::Slot(3), &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome.effects, vec![InputEffect::Focus(failed.clone())]);
    assert_eq!(ui.selected_pane, Some(failed.clone()));
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::from(BodyFilter::Status(AgentStatus::Failed))
    );

    // Enter focuses the highlighted filtered row with the same pure effect.
    let mut ui = render::ViewState {
        selected_index: Some(0),
        selected_pane: Some(failed.clone()),
        toggles: PresentationToggles {
            make_up_filter: BodyLens::from(BodyFilter::Status(AgentStatus::Failed)),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    let outcome = handle_key(KeyAction::Enter, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(outcome, InputOutcome::focus(failed));
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::from(BodyFilter::Status(AgentStatus::Failed))
    );
    assert_eq!(
        ui.selected_index,
        Some(0),
        "the filtered ordinal stays anchored"
    );
}

#[test]
fn inbox_jumps_keep_the_make_up_filter_in_both_directions() {
    use crate::agents::AgentStatus;
    let ws = workspace();
    let mut snapshot = filterable_snapshot(&ws);

    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    let success = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1];
    success.name = "claude".to_owned();
    success.card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::new(
        crate::store::snapshot::AgentCard {
            status: AgentStatus::Success,
            phase: crate::agents::TurnPhase::Idle,
            ..crate::store::snapshot::AgentCard::default()
        },
    ));
    success.unread = true;
    success.last_activity = snapshot.now - Duration::from_secs(3_600);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].rows,
    )[0]
    .unread = true;
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].rows,
    )[0]
    .last_activity = snapshot.now - Duration::from_secs(1_800);

    let filter = BodyLens::from(BodyFilter::Unread);
    let mut ui = render::ViewState {
        selected_index: Some(0),
        selected_pane: Some(PaneId::from_parts(MuxName::Zellij, "terminal_1")),
        toggles: PresentationToggles {
            make_up_filter: filter.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();

    let forward = handle_key(KeyAction::SearchNext, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        forward,
        InputOutcome::focus(PaneId::from_parts(MuxName::Zellij, "terminal_2"))
    );
    assert_eq!(ui.toggles.make_up_filter, filter);

    let backward = handle_key(KeyAction::SearchPrev, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        backward,
        InputOutcome::focus(PaneId::from_parts(MuxName::Zellij, "terminal_3"))
    );
    assert_eq!(ui.toggles.make_up_filter, filter);
}

#[test]
fn make_up_filter_survives_repeated_row_clicks_and_keeps_frame_ordinals() {
    let ws = workspace();
    let mut snapshot = filterable_snapshot(&ws);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].rows,
    )[0]
    .unread = true;

    let mut ui = ViewState::default();
    let mut pane_ui = UiState::default();
    assert_eq!(
        handle_key(
            KeyAction::Filter(Some(BodyFilter::Unread)),
            &mut ui,
            &mut pane_ui,
            &snapshot
        ),
        InputOutcome::sync_filter(BodyLens::from(BodyFilter::Unread))
    );
    let theme = pane_ui.theme(&snapshot.theme);
    let composed = render::compose_lines(&snapshot, None, &ui, &pane_ui, theme.as_ref(), 54, 64);
    let first_row = u16::try_from(
        composed
            .interactions
            .line_for_row(0)
            .expect("first unread row is painted"),
    )
    .unwrap();
    let second_row = u16::try_from(
        composed
            .interactions
            .line_for_row(1)
            .expect("second unread row is painted"),
    )
    .unwrap();
    pane_ui.interactions = composed.interactions;

    remember_roster(&mut ui, &mut pane_ui, &snapshot);
    let first = handle_mouse_click(0, first_row, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        first,
        InputOutcome {
            redraw: true,
            effects: vec![InputEffect::Focus(PaneId::from_parts(
                MuxName::Zellij,
                "terminal_1"
            ))]
        }
    );
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::from(BodyFilter::Unread)
    );

    let second = handle_mouse_click(0, second_row, &mut ui, &mut pane_ui, &snapshot);
    assert_eq!(
        second,
        InputOutcome {
            redraw: true,
            effects: vec![InputEffect::Focus(PaneId::from_parts(
                MuxName::Zellij,
                "terminal_3"
            ))]
        }
    );
    assert_eq!(
        ui.toggles.make_up_filter,
        BodyLens::from(BodyFilter::Unread)
    );
}
