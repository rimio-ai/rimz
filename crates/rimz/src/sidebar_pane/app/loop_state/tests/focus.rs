//! Focus anchors resolving into selection and scroll, the layout freezes that
//! keep the frame still while the user acts, and the read-mark receipts.

use super::*;
use crate::mux::tmux::ControlLine;
use crate::sidebar::presence::{projector::project_presence, tmux::TmuxPresenceState};
use crate::sidebar_pane::app::fixtures::focus_fixture;

fn sampled_focus_rig(mux: MuxName) -> (Rig, PaneId, PaneId, PaneId) {
    let id = |index| {
        PaneId::from_parts(
            mux,
            match mux {
                MuxName::Tmux => format!("%{index}"),
                MuxName::Zellij => format!("terminal_{index}"),
            },
        )
    };
    let (own, p, q) = (id(10), id(11), id(12));
    let clock = LoopClock::play(Timestamp::now());
    let mut rig = Rig::with_clock(Some(own.clone()), BodyLens::default(), None, clock);
    let mut working = vec![pane(p.raw(), "tab_1"), pane(q.raw(), "tab_1")];
    working[0].pane_id = p.clone();
    working[1].pane_id = q.clone();
    let mut snapshot = snapshot_with_panes(&rig.ws, working.clone());
    snapshot.focused_pane = Some(p.clone());
    snapshot.viewed_panes = vec![p.clone()];
    snapshot.own_view = Some(SidebarOwnView {
        sibling_count: 2,
        working_pane_ids: vec![p.clone(), q.clone()],
        own_view_is_daemon: false,
    });
    let mut sidebar = pane(own.raw(), "tab_1");
    sidebar.pane_id = own.clone();
    sidebar.command = Some("rimz-sidebar".into());
    working.push(sidebar);
    let mut frame =
        crate::sidebar::frame::assemble_frame(working, rig.state.pane.clock.now_ms(), "rimz-test");
    frame.client_views = vec![crate::pane::ClientPaneView {
        client_id: match mux {
            MuxName::Tmux => crate::ids::MuxClientId::Tmux("client-1".into()),
            MuxName::Zellij => crate::ids::MuxClientId::Zellij(1),
        },
        pane_id: p.clone(),
    }];
    frame.client_view_fresh = true;
    deliver_sampled(&mut rig, snapshot, frame);
    (rig, own, p, q)
}

/// Deliver `frame` as the plane's next fold, so the client sample it carries is applied.
fn deliver_sampled(
    rig: &mut Rig,
    snapshot: SidebarSnapshot,
    frame: crate::sidebar::frame::PaneFrame,
) {
    rig.deliver(FetchUpdate::Fold {
        fold: Arc::new(WorkspaceFold {
            sampled_at: Instant::now(),
            workspace: crate::sidebar::enrich::WorkspaceSnapshot(snapshot),
            frame: Some(Arc::new(frame)),
        }),
        phase: FetchPhase::Final,
        source: SnapshotSource::Produced,
    });
    assert!(
        rig.views.lock().has_sample(),
        "the fold's client sample applied"
    );
}

#[test]
fn every_coviewer_holds_its_card_and_a_release_freezes_without_a_selection_change() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let (mut rig, own, p, q) = sampled_focus_rig(mux);
        let mut snapshot = rig.view().ctx().current.clone();
        let mut panes: Vec<_> = snapshot.rows().filter_map(|row| row.pane.clone()).collect();
        let mut sidebar = pane(own.raw(), "tab_1");
        sidebar.pane_id = own.clone();
        sidebar.command = Some("rimz-sidebar".into());
        panes.push(sidebar);
        let client = |index, target| crate::pane::ClientPaneView {
            client_id: match mux {
                MuxName::Tmux => crate::ids::MuxClientId::Tmux(format!("client-{index}")),
                MuxName::Zellij => crate::ids::MuxClientId::Zellij(index),
            },
            pane_id: target,
        };
        let mut frame = crate::sidebar::frame::assemble_frame(panes, 1, "rimz-test");
        frame.client_views = vec![client(1, p.clone()), client(2, q.clone())];
        frame.client_view_fresh = true;
        deliver_sampled(&mut rig, snapshot.clone(), frame.clone());
        let expected: Vec<_> = rig
            .view()
            .ctx()
            .current
            .rows()
            .map(|row| row.id.clone())
            .collect();
        for group in Arc::make_mut(&mut snapshot.worktree_groups) {
            for row in Arc::make_mut(&mut group.rows) {
                row.attention_at_ms = Some(30);
                row.card = crate::store::snapshot::RowCard::Agent(Arc::new(
                    crate::store::snapshot::AgentCard {
                        status: if row.pane.as_ref().unwrap().pane_id == q {
                            crate::agents::AgentStatus::Waiting
                        } else {
                            crate::agents::AgentStatus::Running
                        },
                        registered_at: Some(snapshot.now),
                        ..Default::default()
                    },
                ));
            }
        }
        rig.state.pane.clock.advance(Duration::from_secs(31));
        deliver_sampled(&mut rig, snapshot.clone(), frame.clone());
        assert_eq!(
            rig.view()
                .ctx()
                .current
                .rows()
                .map(|row| row.id.clone())
                .collect::<Vec<_>>(),
            expected,
            "{mux:?}: disagreement must hold both panes beyond the timed freeze"
        );
        let selected = rig.view().ui().selected_pane.clone();
        rig.state.pane.clock.advance(Duration::from_secs(1));
        frame.client_views = vec![client(1, own), client(2, q)];
        deliver_sampled(&mut rig, snapshot, frame);
        assert_eq!(
            rig.view().ui().selected_pane,
            selected,
            "consensus stays absent"
        );
        let released_at = rig.state.pane.clock.timestamp().as_millisecond();
        assert_eq!(
            rig.view()
                .ui()
                .freeze
                .as_ref()
                .map(|freeze| freeze.armed_ms),
            Some(released_at)
        );
    }
}

fn focus_event_advances_selection(mux: MuxName) {
    let (mut rig, _, p, q) = sampled_focus_rig(mux);
    assert!(rig.state.observed_watched());
    assert!(rig.next_request().is_none());
    assert_eq!(
        rig.state.inspect_view(|ui, _| ui.selected_pane.clone()),
        Some(p.clone())
    );
    rig.event(SidebarEvent::FocusChanged {
        focused: vec![q.clone()],
        unfocused: vec![p],
    });
    assert_eq!(
        rig.state.inspect_view(|ui, _| ui.selected_pane.clone()),
        Some(q),
        "{mux:?}"
    );
    assert!(rig.state.pane.optimistic_watch_until.is_some());
    assert!(
        rig.next_request().is_none(),
        "{mux:?}: focus within a watched tab needs no fresh production"
    );
}

#[test]
fn tmux_focus_event_advances_selection_before_the_next_client_sample() {
    focus_event_advances_selection(MuxName::Tmux);
}

#[test]
fn zellij_focus_event_advances_selection_before_the_next_client_sample() {
    focus_event_advances_selection(MuxName::Zellij);
}

#[test]
fn zellij_unattributable_focus_event_keeps_the_sample() {
    let (mut rig, _, p, _) = sampled_focus_rig(MuxName::Zellij);
    let fold = rig.views.lock().fold.clone().unwrap();
    let frame = fold.frame.as_ref().unwrap();
    let foreign = zellij("terminal_50");
    let mut panes: Vec<_> = frame
        .tabs
        .iter()
        .flat_map(|tab| {
            tab.panes.iter().map(|entry| {
                let mut pane = pane(entry.pane_id.raw(), "tab_1");
                pane.pane_id = entry.pane_id.clone();
                pane.command = entry.current.command.clone();
                pane
            })
        })
        .collect();
    panes.push(pane(foreign.raw(), "tab_2"));
    let previous = fold.workspace.snapshot();
    let working = panes
        .iter()
        .filter(|pane| pane.command.as_deref() != Some("rimz-sidebar"))
        .cloned()
        .collect();
    let mut snapshot = snapshot_with_panes(&rig.ws, working);
    snapshot.focused_pane = previous.focused_pane.clone();
    snapshot.viewed_panes = previous.viewed_panes.clone();
    snapshot.own_view = previous.own_view.clone();
    let mut sidebar = pane("sidebar_2", "tab_2");
    sidebar.command = Some("rimz-sidebar".into());
    panes.push(sidebar);
    let mut next =
        crate::sidebar::frame::assemble_frame(panes, rig.state.pane.clock.now_ms(), "rimz-test");
    next.client_views = frame.client_views.clone();
    next.client_views.push(crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(2),
        pane_id: foreign.clone(),
    });
    next.client_view_fresh = true;
    deliver_sampled(&mut rig, snapshot, next);
    assert_eq!(
        rig.state.inspect_view(|ui, _| ui.selected_pane.clone()),
        Some(p.clone())
    );
    assert!(
        rig.state
            .inspect_view(|_, view| view.current.row_owning_pane(&foreign).is_some()),
        "the foreign client's pane has a row the selection could move to"
    );
    rig.event(SidebarEvent::FocusChanged {
        focused: vec![foreign],
        unfocused: vec![],
    });
    assert_eq!(
        rig.state.inspect_view(|ui, _| ui.selected_pane.clone()),
        Some(p)
    );
}

#[test]
fn focus_failure_follows_its_source_view_after_rerouting() {
    let (mut rig, _, [first, _]) = child_focus_rig();
    let own = rig.state.pane.config.own_pane.clone();
    let other = zellij("sidebar_other");
    let sample = |rig: &Rig, swapped| {
        rig.views.lock().reconcile(
            &[
                crate::pane::ClientPaneView {
                    client_id: crate::ids::MuxClientId::Zellij(1),
                    pane_id: if swapped { other.clone() } else { own.clone() },
                },
                crate::pane::ClientPaneView {
                    client_id: crate::ids::MuxClientId::Zellij(2),
                    pane_id: if swapped { own.clone() } else { other.clone() },
                },
            ],
            true,
            rig.state.pane.clock.now(),
            Duration::from_secs(60),
        );
    };
    sample(&rig, false);
    let source = rig
        .views
        .lock()
        .presentation(&own, rig.state.pane.clock.now(), false)
        .0;
    click_child(&mut rig, &first);
    sample(&rig, true);
    rig.state.on_focus_failed(first);
    let mut views = rig.views.lock();
    assert!(
        views
            .retained(source)
            .unwrap()
            .pending_input_focus
            .is_none(),
        "the failed jump no longer keeps the source view's input focus pending"
    );
    assert!(views.retained(source).unwrap().health.alert.is_none());
    assert_eq!(
        views.retained_state(source).unwrap().notice,
        Some(render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        })
    );
}

fn child_focus_rig() -> (Rig, PaneId, [PaneId; 2]) {
    let mut rig = Rig::new();
    let baseline = zellij("terminal_1");
    let children = [zellij("terminal_21"), zellij("terminal_22")];
    let mut snapshot = snapshot_with_focused_pane(&rig.ws, baseline.clone());
    let row = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1];
    row.name = "parent-at-click".into();
    row.card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::default());
    let card = row.as_agent_mut().unwrap();
    card.status = crate::agents::AgentStatus::Running;
    card.user_turn_started_at = Some(snapshot.now);
    card.sub_agents = children
        .iter()
        .enumerate()
        .map(|(index, pane)| {
            serde_json::from_value(serde_json::json!({
                "id": format!("child-{index}"), "kind": "claude", "name": format!("child-{index}"),
                "status": "running", "last_activity": snapshot.now, "pane": pane,
            }))
            .unwrap()
        })
        .collect();
    let row_id = row.id.clone();
    rig.view().ui().toggles.delegation_overrides.extend([
        crate::sidebar_pane::render::DelegationPin::current(&snapshot, &row_id, true),
    ]);
    rig.fold(snapshot, SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, Instant::now())
        .unwrap();
    (rig, baseline, children)
}

fn click_child(rig: &mut Rig, child: &PaneId) {
    rig.state.pane.click_guard = None;
    let (column, row) = rig
        .state
        .pane
        .ui
        .interactions
        .line_for_target(&render::HitTarget::SubAgentPane(child.clone()))
        .expect("painted child entry");
    let applied = rig
        .state
        .apply_input([Wakeup::MouseClick { column, row }], &mut rig.terminal)
        .unwrap();
    assert_eq!(applied.effects, vec![InputEffect::Focus(child.clone())]);
}

#[test]
fn failed_child_jump_restores_the_cursor_derived_from_the_original_child_focus() {
    let (mut rig, _, [original, target]) = child_focus_rig();
    let mut snapshot = rig.state.views.mirror().clone();
    snapshot.focused_pane = Some(original.clone());
    rig.fold(snapshot, SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, Instant::now())
        .unwrap();
    click_child(&mut rig, &target);
    rig.state
        .on_wakeup(&mut rig.terminal, Wakeup::FocusFailed { pane: target })
        .unwrap();
    let entered = rig
        .state
        .apply_input([Wakeup::Key(KeyAction::Enter)], &mut rig.terminal)
        .unwrap();
    assert_eq!(entered.effects, vec![InputEffect::Focus(original)]);
}

fn tall_child_focus_rig() -> (Rig, Vec<PaneId>) {
    let (mut rig, _, [first, _]) = child_focus_rig();
    let mut snapshot = rig.state.views.mirror().clone();
    snapshot.focused_pane = Some(first.clone());
    let parent_id = snapshot.row_owning_pane(&first).unwrap().id.clone();
    let row = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )
    .iter_mut()
    .find(|row| row.id == parent_id)
    .unwrap();
    let card = row.as_agent_mut().unwrap();
    let mut child = card.sub_agents[0].clone();
    child.model = Some("Haiku".to_owned());
    let panes: Vec<_> = (21..41)
        .map(|id| zellij(&format!("terminal_{id}")))
        .collect();
    card.sub_agents = panes
        .iter()
        .enumerate()
        .map(|(index, pane)| {
            let mut child = child.clone();
            child.id = format!("child-{index}");
            child.pane = Some(pane.clone());
            child
        })
        .collect();
    rig.fold(snapshot, SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, Instant::now())
        .unwrap();
    click_child(&mut rig, &first);
    (rig, panes)
}

#[test]
fn keyboard_entry_steps_redraw_and_reveal_both_lines_inside_a_tall_card() {
    let (mut rig, panes) = tall_child_focus_rig();
    for pane in panes.iter().skip(1) {
        let offset = rig.view().ui().scroll_offset;
        let applied = rig
            .state
            .apply_input([Wakeup::Key(KeyAction::Down)], &mut rig.terminal)
            .unwrap();
        assert!(
            applied.redraw,
            "an entry step redraws even though the card is unchanged"
        );
        assert!(applied.effects.is_empty(), "a step never focuses");
        let visible = rig
            .state
            .pane
            .ui
            .interactions
            .line_for_target(&render::HitTarget::SubAgentPane(pane.clone()));
        assert!(visible.is_some(), "stepped entry {pane} must be visible");
        let (column, line) = visible.unwrap();
        assert_eq!(
            rig.state.pane.ui.interactions.target_at(column, line + 1),
            Some(render::HitTarget::SubAgentPane(pane.clone()))
        );
        let next = rig.view().ui().scroll_offset;
        assert!(
            next.saturating_sub(offset) <= 2,
            "minimal reveal: {offset} -> {next}"
        );
    }
}

#[test]
fn raw_entry_steps_reveal_both_lines_despite_an_authoritative_offset() {
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};

    for code in [KeyCode::Char('j'), KeyCode::Down] {
        let (mut rig, panes) = tall_child_focus_rig();
        for pane in panes.iter().skip(1) {
            rig.view().ui().request(ViewportIntent::Hold);
            let applied = rig
                .state
                .apply_input(
                    [Wakeup::Press {
                        code,
                        mods: KeyModifiers::NONE,
                    }],
                    &mut rig.terminal,
                )
                .unwrap();
            assert!(applied.redraw);
            let target = render::HitTarget::SubAgentPane(pane.clone());
            let visible = rig.state.pane.ui.interactions.line_for_target(&target);
            assert!(
                visible.is_some(),
                "{code:?}: stepped entry {pane} must show"
            );
            let (column, line) = visible.unwrap();
            assert_eq!(
                rig.state.pane.ui.interactions.target_at(column, line + 1),
                Some(target),
                "{code:?}: both entry lines must show"
            );
        }
    }
}

#[test]
fn delegation_header_focuses_parent_while_a_child_pane_is_focused() {
    let (mut rig, _, [child, _]) = child_focus_rig();
    let mut snapshot = rig.state.views.mirror().clone();
    let parent_row = snapshot.row_owning_pane(&child).unwrap().clone();
    snapshot.focused_pane = Some(child);
    let parent = parent_row.pane.as_ref().unwrap().pane_id.clone();
    rig.fold(snapshot, SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, Instant::now())
        .unwrap();
    rig.state.pane.click_guard = None;
    let (column, row) = rig
        .state
        .pane
        .ui
        .interactions
        .line_for_target(&render::HitTarget::ToggleDelegation {
            row: parent_row.id,
            open: false,
        })
        .unwrap();
    let applied = rig
        .state
        .apply_input([Wakeup::MouseClick { column, row }], &mut rig.terminal)
        .unwrap();
    assert_eq!(applied.effects, vec![InputEffect::Focus(parent.clone())]);
    assert_eq!(rig.view().ui().selected_pane, Some(parent));
}

#[test]
fn stale_sibling_focus_failure_preserves_the_latest_pick_and_rollback() {
    let (mut rig, baseline, [first, second]) = child_focus_rig();
    click_child(&mut rig, &first);
    click_child(&mut rig, &second);
    let selected = rig.view().ui().selected_pane.clone();
    let browse = rig.view().ui().browse.clone();
    rig.view().ui().request(ViewportIntent::Jump(
        crate::mux::focus_anchor::FocusPlacement {
            row_id: selected.as_ref().unwrap().to_string(),
            viewport_row: 2,
            held: Default::default(),
        },
    ));
    let placement = rig.view().ui().pending_jump().cloned();
    rig.state.on_focus_failed(first);
    assert_eq!(
        rig.view().ui().browse,
        browse,
        "older failure cannot clear the newer browse"
    );
    assert_eq!(rig.view().ui().selected_pane, selected);
    assert_eq!(rig.view().ui().pending_jump(), placement.as_ref());
    assert!(rig.view().ctx().health.alert.is_none());
    assert!(rig.view().ui().notice.is_none());
    rig.state.on_focus_failed(second);
    assert_eq!(rig.view().ui().baseline_pane, Some(baseline));
    assert!(rig.view().ui().browse.is_none());
    assert!(rig.view().ctx().health.alert.is_none());
    assert_eq!(
        rig.view().ui().notice,
        Some(render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        })
    );
}

#[test]
fn failed_child_focus_after_card_departure_sets_focus_failed_notice() {
    let (mut rig, baseline, [first, _]) = child_focus_rig();
    click_child(&mut rig, &first);
    let parent = rig.view().ui().selected_pane.clone().unwrap();
    rig.event(SidebarEvent::PaneClosed { pane_id: parent });
    assert!(rig.view().ctx().current.row_owning_pane(&first).is_none());
    rig.state.on_focus_failed(first);
    assert_eq!(rig.view().ui().baseline_pane, Some(baseline));
    assert!(rig.view().ui().browse.is_none());
    assert!(rig.view().ctx().health.alert.is_none());
    assert_eq!(
        rig.view().ui().notice,
        Some(render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        })
    );
}

#[test]
fn child_entry_focus_rollback_label_names_child_not_parent() {
    let (mut rig, _, [first, second]) = child_focus_rig();
    let mut snapshot = rig.view().ctx().current.clone();
    let row = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1];
    row.as_agent_mut().unwrap().sub_agents[1].petname = Some("scout".into());
    rig.fold(snapshot, SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, Instant::now())
        .unwrap();

    click_child(&mut rig, &first);
    assert_eq!(
        rig.view()
            .ctx()
            .focus_rollback
            .as_ref()
            .map(|rb| rb.label.as_str()),
        Some("child-0"),
        "child focus without petname names the child entry, not the parent card"
    );

    click_child(&mut rig, &second);
    assert_eq!(
        rig.view()
            .ctx()
            .focus_rollback
            .as_ref()
            .map(|rb| rb.label.as_str()),
        Some("@scout"),
        "child focus with petname names @petname, not the parent card"
    );

    rig.state.pane.click_guard = None;
    let parent_row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    rig.state
        .apply_input(
            [Wakeup::MouseClick {
                column: 1,
                row: parent_row,
            }],
            &mut rig.terminal,
        )
        .unwrap();
    assert_eq!(
        rig.view()
            .ctx()
            .focus_rollback
            .as_ref()
            .map(|rb| rb.label.as_str()),
        Some("parent-at-click"),
        "parent card focus still names the parent card"
    );
}

fn picked_focus_rig() -> (Rig, PaneId, PaneId) {
    let mut rig = Rig::new();
    let baseline = zellij("terminal_1");
    let picked = zellij("terminal_2");
    rig.fold(
        snapshot_with_focused_pane(&rig.ws, baseline.clone()),
        SnapshotSource::Produced,
    );
    rig.state
        .paint_now(&mut rig.terminal, Instant::now())
        .unwrap();
    let row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    assert_eq!(rig.view().ui().drawn_selection, Some(picked.to_string()));
    (rig, baseline, picked)
}

#[test]
fn focus_failure_rolls_back_and_paints_a_notice_even_after_intent_adoption() {
    for adopted in [false, true] {
        let (mut rig, baseline, picked) = picked_focus_rig();
        if adopted {
            let anchor =
                requested_focus_anchor(picked.clone(), 2, crate::utils::time::unix_now_ms(), None);
            crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
            rig.state.fold_focus_intent(anchor.clone());
            assert!(
                rig.view().ui().browse.is_none(),
                "intent adoption already ended browsing"
            );
            assert_eq!(rig.view().ui().baseline_pane, Some(picked.clone()));
            rig.view().ctx().fold_inputs = Some(Arc::new(super::super::super::fetch::FoldInputs {
                sampled_at: Instant::now(),
                anchor: Some(anchor.clone()),
                filter: rig
                    .state
                    .inspect_view(|ui, _| ui.toggles.make_up_filter.clone()),
                stall: Vec::new(),
            }));
            assert!(crate::mux::focus_anchor::clear_matching(
                &rig.runtime,
                anchor.nonce
            ));
        }
        rig.state
            .on_wakeup(&mut rig.terminal, Wakeup::FocusFailed { pane: picked })
            .unwrap();
        rig.state
            .paint_now(&mut rig.terminal, Instant::now())
            .unwrap();
        assert_eq!(
            rig.view().ui().drawn_selection,
            Some(baseline.to_string()),
            "failed focus restores the pulled baseline"
        );
        assert!(rig.view().ui().browse.is_none());
        assert!(rig.view().ctx().health.alert.is_none());
        assert_eq!(
            rig.view().ui().notice,
            Some(render::PaneNotice::Failed {
                action: crate::diag::record::SidebarKeyAction::Focus,
            })
        );
        let theme = {
            let pane = &mut rig.state.pane;
            let mut guard = rig.state.views.rig(&pane.config.own_pane, pane.clock.now());
            let (_, context) = guard.pair();
            pane.ui.theme(&context.current.theme)
        };
        let frame = {
            let pane = &mut rig.state.pane;
            let mut guard = rig.state.views.rig(&pane.config.own_pane, pane.clock.now());
            let (ui, context) = guard.pair();
            render::compose_lines(&context.current, None, ui, &pane.ui, &theme, 80, 24)
        };
        assert!(
            frame
                .lines
                .iter()
                .any(|line| { line.to_string().contains("focus failed") })
        );
    }
    let (mut rig, baseline, picked) = picked_focus_rig();
    rig.state
        .apply_input([Wakeup::Key(KeyAction::Up)], &mut rig.terminal)
        .unwrap();
    rig.state
        .on_wakeup(&mut rig.terminal, Wakeup::FocusFailed { pane: picked })
        .unwrap();
    assert_eq!(rig.view().ui().selected_pane, Some(baseline));
    assert!(rig.view().ctx().health.alert.is_none());
    assert!(rig.view().ui().notice.is_none());
}

#[test]
fn focus_worker_reports_request_and_dispatch_errors_but_not_superseded_dispatch() {
    let rig = Rig::new();
    let (snapshot, _, _, _) = focus_fixture();
    let expected = snapshot.client_views;
    let mut moved = expected.clone();
    moved[0].pane_id = zellij("terminal_77");
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    let target = zellij("terminal_9");
    let plane = super::super::super::plane::DataPlane::detached();
    let peers = plane.focus_peers(
        rig.state.pane.config.instance_id.clone(),
        crate::diag::DiagSink::disabled(),
    );
    let lease = peers.arm(target.clone(), Instant::now());
    let requested = Some(fenced_request(&rig, &expected, moved));
    let outcome = finish_focus_request(
        &target,
        Some(&tx),
        requested,
        Some(&lease),
        None,
        None,
        |_| panic!("failed request must not dispatch"),
    );
    assert!(outcome.2.is_some());
    assert_eq!(
        rx.try_recv(),
        Ok(Wakeup::FocusFailed {
            pane: target.clone()
        })
    );
    assert!(
        !lease.is_current(),
        "rollback consumer must see the lease released"
    );
    for dispatched in [Err(FocusActionError::Superseded), Ok(false), Ok(true)] {
        let failed = dispatched.is_err();
        let requested = Some(fenced_request(&rig, &expected, expected.clone()));
        let lease = peers.arm(target.clone(), Instant::now());
        let outcome = finish_focus_request(
            &target,
            Some(&tx),
            requested,
            Some(&lease),
            None,
            None,
            |_| {
                assert!(lease.is_current(), "lease lasts through dispatch");
                dispatched.map_err(Into::into)
            },
        );
        assert!(!lease.is_current(), "dispatch return releases the lease");
        if failed {
            assert!(outcome.2.is_some());
            assert_eq!(
                rx.try_recv(),
                Ok(Wakeup::FocusFailed {
                    pane: target.clone()
                })
            );
        } else {
            assert!(
                rx.try_recv().is_err(),
                "superseded or successful dispatch is not a failure"
            );
        }
    }
    let lease = peers.arm(target.clone(), Instant::now());
    finish_focus_request(
        &target,
        None,
        None,
        Some(&lease),
        None,
        None,
        |_| unreachable!(),
    );
    assert!(!lease.is_current());

    // User focus failure appends R1 even when wake is None (dropped wakeup);
    // superseded and successful dispatches append nothing.
    let dir = tempfile::tempdir().unwrap();
    let diag =
        crate::diag::DiagSink::under(dir.path().to_path_buf(), rig.ws.clone(), "rimz-test", None);
    let key_diag = super::super::super::focus::FocusKeyDiag {
        diag: diag.clone(),
        target: Some("zsh".into()),
    };
    let nonce = crate::ids::FocusNonce::new();
    finish_focus_request(
        &target,
        None,
        Some(Ok(nonce)),
        None,
        None,
        Some(&key_diag),
        |_| Ok(false),
    );
    finish_focus_request(
        &target,
        None,
        Some(Ok(nonce)),
        None,
        None,
        Some(&key_diag),
        |_| Ok(true),
    );
    finish_focus_request(
        &target,
        None,
        Some(Ok(nonce)),
        None,
        None,
        Some(&key_diag),
        |_| {
            Err(super::super::super::focus::FocusFailure::Refused(
                "no pane hosts the agent now".into(),
            ))
        },
    );
    let log = std::fs::read_to_string(diag.log_path().unwrap()).expect("focus diag log");
    let events: Vec<_> = log
        .lines()
        .map(|line| {
            serde_json::from_str::<crate::diag::record::DiagEnvelope>(line)
                .unwrap()
                .event
        })
        .collect();
    assert_eq!(
        events,
        vec![crate::diag::record::DiagEvent::SidebarKeyFailed {
            action: crate::diag::record::SidebarKeyAction::Focus,
            target: Some("zsh".into()),
            error: "no pane hosts the agent now".into(),
        }]
    );
}

fn assert_failed_dispatch_restores_baseline(mux: MuxName) {
    use crate::mux::focus_anchor::{
        FocusActionRequest, dispatch_action_if_current, request_action_with_test_sample,
    };

    let (own, baseline, picked, client_id) = match mux {
        MuxName::Zellij => (
            zellij("terminal_10"),
            zellij("terminal_1"),
            zellij("terminal_2"),
            crate::ids::MuxClientId::Zellij(1),
        ),
        MuxName::Tmux => (
            tmux("%10"),
            tmux("%1"),
            tmux("%2"),
            crate::ids::MuxClientId::Tmux("test-client".to_owned()),
        ),
    };
    let mut rig = Rig::with_own_pane(own.clone());
    let panes = [baseline.clone(), picked.clone()]
        .into_iter()
        .map(|id| {
            let mut working = pane("terminal_1", "view_1");
            working.pane_id = id;
            working.view_kind = Some(match mux {
                MuxName::Zellij => crate::ids::ViewKind::Tab,
                MuxName::Tmux => crate::ids::ViewKind::Window,
            });
            working
        })
        .collect();
    let mut native = snapshot_with_panes(&rig.ws, panes);
    native.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    native.own_view = Some(SidebarOwnView {
        sibling_count: 3,
        working_pane_ids: vec![baseline.clone(), picked.clone()],
        own_view_is_daemon: false,
    });
    native.focused_pane = Some(baseline.clone());
    native.viewed_panes = vec![baseline.clone()];
    native.client_views = vec![crate::pane::ClientPaneView {
        client_id,
        pane_id: baseline.clone(),
    }];
    rig.fold(native.clone(), SnapshotSource::Produced);
    native.focused_pane = Some(own.clone());
    native.viewed_panes = vec![own.clone()];
    native.client_views[0].pane_id = own;
    rig.fold(native.clone(), SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, Instant::now())
        .unwrap();
    assert_eq!(rig.view().ui().drawn_selection, Some(baseline.to_string()));
    let row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    let outcome = rig
        .state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    assert!(
        outcome
            .effects
            .contains(&InputEffect::Focus(picked.clone()))
    );
    assert_eq!(rig.view().ui().drawn_selection, Some(picked.to_string()));

    let nonce = request_action_with_test_sample(
        &rig.runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id: picked.clone(),
            source_pane: None,
            origin: FocusOrigin::User,
            input_at_ms: None,
            repair_generation: None,
            expected_pre_action: Some(&native.client_views),
            placement: None,
            order: None,
        },
        || Ok(native.client_views.clone()),
        crate::utils::time::unix_now_ms,
    )
    .unwrap();
    let anchor = crate::mux::focus_anchor::load(&rig.runtime).unwrap();
    rig.state.fold_focus_intent(anchor.clone());
    assert!(
        rig.view().ui().browse.is_none(),
        "request adoption ended browsing before dispatch"
    );
    assert_eq!(rig.view().ui().baseline_pane, Some(picked.clone()));
    rig.view().ctx().fold_inputs = Some(Arc::new(super::super::super::fetch::FoldInputs {
        sampled_at: Instant::now(),
        anchor: Some(anchor),
        filter: rig
            .state
            .inspect_view(|ui, _| ui.toggles.make_up_filter.clone()),
        stall: Vec::new(),
    }));

    // A backend mismatch fails before spawning, but runs real dispatch-error cleanup.
    let rejecting_backend = crate::mux::backend_for(match mux {
        MuxName::Zellij => MuxName::Tmux,
        MuxName::Tmux => MuxName::Zellij,
    });
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    finish_focus_request(
        &picked,
        Some(&tx),
        Some(Ok(nonce)),
        None,
        None,
        None,
        |nonce| {
            dispatch_action_if_current(
                rejecting_backend.as_ref(),
                &rig.runtime,
                "rimz-test",
                &picked,
                None,
                nonce,
                || true,
            )
            .map_err(Into::into)
        },
    );
    assert!(
        crate::mux::focus_anchor::load(&rig.runtime).is_none(),
        "failed dispatch removed its request"
    );
    rig.state
        .on_wakeup(&mut rig.terminal, rx.try_recv().unwrap())
        .unwrap();
    rig.state
        .paint_now(&mut rig.terminal, Instant::now())
        .unwrap();
    assert_eq!(
        rig.view().ui().drawn_selection,
        Some(baseline.to_string()),
        "failed dispatch restores the pre-jump working-pane baseline while native focus stays on the sidebar"
    );
    assert!(rig.view().ctx().health.alert.is_none());
    assert_eq!(
        rig.view().ui().notice,
        Some(render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        })
    );
    rig.shared_fold(
        native,
        Arc::new(super::super::super::fetch::FoldInputs {
            sampled_at: Instant::now(),
            anchor: None,
            filter: rig
                .state
                .inspect_view(|ui, _| ui.toggles.make_up_filter.clone()),
            stall: Vec::new(),
        }),
    );
    rig.state
        .paint_now(&mut rig.terminal, Instant::now())
        .unwrap();
    assert_eq!(
        rig.view().ui().drawn_selection,
        Some(baseline.to_string()),
        "the next shared cut must not revive the failed target"
    );
}

#[test]
fn failed_tmux_dispatch_restores_baseline_while_sidebar_is_focused() {
    assert_failed_dispatch_restores_baseline(MuxName::Tmux);
}

#[test]
fn failed_zellij_dispatch_restores_baseline_while_sidebar_is_focused() {
    assert_failed_dispatch_restores_baseline(MuxName::Zellij);
}

/// Rules out the hypothesized late-confirmation A→B→A revert through `Fence`.
#[test]
fn clicked_selection_stays_painted_through_late_native_confirmation_and_fence() {
    let clock = LoopClock::play("2026-12-08T12:00:00Z".parse().unwrap());
    let mut rig = Rig::with_clock(None, BodyLens::default(), None, clock);
    let baseline = zellij("terminal_1");
    let target = zellij("terminal_2");
    let issued = rig.state.pane.clock.now_ms();
    let mut native = snapshot_with_focused_pane(&rig.ws, baseline.clone());
    native.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    native.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: baseline,
    }];
    native.panes_observed_at_ms = Some(issued - 1);
    rig.fold(native.clone(), SnapshotSource::Produced);
    rig.state.pane.dirty = true;
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();
    let row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    assert_eq!(
        rig.view().ui().drawn_selection,
        Some(target.to_string()),
        "click paint selects B"
    );
    let (tx, rx) = std::sync::mpsc::sync_channel(16);
    rig.state.pane.observe_tx = tx;
    let mut anchor = applied_focus_anchor(target.clone(), 2, issued, None);
    anchor.pre_action = native.client_views.clone();
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.state.pane.clock.advance(Duration::from_millis(500));
    rig.fold(native.clone(), SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();
    assert_eq!(rig.view().ui().drawn_selection, Some(target.to_string()));
    // Advance past the observation bound with unknown presence (an anchor without source_pane
    // fences stale A without failing).
    rig.state.pane.clock.advance(Duration::from_millis(2_100));
    let mut unknown_presence = native.clone();
    unknown_presence.presence = None;
    rig.fold(unknown_presence, SnapshotSource::Produced);
    assert!(
        rig.view().ctx().current.focused_pane.is_none(),
        "aged anchor fences stale A"
    );
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();
    assert_eq!(rig.view().ui().drawn_selection, Some(target.to_string()));
    rig.state.pane.clock.advance(Duration::from_millis(400));
    native.focused_pane = Some(target.clone());
    native.client_views[0].pane_id = target.clone();
    native.panes_observed_at_ms = Some(issued + 3_000);
    rig.fold(native, SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();
    assert_eq!(rig.view().ui().drawn_selection, Some(target.to_string()));
    for message in rx.try_iter() {
        if let ObserveMsg::OwnAnomaly { draft, .. } = message {
            assert_ne!(
                serde_json::to_value(draft.kind).unwrap()["cause"],
                "selection_changed"
            );
        }
    }
}

fn tmux(raw: &str) -> PaneId {
    PaneId::from_parts(MuxName::Tmux, raw)
}

fn tmux_subscription(raw: &str, window: &str, active: bool) -> ControlLine {
    ControlLine::Subscription {
        pane: raw.to_owned(),
        window: window.to_owned(),
        command: Some("zsh".to_owned()),
        active,
        title: None,
        floating: false,
    }
}

fn tmux_focus_snapshot(rig: &Rig, third_window: &str, stamp: u64) -> SidebarSnapshot {
    let panes = [("%1", "@1"), ("%2", "@2"), ("%3", third_window)]
        .into_iter()
        .map(|(raw, window)| {
            let mut result = pane(raw, window);
            result.pane_id = tmux(raw);
            result.view_kind = Some(crate::ids::ViewKind::Window);
            result
        })
        .collect();
    let mut result = snapshot_with_panes(&rig.ws, panes);
    result.panes_produced_at_ms = Some(stamp);
    result.panes_observed_at_ms = Some(stamp);
    result.focused_pane = Some(tmux("%1"));
    result.viewed_panes = vec![tmux("%1")];
    result.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Tmux("test-client".to_owned()),
        pane_id: tmux("%1"),
    }];
    result
}

#[test]
fn tmux_sidebar_departure_releases_parked_freeze_before_the_next_pull() {
    let own = tmux("%7");
    let mut producer = TmuxPresenceState::default();
    let mut sidebar = tmux_subscription("%7", "@1", false);
    if let ControlLine::Subscription { title, command, .. } = &mut sidebar {
        *title = Some(crate::pane::SIDEBAR_CHROME_TITLE.to_owned());
        *command = Some("rimz".to_owned());
    }
    for line in [tmux_subscription("%1", "@1", true), sidebar] {
        producer.apply(line, true);
    }
    let mut rig = Rig::with_own_pane(own.clone());
    let now = crate::utils::time::unix_now_ms();
    let mut pulled = tmux_focus_snapshot(&rig, "@1", now - 100);
    pulled.focused_pane = Some(own.clone());
    pulled.client_views[0].pane_id = own.clone();
    rig.fold(pulled, SnapshotSource::Produced);
    for event in project_presence(
        producer
            .apply(
                ControlLine::WindowPaneChanged {
                    window: "@1".to_owned(),
                    pane: "%7".to_owned(),
                },
                false,
            )
            .0,
    ) {
        rig.event(event);
    }
    {
        let pane = &mut rig.state.pane;
        let mut guard = rig.state.views.rig(&pane.config.own_pane, pane.clock.now());
        let (_, context) = guard.pair();
        pane.ui.theme(&context.current.theme);
    }
    layout_freeze::arm_freeze(rig.view().ui(), now as i64 - 6_000);
    assert!(rig.state.parked(now));
    let departure = project_presence(
        producer
            .apply(
                ControlLine::WindowPaneChanged {
                    window: "@1".to_owned(),
                    pane: "%1".to_owned(),
                },
                false,
            )
            .0,
    );
    assert_eq!(
        departure,
        vec![SidebarEvent::FocusChanged {
            focused: vec![tmux("%1")],
            unfocused: vec![],
        }]
    );
    for event in departure {
        rig.event(event);
    }
    assert!(
        rig.view().ui().freeze.is_none(),
        "departure releases in the event fold, not a later pull"
    );
    assert_eq!(
        rig.view().ctx().current.client_views[0].pane_id,
        own,
        "pull still reports the sidebar"
    );
}

fn assert_tmux_activation_selection(third_window: &str, line: ControlLine, expected: &str) {
    let mut producer = TmuxPresenceState::default();
    for line in [
        tmux_subscription("%1", "@1", true),
        tmux_subscription("%2", "@2", true),
        tmux_subscription("%3", third_window, false),
        ControlLine::SeedPane {
            pane: "%1".to_owned(),
            window: "@1".to_owned(),
            x: 0,
            width: 80,
            window_width: 80,
            session: "$1".to_owned(),
            window_active: true,
        },
    ] {
        assert!(producer.apply(line, true).0.is_empty());
    }
    let mut rig = Rig::new();
    let stamp = crate::utils::time::unix_now_ms() - 100;
    rig.fold(
        tmux_focus_snapshot(&rig, third_window, stamp),
        SnapshotSource::Produced,
    );
    assert_eq!(rig.view().ui().selected_pane, Some(tmux("%1")));
    let clients = rig.view().ctx().current.client_views.clone();
    for event in project_presence(producer.apply(line, false).0) {
        let envelope = SidebarEventEnvelope::new(
            rig.ws.clone(),
            Some("rimz-test".to_owned()),
            stamp + 10,
            event,
        );
        rig.record_event(&envelope);
        rig.state.on_event(&mut rig.terminal, envelope);
    }
    assert_eq!(rig.view().ctx().current.client_views, clients);
    assert_eq!(
        rig.view().ui().selected_pane,
        Some(tmux(expected)),
        "interim selection"
    );
    rig.fold(
        tmux_focus_snapshot(&rig, third_window, stamp),
        SnapshotSource::Produced,
    );
    assert_eq!(
        rig.view().ui().selected_pane,
        Some(tmux(expected)),
        "produced/final selection"
    );
    let mut latest = tmux_focus_snapshot(&rig, third_window, stamp + 20);
    if third_window == "@1" {
        latest.focused_pane = Some(tmux("%3"));
        latest.viewed_panes = vec![tmux("%3")];
        latest.client_views[0].pane_id = tmux("%3");
    }
    rig.fold(latest, SnapshotSource::Produced);
    assert_eq!(
        rig.view().ui().selected_pane,
        Some(tmux(expected)),
        "following pull selection"
    );
}

#[test]
fn hidden_window_pane_changed_must_not_select_phantom() {
    assert_tmux_activation_selection(
        "@2",
        ControlLine::WindowPaneChanged {
            window: "@2".to_owned(),
            pane: "%3".to_owned(),
        },
        "%1",
    );
}

#[test]
fn hidden_subscription_activation_must_not_select_phantom() {
    assert_tmux_activation_selection("@2", tmux_subscription("%3", "@2", true), "%1");
}

#[test]
fn current_window_focus_change_selects_and_stays_control() {
    assert_tmux_activation_selection(
        "@1",
        ControlLine::WindowPaneChanged {
            window: "@1".to_owned(),
            pane: "%3".to_owned(),
        },
        "%3",
    );
}

fn fenced_request(
    rig: &Rig,
    expected: &[crate::pane::ClientPaneView],
    sample: Vec<crate::pane::ClientPaneView>,
) -> std::result::Result<crate::ids::FocusNonce, crate::mux::focus_anchor::FocusActionError> {
    use crate::mux::focus_anchor::{FocusActionRequest, request_action_with_test_sample};
    request_action_with_test_sample(
        &rig.runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id: zellij("terminal_9"),
            source_pane: None,
            origin: FocusOrigin::AutomaticRepair,
            input_at_ms: None,
            repair_generation: Some(3),
            expected_pre_action: Some(expected),
            placement: None,
            order: None,
        },
        || Ok(sample),
        crate::utils::time::unix_now_ms,
    )
}

#[test]
fn focus_request_retries_mismatching_samples_until_the_fence_agrees() {
    let rig = Rig::new();
    let (snapshot, _, _, _) = focus_fixture();
    let expected = snapshot.client_views;
    let mut moved = expected.clone();
    moved[0].pane_id = zellij("terminal_77");
    let now = std::cell::Cell::new(1_000);
    let samples = std::cell::Cell::new(0);
    let outcome = request_focus_until(
        Some(2_000),
        &expected,
        || {
            samples.set(samples.get() + 1);
            let sample = if samples.get() <= 2 {
                &moved
            } else {
                &expected
            };
            fenced_request(&rig, &expected, sample.clone())
        },
        || now.get(),
        |delay| now.set(now.get() + duration_millis(delay)),
    );
    assert!(
        outcome.requested.expect("attempted").is_ok(),
        "one transient fence disagreement must not end repair"
    );
    assert_eq!(outcome.attempts, 3);
    assert_eq!(samples.get(), 3);
    assert_eq!(outcome.observed, expected);
    assert_eq!(now.get(), 1_200);
    assert_eq!(
        crate::mux::focus_anchor::load(&rig.runtime)
            .expect("accepted intent")
            .pane_id,
        zellij("terminal_9")
    );
}

#[test]
fn focus_request_deadline_keeps_the_last_mismatching_sample() {
    let rig = Rig::new();
    let (snapshot, _, _, _) = focus_fixture();
    let expected = snapshot.client_views;
    let now = std::cell::Cell::new(1_000);
    let samples = std::cell::Cell::new(0);
    let sample = |number| {
        let mut view = expected.clone();
        view[0].pane_id = zellij(&format!("terminal_{number}"));
        view
    };
    let outcome = request_focus_until(
        Some(1_250),
        &expected,
        || {
            samples.set(samples.get() + 1);
            fenced_request(&rig, &expected, sample(100 + samples.get()))
        },
        || now.get(),
        |delay| now.set(now.get() + duration_millis(delay)),
    );
    assert_eq!(outcome.attempts, 3);
    assert_eq!(now.get(), 1_250);
    assert_eq!(outcome.observed, sample(103));
    assert!(
        matches!(outcome.requested, Some(Err(crate::mux::focus_anchor::FocusActionError::PreObservationChanged { observed })) if observed == sample(103))
    );
    assert!(crate::mux::focus_anchor::load(&rig.runtime).is_none());
}

#[test]
fn expired_focus_request_does_not_sample_or_write_an_intent() {
    let rig = Rig::new();
    let (snapshot, _, _, _) = focus_fixture();
    let expected = snapshot.client_views;
    let samples = std::cell::Cell::new(0);
    let outcome = request_focus_until(
        Some(1_000),
        &expected,
        || {
            samples.set(samples.get() + 1);
            fenced_request(&rig, &expected, expected.clone())
        },
        || 1_000,
        |_| panic!("expired repair must not sleep"),
    );
    assert!(outcome.requested.is_none());
    assert_eq!(outcome.attempts, 0);
    assert_eq!(samples.get(), 0);
    assert!(outcome.observed.is_empty());
    assert!(crate::mux::focus_anchor::load(&rig.runtime).is_none());
}

#[test]
fn focus_request_does_not_retry_one_shot_or_other_errors() {
    use crate::mux::focus_anchor::FocusActionError;
    for deadline in [None, Some(2_000)] {
        let outcome = request_focus_until(
            deadline,
            &[],
            || Err(FocusActionError::Superseded),
            || 1_000,
            |_| panic!("non-fence errors must not retry"),
        );
        assert_eq!(outcome.attempts, 1);
        assert!(matches!(
            outcome.requested,
            Some(Err(FocusActionError::Superseded))
        ));
    }
    let outcome = request_focus_until(
        None,
        &[],
        || {
            Err(FocusActionError::PreObservationChanged {
                observed: Vec::new(),
            })
        },
        || 1_000,
        |_| panic!("one-shot requests must not retry"),
    );
    assert_eq!(outcome.attempts, 1);
    assert!(outcome.requested.expect("attempted").is_err());
}

#[test]
fn focus_request_stamps_the_input_instant_not_the_dispatch_instant() {
    use crate::sidebar_pane::app::focus::input_at_ms;
    let epoch = Timestamp::now();
    let clock = LoopClock::play(epoch);
    let clicked = clock.now();
    clock.advance(Duration::from_millis(250));
    let pressed_ms = epoch.as_millisecond() as u64;
    assert_eq!(
        input_at_ms(&clock, clicked, Some(crate::ids::FocusNonce::new())),
        Some(pressed_ms)
    );
    assert_eq!(clock.now_ms(), pressed_ms + 250);
    assert_eq!(
        input_at_ms(&clock, clicked, None),
        None,
        "repairs carry no input stamp"
    );
}

#[test]
fn foreign_strand_has_no_effect_while_own_strand_waits_for_a_working_row() {
    let own = zellij("terminal_0");
    let foreign = zellij("terminal_2");
    let mut rig = Rig::with_own_pane(own.clone());
    crate::diag::focus_repair::take_appends();
    let strand = |pane_id: PaneId, generation| SidebarEvent::FocusStranded {
        clients: vec![crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: pane_id.clone(),
        }],
        pane_id,
        generation,
    };

    rig.event(strand(foreign.clone(), 1));
    assert!(rig.state.pane.pending_focus_repair.is_none());
    assert!(rig.next_request().is_none());
    assert_eq!(crate::diag::focus_repair::take_appends(), 0);

    rig.event(strand(own.clone(), 2));
    let pending = rig
        .state
        .pane
        .pending_focus_repair
        .as_ref()
        .expect("own repair");
    assert_eq!(pending.pane_id, own);
    assert_eq!(pending.generation, 2);
    assert!(rig.next_request().expect("fresh panes").is_fresh_panes());
    assert_eq!(crate::diag::focus_repair::take_appends(), 0);

    rig.event(strand(foreign, 3));
    assert_eq!(
        rig.state
            .pane
            .pending_focus_repair
            .as_ref()
            .expect("own repair")
            .generation,
        2,
    );
    assert!(rig.next_request().is_none());
    assert_eq!(crate::diag::focus_repair::take_appends(), 0);
}

#[test]
fn focus_stranded_targets_recent_own_pane_events_only() {
    let (snapshot, sidebar, _first_work, second_work) = focus_fixture();
    let ui = render::ViewState {
        baseline_pane: Some(second_work.clone()),
        ..Default::default()
    };

    assert_eq!(
        focus_stranded_target(
            &snapshot,
            &ui,
            &sidebar,
            &snapshot.client_views,
            &sidebar,
            1_000,
            1_050,
        )
        .ok(),
        Some(second_work.clone()),
    );

    let foreign = PaneId::from_parts(MuxName::Zellij, "terminal_99");
    let ui = render::ViewState {
        baseline_pane: Some(second_work.clone()),
        ..Default::default()
    };
    assert_eq!(
        focus_stranded_target(
            &snapshot,
            &ui,
            &sidebar,
            &snapshot.client_views,
            &foreign,
            1_000,
            1_050,
        )
        .ok(),
        None,
    );

    let now = 1_000 + duration_millis(FOCUS_STRANDED_EVENT_TTL) + 1;
    assert_eq!(
        focus_stranded_target(
            &snapshot,
            &ui,
            &sidebar,
            &snapshot.client_views,
            &sidebar,
            1_000,
            now,
        )
        .ok(),
        None,
    );
}

/// A deferred repair is retried for exactly as long as its evidence can still
/// authorize one: the retry window and `focus_stranded_target`'s freshness
/// bound are the same TTL, so a repair is never dropped while it would still be
/// honored, nor retried once it would be refused.
#[test]
fn focus_repair_retry_window_matches_the_strand_event_ttl() {
    let ttl = duration_millis(FOCUS_STRANDED_EVENT_TTL);
    assert!(focus_repair_still_viable(1_000, 1_000));
    assert!(focus_repair_still_viable(1_000, 1_000 + ttl));
    assert!(!focus_repair_still_viable(1_000, 1_000 + ttl + 1));
    // A clock that steps backwards leaves the repair viable rather than
    // abandoning it on a negative age.
    assert!(focus_repair_still_viable(1_000, 0));
}

#[test]
fn focus_stranded_uses_evidence_without_snapshot_client_agreement() {
    let (mut snapshot, sidebar, first_work, second_work) = focus_fixture();
    let evidence = snapshot.client_views.clone();
    snapshot.client_views[0].pane_id = first_work;
    let ui = render::ViewState {
        baseline_pane: Some(second_work.clone()),
        ..Default::default()
    };
    for presence in [snapshot.presence, None] {
        snapshot.presence = presence;
        assert_eq!(
            focus_stranded_target(&snapshot, &ui, &sidebar, &evidence, &sidebar, 1_000, 1_050).ok(),
            Some(second_work.clone()),
            "a settled strand must not wait for the pane frame's client sample",
        );
    }
}

#[test]
fn focus_stranded_keeps_empty_evidence_and_tmux_ambiguity_guards() {
    let (mut snapshot, sidebar, _first_work, _second_work) = focus_fixture();
    assert_eq!(
        focus_stranded_target(
            &snapshot,
            &ViewState::default(),
            &sidebar,
            &[],
            &sidebar,
            1_000,
            1_050,
        )
        .ok(),
        None,
    );
    let tmux_sidebar = PaneId::from_parts(MuxName::Tmux, "%10");
    snapshot.client_views[0].client_id = crate::ids::MuxClientId::Tmux("first".to_owned());
    snapshot.client_views[0].pane_id = tmux_sidebar.clone();
    snapshot.client_views.push(crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Tmux("second".to_owned()),
        pane_id: PaneId::from_parts(MuxName::Tmux, "%11"),
    });
    assert_eq!(
        focus_stranded_target(
            &snapshot,
            &ViewState::default(),
            &tmux_sidebar,
            &[],
            &tmux_sidebar,
            1_000,
            1_050,
        )
        .ok(),
        None,
    );
    snapshot.client_views.pop();
    let mut agreeing_clients = snapshot.client_views.clone();
    agreeing_clients.push(crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Tmux("second".to_owned()),
        pane_id: tmux_sidebar.clone(),
    });
    for views in [snapshot.client_views.clone(), agreeing_clients, Vec::new()] {
        snapshot.client_views = views;
        assert!(
            focus_stranded_target(
                &snapshot,
                &ViewState::default(),
                &tmux_sidebar,
                &[],
                &tmux_sidebar,
                1_000,
                1_050,
            )
            .ok()
            .is_some()
        );
    }
}

#[test]
fn focus_stranded_falls_back_to_working_sibling_when_baseline_is_missing() {
    let (snapshot, sidebar, first_work, _second_work) = focus_fixture();
    let ui = render::ViewState {
        baseline_pane: Some(PaneId::from_parts(MuxName::Zellij, "terminal_99")),
        ..Default::default()
    };

    assert_eq!(
        focus_stranded_target(
            &snapshot,
            &ui,
            &sidebar,
            &snapshot.client_views,
            &sidebar,
            1_000,
            1_050,
        )
        .ok(),
        Some(first_work),
    );

    let (mut snapshot, sidebar, _first_work, _second_work) = focus_fixture();
    if let Some(view) = &mut snapshot.own_view {
        view.working_pane_ids.clear();
    }

    assert_eq!(
        focus_stranded_target(
            &snapshot,
            &ViewState::default(),
            &sidebar,
            &snapshot.client_views,
            &sidebar,
            1_000,
            1_050,
        )
        .ok(),
        None,
    );
}

#[test]
fn focus_stranded_uses_settled_evidence_despite_stale_viewed_panes() {
    let (mut snapshot, sidebar, first_work, second_work) = focus_fixture();
    snapshot.viewed_panes = vec![sidebar.clone(), first_work];
    let ui = render::ViewState {
        baseline_pane: Some(second_work.clone()),
        ..Default::default()
    };

    assert_eq!(
        focus_stranded_target(
            &snapshot,
            &ui,
            &sidebar,
            &snapshot.client_views,
            &sidebar,
            1_000,
            1_050,
        )
        .ok(),
        Some(second_work.clone()),
    );
    snapshot.client_views.push(crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(2),
        pane_id: sidebar.clone(),
    });
    assert_eq!(
        focus_stranded_target(
            &snapshot,
            &ui,
            &sidebar,
            &snapshot.client_views,
            &sidebar,
            1_000,
            1_050,
        )
        .ok(),
        Some(second_work),
    );
}

#[test]
fn focus_stranded_repairs_multi_client_distinct_panes_through_plugin_pipe() {
    let (mut snapshot, sidebar, first_work, second_work) = focus_fixture();
    snapshot.client_views.push(crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(2),
        pane_id: first_work.clone(),
    });
    for viewed_panes in [
        vec![],
        vec![sidebar.clone()],
        vec![sidebar.clone(), first_work.clone()],
    ] {
        snapshot.viewed_panes = viewed_panes;
        assert_eq!(
            focus_stranded_target(
                &snapshot,
                &ViewState::default(),
                &sidebar,
                &snapshot.client_views,
                &sidebar,
                1_000,
                1_050,
            )
            .ok(),
            Some(first_work.clone()),
            "distinct client views repair on Zellij when a client sits on the stranded sidebar",
        );
    }

    // Without any client viewing the stranded sidebar, settled evidence still abstains.
    let no_stranded_client = vec![
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: first_work,
        },
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: second_work,
        },
    ];
    assert_eq!(
        focus_stranded_target(
            &snapshot,
            &ViewState::default(),
            &sidebar,
            &no_stranded_client,
            &sidebar,
            1_000,
            1_050,
        )
        .ok(),
        None,
    );
}

fn zellij(raw: &str) -> PaneId {
    PaneId::from_parts(crate::MuxName::Zellij, raw)
}

#[test]
fn focus_stranded_ignores_a_fresh_automatic_repair_overlay() {
    let (mut snapshot, sidebar, first_work, _) = focus_fixture();
    snapshot.viewed_panes = vec![sidebar.clone()];
    let evidence = snapshot.client_views.clone();
    let mut anchor = applied_focus_anchor(first_work.clone(), 0, 1_000, None);
    anchor.origin = FocusOrigin::AutomaticRepair;
    anchor.repair_generation = Some(1);
    anchor.pre_action = evidence.clone();
    let (snapshot, _, _) = crate::sidebar::fuse::fuse_owned(
        snapshot,
        crate::sidebar::event_store::EventStore::default(),
        Some(&crate::mux::focus_anchor::FocusPresentation::Target(
            Box::new(anchor),
        )),
        1_050,
    );
    assert!(snapshot.viewed_panes.contains(&sidebar));
    assert!(snapshot.viewed_panes.contains(&first_work));
    assert_eq!(snapshot.client_views, evidence);
    assert_eq!(
        focus_stranded_target(
            &snapshot,
            &ViewState::default(),
            &sidebar,
            &evidence,
            &sidebar,
            1_000,
            1_050,
        )
        .ok(),
        Some(first_work),
    );
}

fn applied_focus_anchor(
    pane_id: PaneId,
    viewport_row: isize,
    stamp_ms: u64,
    order: Option<crate::sidebar_pane::render::FrozenOrder>,
) -> crate::mux::focus_anchor::FocusAnchor {
    crate::mux::focus_anchor::FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".to_owned(),
        placement: Some(crate::mux::focus_anchor::FocusPlacement {
            row_id: pane_id.to_string(),
            viewport_row,
            held: std::collections::BTreeSet::new(),
        }),
        pane_id,
        origin: crate::mux::focus_anchor::FocusOrigin::User,
        repair_generation: None,
        input_at_ms: None,
        issued_at_ms: stamp_ms,
        applied_at_ms: Some(stamp_ms),
        state: crate::mux::focus_anchor::FocusIntentState::Applied,
        pre_action: Vec::new(),
        source_pane: None,
        order,
    }
}

fn requested_focus_anchor(
    pane_id: PaneId,
    viewport_row: isize,
    stamp_ms: u64,
    order: Option<crate::sidebar_pane::render::FrozenOrder>,
) -> crate::mux::focus_anchor::FocusAnchor {
    let mut anchor = applied_focus_anchor(pane_id, viewport_row, stamp_ms, order);
    anchor.applied_at_ms = None;
    anchor.state = crate::mux::focus_anchor::FocusIntentState::Requested;
    anchor
}

#[test]
fn a_hidden_fold_retires_its_anchor_in_scratch_after_a_shared_read() {
    let own = zellij("sidebar_0");
    let mut rig = Rig::with_own_pane(own.clone());
    {
        let mut view = rig.view();
        view.ctx().current.own_view = Some(own_view());
        view.ctx().current.viewed_panes.clear();
    }
    rig.views.lock().reconcile(
        &[crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(0),
            pane_id: own.clone(),
        }],
        true,
        rig.state.pane.clock.now(),
        Duration::from_secs(60),
    );
    rig.state.frame_timing();
    let shared = rig
        .views
        .lock()
        .presentation(&own, rig.state.pane.clock.now(), false)
        .0;
    rig.views.lock().reconcile(
        &[],
        true,
        rig.state.pane.clock.now(),
        Duration::from_secs(60),
    );
    rig.state.pane.optimistic_watch_until = None;
    let now_ms = rig.state.pane.clock.now_ms();
    let anchor = requested_focus_anchor(zellij("terminal_2"), 0, now_ms - 60_000, None);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.state.fold_transition(|state, v, prepared| {
        assert!(
            state
                .pending_focus_intent(v, prepared, now_ms, state.clock.now())
                .is_none()
        );
    });
    rig.flush_effects();
    assert!(crate::mux::focus_anchor::load(&rig.runtime).is_none());
    assert_eq!(
        rig.state
            .inspect_view(|_, view| view.retired_anchor.map(|(_, stamp)| stamp)),
        Some(anchor.issued_at_ms)
    );
    assert_eq!(
        rig.views.lock().retained(shared).unwrap().retired_anchor,
        None
    );
}

#[test]
fn focusing_sidebar_pane_survives_owner_and_hidden_tab_folds() {
    let mut pair = super::scroll::SharedPanes::new(MuxName::Tmux);
    pair.snapshot.pane_session_name = Some("rimz-test".to_owned());
    pair.clock.advance(Duration::from_secs(10));
    let runtime = pair.panes[0].runtime.clone();
    pair.panes[1].runtime = runtime.clone();
    pair.panes[1].state.pane.runtime = runtime.clone();
    pair.sample(&[(1, 0)]);
    for index in [0, 1] {
        pair.panes[index].state.drain_snapshot(false);
        pair.panes[index].flush_effects();
    }

    let target_sidebar = pair.panes[0].state.pane.config.own_pane.clone();
    let now_ms = pair.clock.now_ms();
    let anchor = requested_focus_anchor(target_sidebar.clone(), 42, now_ms, None);
    crate::mux::focus_anchor::store(&runtime, &anchor).expect("store sidebar focus anchor");

    // Both the watched tab-0 sidebar and the hidden Scratch tab-1 sidebar receive
    // the FocusIntent broadcast and fold a snapshot while the anchor is `Requested`.
    for index in [0, 1] {
        pair.panes[index].event(SidebarEvent::FocusIntent {
            pane_id: target_sidebar.clone(),
            nonce: anchor.nonce,
        });
    }
    pair.sample(&[(1, 0)]);
    for index in [0, 1] {
        pair.panes[index].state.drain_snapshot(false);
        pair.panes[index].flush_effects();
    }

    assert_eq!(
        crate::mux::focus_anchor::load(&runtime)
            .as_ref()
            .map(|loaded| (loaded.nonce, loaded.state)),
        Some((
            anchor.nonce,
            crate::mux::focus_anchor::FocusIntentState::Requested
        )),
        "neither the owner sidebar nor a hidden Scratch sibling may invalidate an in-flight sidebar focus anchor"
    );
}

#[test]
fn a_shared_fold_retires_its_anchor_in_that_view() {
    let own = zellij("sidebar_0");
    let mut rig = Rig::with_own_pane(own.clone());
    {
        let mut view = rig.view();
        let (_, context) = view.pair();
        context.current.own_view = Some(SidebarOwnView {
            working_pane_ids: vec![zellij("terminal_2")],
            ..own_view()
        });
        context.current.viewed_panes = vec![zellij("terminal_2")];
    }
    rig.views.lock().reconcile(
        &[crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(0),
            pane_id: own,
        }],
        true,
        rig.state.pane.clock.now(),
        Duration::from_secs(60),
    );
    let now_ms = rig.state.pane.clock.now_ms();
    let anchor = requested_focus_anchor(zellij("terminal_2"), 0, now_ms - 60_000, None);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.state.fold_transition(|state, v, prepared| {
        assert!(
            state
                .pending_focus_intent(v, prepared, now_ms, state.clock.now())
                .is_none()
        );
    });
    rig.flush_effects();
    assert!(crate::mux::focus_anchor::load(&rig.runtime).is_none());
    assert_eq!(
        rig.state
            .inspect_view(|_, view| view.retired_anchor.map(|(_, stamp)| stamp)),
        Some(anchor.issued_at_ms)
    );
    rig.view().ctx().current.viewed_panes.clear();
    rig.state.with_view_for_test(Route::READ, |_, _| {});
    rig.views.lock().reconcile(
        &[],
        true,
        rig.state.pane.clock.now(),
        Duration::from_secs(60),
    );
    rig.state.pane.optimistic_watch_until = None;
    rig.state.with_view_for_test(Route::READ, |_, _| {});
    assert_eq!(rig.state.inspect_view(|_, view| view.retired_anchor), None);
}

#[test]
fn retiring_focus_intent_fences_a_sample_taken_after_the_fold_started() {
    let mut rig = Rig::new();
    {
        // The intent targets a pane on this sidebar's viewed tab, which owns it.
        let mut view = rig.view();
        let (_, context) = view.pair();
        context.current.own_view = Some(crate::store::snapshot::SidebarOwnView {
            working_pane_ids: vec![zellij("terminal_2")],
            ..own_view()
        });
        context.current.viewed_panes = vec![zellij("terminal_2")];
    }
    let now_ms = rig.state.pane.clock.now_ms();
    let anchor = requested_focus_anchor(zellij("terminal_2"), 0, now_ms - 60_000, None);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    let stale_fold = Instant::now() - Duration::from_secs(1);
    let sampled_at = Instant::now();
    assert!(
        rig.state
            .fold_transition(|pane, v, prepared| {
                pane.pending_focus_intent(v, prepared, now_ms, stale_fold)
            })
            .is_none()
    );
    rig.flush_effects();
    assert!(crate::mux::focus_anchor::load(&rig.runtime).is_none());
    rig.view().ctx().fold_inputs = Some(Arc::new(super::super::super::fetch::FoldInputs {
        sampled_at,
        anchor: Some(anchor),
        filter: rig
            .state
            .inspect_view(|ui, _| ui.toggles.make_up_filter.clone()),
        stall: Vec::new(),
    }));
    assert!(
        matches!(
            rig.state.fold_transition(|pane, v, prepared| {
                pane.pending_focus_intent(v, prepared, now_ms, Instant::now())
            }),
            Some(FocusPresentation::Fence)
        ),
        "a pre-retirement sample cannot revive the removed anchor"
    );
}

#[test]
fn a_non_destination_is_offered_no_push_and_ignores_the_intent() {
    let own = zellij("terminal_99");
    let target = zellij("terminal_2");
    let mut rig = Rig::with_own_pane(own);
    let mut snapshot = snapshot_with_focused_pane(&rig.ws, zellij("terminal_1"));
    snapshot.own_view = Some(own_view());
    snapshot.viewed_panes.clear();
    rig.fold(snapshot, SnapshotSource::Produced);
    let projections = rig.state.pane.projections;
    let selected = rig.view().ui().selected_pane.clone();
    let anchor = requested_focus_anchor(target.clone(), 2, crate::utils::time::unix_now_ms(), None);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    let mut pending = rig.state.views.mirror().clone();
    pending.display_name = "waiting fold".to_owned();
    rig.send(rig.lazy_update(pending, SnapshotSource::Produced));
    let (push, _ack) = offer_push(&mut rig, anchor.clone());
    assert!(push.is_none(), "the host offers a non-owner no push");
    assert_eq!(
        rig.state.pane.projections, projections,
        "non-owner must leave the publication unread"
    );
    assert_eq!(rig.view().ctx().last_folded_focus_intent, None);
    assert_eq!(rig.view().ui().selected_pane, selected);
    assert_ne!(rig.view().ctx().current.display_name, "waiting fold");
    assert!(!rig.state.watched());
    rig.event(SidebarEvent::FocusIntent {
        pane_id: target,
        nonce: anchor.nonce,
    });
    assert_eq!(
        rig.state.pane.projections, projections,
        "a foreign intent leaves the publication unread"
    );
    assert_ne!(rig.view().ctx().current.display_name, "waiting fold");
    assert_eq!(rig.view().ctx().last_folded_focus_intent, None);
}

#[test]
fn focus_push_drains_a_pending_own_view_before_rejecting_the_owner() {
    let (mut pending, sidebar, first, target) = focus_fixture();
    let mut rig = Rig::with_own_pane(sidebar);
    rig.state.pane.prev_width = Some(80);
    pending.focused_pane = Some(first);
    pending.viewed_panes.clear();
    let mut seed = pending.clone();
    seed.own_view = Some(own_view());
    rig.fold(seed, SnapshotSource::Produced);
    let projections = rig.state.pane.projections;
    rig.send(rig.lazy_update(pending, SnapshotSource::Produced));
    rig.state
        .pane
        .paint_hold
        .engage(Instant::now(), crate::utils::time::unix_now_ms());
    let mut anchor =
        requested_focus_anchor(target.clone(), 2, crate::utils::time::unix_now_ms(), None);
    anchor.placement = None;
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    let (push, ack) = focus_push(&mut rig, anchor);
    rig.state.on_focus_push(push, &mut rig.terminal).unwrap();
    assert_eq!(
        ack.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty),
        "the pending owner must park, not report not_destination"
    );
    assert!(rig.state.pane.pending_focus_push.is_some());
    assert_eq!(rig.state.pane.projections, projections + 1);
    rig.state.pane.paint_hold.release();
    rig.paint(true);
    assert_eq!(
        rig.view().ui().drawn_selection.as_deref(),
        Some(target.to_string().as_str())
    );
    assert_push_report(&ack, &rig, PushVerdict::Painted, true);
}

#[test]
fn a_pushed_peer_whose_newer_fold_disagrees_still_prepares_folds_and_declines() {
    let mut rig = Rig::with_own_pane(zellij("terminal_99"));
    let target = zellij("terminal_2");
    // The host's fold at push puts the target in this sidebar's tab.
    let owned = snapshot_with_focused_pane(&rig.ws, zellij("terminal_1"));
    rig.send(rig.lazy_update(owned, SnapshotSource::Produced));
    assert!(rig.view().ctx().current.row_owning_pane(&target).is_none());
    let anchor = requested_focus_anchor(target, 2, crate::utils::time::unix_now_ms(), None);
    let nonce = anchor.nonce;
    let (push, ack) = focus_push(&mut rig, anchor);
    // A newer publication moves the target out of the tab before the peer folds.
    let mut moved = snapshot_with_focused_pane(&rig.ws, zellij("terminal_1"));
    moved.own_view = Some(own_view());
    moved.display_name = "new target".to_owned();
    rig.send(rig.lazy_update(moved, SnapshotSource::Produced));
    let mark = rig.state.pane.optimistic_watch_until;
    rig.state.on_focus_push(push, &mut rig.terminal).unwrap();
    assert_eq!(rig.state.pane.projections, 1);
    assert_eq!(rig.view().ctx().current.display_name, "new target");
    assert_eq!(rig.view().ctx().last_folded_focus_intent, Some(nonce));
    assert_eq!(
        rig.state.pane.optimistic_watch_until, mark,
        "a declining peer gets its watch mark back"
    );
    assert_push_report(&ack, &rig, PushVerdict::NotDestination, true);
}

#[test]
fn focus_push_and_datagram_fold_each_nonce_once_in_either_order() {
    for push_first in [true, false] {
        let mut rig = Rig::new();
        let first = zellij("terminal_1");
        let target = zellij("terminal_2");
        rig.fold(
            snapshot_with_focused_pane(&rig.ws, first.clone()),
            SnapshotSource::Produced,
        );
        let anchor =
            requested_focus_anchor(target.clone(), 2, crate::utils::time::unix_now_ms(), None);
        crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
        let event = SidebarEvent::FocusIntent {
            pane_id: target.clone(),
            nonce: anchor.nonce,
        };
        let (push, ack) = focus_push(&mut rig, anchor.clone());
        if !push_first {
            rig.event(event.clone());
        }
        rig.state.on_focus_push(push, &mut rig.terminal).unwrap();
        // The target shares this sidebar's tab, so the first delivery folds and the push paints.
        assert_push_report(&ack, &rig, PushVerdict::Painted, push_first);
        assert_eq!(rig.view().ui().selected_pane, Some(target));
        assert_eq!(
            rig.view().ctx().last_folded_focus_intent,
            Some(anchor.nonce)
        );
        let next_frame = Instant::now() + Duration::from_secs(1);
        rig.state.pane.next_frame = next_frame;
        rig.event(event);
        assert_eq!(
            rig.state.pane.next_frame, next_frame,
            "duplicate delivery must not fold again"
        );
    }
}

#[test]
fn only_cross_tab_or_unknown_ownership_jumps_use_the_host_push() {
    let mut rig = Rig::with_own_pane(zellij("terminal_99"));
    let plane = super::super::super::plane::DataPlane::detached();
    rig.state.pane.focus_peers = Some(plane.focus_peers(
        rig.state.pane.config.instance_id.clone(),
        crate::diag::DiagSink::disabled(),
    ));
    rig.view().ctx().current.own_view = Some(own_view());
    assert!(
        rig.state.focus_peers_for(&zellij("terminal_2")).is_some(),
        "cross-tab jumps push"
    );
    assert!(
        rig.state.focus_peers_for(&zellij("terminal_9")).is_none(),
        "same-tab jumps stay synchronous"
    );
    rig.view().ctx().current.own_view = None;
    assert!(
        rig.state.focus_peers_for(&zellij("terminal_9")).is_some(),
        "unknown ownership uses the bounded wait"
    );
}

#[test]
fn focus_push_paints_on_arrival_or_records_the_inline_hold() {
    for held in [false, true] {
        let (mut snapshot, sidebar, first, target) = focus_fixture();
        let mut rig = Rig::with_own_pane(sidebar);
        snapshot.focused_pane = Some(first);
        snapshot.viewed_panes.clear();
        rig.fold(snapshot, SnapshotSource::Produced);
        if held {
            rig.state
                .pane
                .paint_hold
                .engage(Instant::now(), crate::utils::time::unix_now_ms());
        }
        let mut anchor = requested_focus_anchor(target, 2, crate::utils::time::unix_now_ms(), None);
        anchor.placement = None;
        let (push, ack) = focus_push(&mut rig, anchor);
        rig.state.on_focus_push(push, &mut rig.terminal).unwrap();
        if held {
            assert_eq!(ack.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty));
            assert_eq!(
                rig.state
                    .pane
                    .pending_focus_push
                    .as_ref()
                    .unwrap()
                    .peer
                    .blocked_by,
                Some(PushBlock::PaintHold),
                "the handler must run the existing paint gates"
            );
            rig.state.pane.pending_focus_push.as_mut().unwrap().until = Instant::now();
            rig.paint(true);
            assert_push_report(&ack, &rig, PushVerdict::Expired, true);
        } else {
            assert_push_report(&ack, &rig, PushVerdict::Painted, true);
            assert!(rig.state.pane.pending_focus_push.is_none());
        }
    }
}

fn assert_foreign_focus_anchor_is_ignored(shared: bool) {
    let mut rig = Rig::new();
    let first = zellij("terminal_1");
    let target = zellij("terminal_2");
    rig.fold(
        snapshot_with_focused_pane(&rig.ws, first.clone()),
        SnapshotSource::Produced,
    );
    let mut anchor =
        requested_focus_anchor(target.clone(), 7, crate::utils::time::unix_now_ms(), None);
    anchor.session_name = "another-session".to_owned();
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).expect("store foreign anchor");

    for focused in [first, target] {
        let snapshot = snapshot_with_focused_pane(&rig.ws, focused.clone());
        if shared {
            rig.shared_fold(
                snapshot,
                Arc::new(super::super::super::fetch::FoldInputs {
                    anchor: Some(anchor.clone()),
                    ..Default::default()
                }),
            );
        } else {
            rig.fold(snapshot, SnapshotSource::Produced);
        }
        assert_eq!(rig.view().ui().selected_pane, Some(focused));
        assert!(rig.view().ui().pending_jump().is_none());
        assert_eq!(rig.view().ui().last_focus_anchor_ms, 0);
        assert_eq!(rig.view().ctx().confirmed_focus_intent_ms, 0);
        assert_eq!(
            crate::mux::focus_anchor::load(&rig.runtime)
                .expect("a foreign fold must not retire the anchor")
                .nonce,
            anchor.nonce,
        );
    }
}

#[test]
fn live_foreign_focus_anchor_is_neither_presented_nor_retired() {
    assert_foreign_focus_anchor_is_ignored(false);
}

#[test]
fn shared_foreign_focus_anchor_is_neither_presented_nor_retired() {
    assert_foreign_focus_anchor_is_ignored(true);
}

#[test]
fn older_shared_inputs_do_not_undo_a_consumed_focus_intent() {
    let mut rig = Rig::new();
    let first = zellij("terminal_1");
    let target = zellij("terminal_2");
    let snapshot = snapshot_with_focused_pane(&rig.ws, first);
    rig.fold(snapshot.clone(), SnapshotSource::Produced);
    let inputs = Arc::new(super::super::super::fetch::FoldInputs::default());
    let anchor = requested_focus_anchor(target.clone(), 7, crate::utils::time::unix_now_ms(), None);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.event(SidebarEvent::FocusIntent {
        pane_id: target.clone(),
        nonce: anchor.nonce,
    });
    assert_eq!(rig.view().ui().selected_pane, Some(target.clone()));
    assert_eq!(rig.view().ui().scroll_offset, 0);

    rig.deliver(FetchUpdate::Shared {
        update: Box::new(FetchUpdate::Snapshot {
            snapshot: Box::new(snapshot),
            phase: FetchPhase::Final,
            source: SnapshotSource::Produced,
        }),
        context: Arc::new(super::super::super::fetch::FoldShared {
            inputs,
            ..Default::default()
        }),
    });
    assert_eq!(
        rig.view().ui().selected_pane,
        Some(target),
        "an older shared cut must not rewind an already consumed focus intent"
    );
    assert_eq!(rig.view().ui().scroll_offset, 0);
    assert_eq!(
        crate::mux::focus_anchor::load(&rig.runtime).unwrap().nonce,
        anchor.nonce
    );
}

#[test]
fn shared_anchor_keeps_selection_and_fresh_nonce_pane_local() {
    let mut rig = Rig::new();
    let stamp = crate::utils::time::unix_now_ms();
    let old = applied_focus_anchor(zellij("terminal_1"), 7, stamp, None);
    let new = requested_focus_anchor(zellij("terminal_2"), 9, stamp + 1, None);
    rig.view().ctx().current = snapshot_with_focused_pane(&rig.ws, old.pane_id.clone());
    crate::mux::focus_anchor::store(&rig.runtime, &new).unwrap();
    rig.view().ctx().fold_inputs = Some(Arc::new(super::super::super::fetch::FoldInputs {
        anchor: Some(old.clone()),
        ..Default::default()
    }));
    rig.view().ui().selected_pane = Some(old.pane_id.clone());
    rig.view().ui().scroll_offset = 2;
    rig.state.fold_transition(PaneState::apply_focus_anchor);
    assert_eq!(rig.view().ui().pending_jump(), old.placement.as_ref());
    assert_eq!(
        rig.view().ui().scroll_offset,
        2,
        "apply the fold's anchor against this pane's selection"
    );

    rig.view().ui().selected_pane = Some(new.pane_id.clone());
    rig.view().ui().last_focus_anchor_ms = 0;
    rig.view().ui().scroll_offset = 2;
    rig.state.fold_transition(PaneState::apply_focus_anchor);
    assert_eq!(
        rig.view().ui().scroll_offset,
        2,
        "a different selection must not adopt the cached anchor"
    );
    assert_eq!(rig.view().ui().last_focus_anchor_ms, 0);

    rig.view().ui().selected_pane = Some(old.pane_id.clone());
    rig.view().ctx().confirmed_focus_intent_ms = old.issued_at_ms;
    rig.state.fold_transition(PaneState::apply_focus_anchor);
    assert_eq!(
        crate::mux::focus_anchor::load(&rig.runtime).unwrap().nonce,
        new.nonce,
        "live nonce comparison must preserve an intent written after the shared read"
    );
    assert_eq!(rig.view().ctx().confirmed_focus_intent_ms, 0);

    rig.view().ctx().fold_inputs = None;
    rig.view().ui().selected_pane = Some(new.pane_id.clone());
    rig.state.fold_transition(PaneState::apply_focus_anchor);
    assert_eq!(rig.view().ui().pending_jump(), new.placement.as_ref());
    assert_eq!(
        rig.view().ui().scroll_offset,
        2,
        "the event path reads the newer live anchor"
    );
}

#[test]
fn shared_focus_cut_converges_missed_intents_and_confirmation() {
    let mut rig = Rig::new();
    let first = zellij("terminal_1");
    let target = zellij("terminal_2");
    let snapshot = snapshot_with_focused_pane(&rig.ws, first.clone());
    rig.fold(snapshot.clone(), SnapshotSource::Produced);
    let stamp = crate::utils::time::unix_now_ms();
    let mut anchor = requested_focus_anchor(target.clone(), 7, stamp, None);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.shared_fold(
        snapshot.clone(),
        Arc::new(super::super::super::fetch::FoldInputs {
            anchor: Some(anchor.clone()),
            ..Default::default()
        }),
    );
    assert_eq!(rig.view().ui().selected_pane, Some(target.clone()));
    assert_eq!(rig.view().ui().scroll_offset, 0);

    anchor.state = crate::mux::focus_anchor::FocusIntentState::Applied;
    anchor.applied_at_ms = Some(stamp);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    let applied_inputs = Arc::new(super::super::super::fetch::FoldInputs {
        anchor: Some(anchor),
        ..Default::default()
    });
    let mut confirmed = snapshot.clone();
    confirmed.panes_observed_at_ms = Some(stamp);
    confirmed.focused_pane = Some(target.clone());
    confirmed.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: target.clone(),
    }];
    rig.shared_fold(confirmed, applied_inputs.clone());
    assert_eq!(rig.view().ui().selected_pane, Some(target.clone()));
    assert!(crate::mux::focus_anchor::load(&rig.runtime).is_none());

    rig.view().ui().scroll_offset = 3;
    rig.shared_fold(snapshot.clone(), applied_inputs);
    assert_eq!(rig.view().ui().selected_pane, Some(target));
    assert_eq!(rig.view().ui().scroll_offset, 3);
    rig.shared_fold(snapshot, Arc::default());
    assert_eq!(rig.view().ui().selected_pane, Some(first));
}

#[test]
fn older_shared_inputs_do_not_renew_an_observed_receipt() {
    let mut rig = Rig::new();
    rig.state.pane.diag = crate::diag::DiagSink::under(
        rig._dir.path().to_path_buf(),
        rig.ws.clone(),
        "rimz-test",
        None,
    );
    let trace = crate::StatePaths::class_path(
        rig._dir.path(),
        crate::disk::paths::Class::Audit,
        "notify.log.jsonl",
    );
    let mut snapshot = agent_snapshot(&rig.ws);
    let row = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0];
    row.last_activity = jiff::Timestamp::UNIX_EPOCH;
    if let Some(agent) = row.as_agent_mut() {
        agent.status = crate::agents::AgentStatus::Waiting;
    }
    let pane = row.pane.as_ref().unwrap().pane_id.clone();
    snapshot.focused_pane = Some(pane.clone());
    snapshot.viewed_panes = vec![pane];
    let inputs = Arc::default();
    crate::sidebar::read_marks::write_read_marks(&rig.runtime, ["agent-1".to_owned()], 1_000)
        .unwrap();
    rig.shared_fold(snapshot.clone(), inputs);
    assert!(
        !trace.exists(),
        "a stale cut must not emit another clear trace"
    );
    assert_eq!(
        crate::sidebar::read_marks::ReadMarks::load(&rig.runtime).cleared_at_ms("agent-1"),
        Some(1_000),
        "a stale shared receipt baseline must not renew a pane's existing clear"
    );
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .last_activity = jiff::Timestamp::now();
    rig.shared_fold(snapshot.clone(), Arc::default());
    let renewed =
        crate::sidebar::read_marks::ReadMarks::load(&rig.runtime).cleared_at_ms("agent-1");
    assert!(
        renewed > Some(1_000),
        "a new needs-a-look episode still receives a new receipt"
    );
    std::thread::sleep(Duration::from_millis(2));
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .last_activity = jiff::Timestamp::now();
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    rig.shared_fold(snapshot, Arc::default());
    assert!(
        crate::sidebar::read_marks::ReadMarks::load(&rig.runtime).cleared_at_ms("agent-1")
            > renewed,
        "a new unread episode still receives a new receipt"
    );
    assert!(
        trace.exists(),
        "the later attention episode emits its clear trace"
    );
}

#[test]
fn older_shared_inputs_preserve_a_consumed_native_focus_event() {
    let mut rig = Rig::new();
    let first = zellij("terminal_1");
    let target = zellij("terminal_2");
    let mut snapshot = snapshot_with_focused_pane(&rig.ws, first.clone());
    rig.fold(snapshot.clone(), SnapshotSource::Produced);
    let inputs = Arc::default();
    rig.event(SidebarEvent::FocusChanged {
        focused: vec![target.clone()],
        unfocused: vec![first],
    });
    assert_eq!(rig.view().ctx().current.focused_pane, Some(target.clone()));
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .name = "updated by pull".to_owned();
    rig.shared_fold(snapshot, inputs);
    assert!(
        rig.view()
            .ctx()
            .current
            .rows()
            .any(|row| row.name == "updated by pull"),
        "an older input cut still applies the complete pulled snapshot"
    );
    assert_eq!(
        rig.view().ctx().current.focused_pane,
        Some(target.clone()),
        "a live absence is not an intent-retirement fence over native focus"
    );
    assert_eq!(rig.view().ui().selected_pane, Some(target));
}

#[test]
fn rowless_focus_anchor_preserves_scroll_on_matching_fold() {
    let mut rig = Rig::new();
    let target = zellij("terminal_2");
    let stamp_ms = crate::utils::time::unix_now_ms();
    let snapshot = snapshot_with_focused_pane(&rig.ws, target.clone());
    let order = layout_freeze::capture_order(&snapshot, rig.view().ui());
    let mut anchor = applied_focus_anchor(target.clone(), 7, stamp_ms, Some(order.clone()));
    anchor.placement = None;
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).expect("store anchor");
    rig.view().ui().scroll_offset = 2;

    rig.fold(snapshot, SnapshotSource::Produced);

    assert_eq!(rig.view().ui().selected_pane, Some(target));
    assert_eq!(rig.view().ui().scroll_offset, 2);
    assert_eq!(rig.view().ui().last_focus_anchor_ms, stamp_ms);
    assert_eq!(rig.view().ui().freeze.as_ref().unwrap().frozen, order);
}

#[test]
fn fresh_requested_focus_anchor_installs_shared_hold_once() {
    let mut rig = Rig::new();
    let first = zellij("terminal_1");
    let target = zellij("terminal_2");
    let stamp_ms = crate::utils::time::unix_now_ms() - 1_000;
    let mut anchor = requested_focus_anchor(
        target.clone(),
        7,
        stamp_ms,
        Some(crate::sidebar_pane::render::FrozenOrder {
            groups: vec!["/repo/main".to_owned()],
            rows: vec![
                crate::sidebar_pane::render::FrozenRow {
                    id: target.to_string(),
                    pane: Some(target.to_string()),
                },
                crate::sidebar_pane::render::FrozenRow {
                    id: first.to_string(),
                    pane: Some(first.to_string()),
                },
            ],
            visible: HashSet::from([target.to_string()]),
        }),
    );
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).expect("store anchor");

    let snapshot = snapshot_with_focused_pane(&rig.ws, target.clone());
    let before = Timestamp::now().as_millisecond();
    rig.fold(snapshot, SnapshotSource::Produced);
    let after = Timestamp::now().as_millisecond();

    assert_eq!(rig.view().ui().selected_pane, Some(target.clone()));
    assert_eq!(rig.view().ui().scroll_offset, 0);
    assert_eq!(rig.view().ui().pending_jump(), anchor.placement.as_ref());
    assert_eq!(
        rig.view().ctx().current.worktree_groups[0]
            .rows
            .iter()
            .map(|row| row.pane.as_ref().expect("pane").pane_id.clone())
            .collect::<Vec<_>>(),
        vec![target.clone(), first],
        "fold snapshot adopts anchor row order before paint"
    );
    let hold = rig.view().ui().freeze.clone().expect("shared hold");
    assert_eq!(hold.frozen.visible, HashSet::from([target.to_string()]));
    assert!(
        (before..=after).contains(&hold.armed_ms),
        "adoption starts at the fold, not the anchor stamp"
    );

    rig.view().ui().scroll_offset = 4;
    rig.view().ui().request(ViewportIntent::DropJump);
    anchor.state = crate::mux::focus_anchor::FocusIntentState::Applied;
    anchor.applied_at_ms = Some(crate::utils::time::unix_now_ms());
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).expect("apply anchor");
    let snapshot = snapshot_with_focused_pane(&rig.ws, target);
    rig.fold(snapshot, SnapshotSource::Produced);

    assert_eq!(rig.view().ui().scroll_offset, 4);
    assert!(rig.view().ui().pending_jump().is_none());
    assert_eq!(rig.view().ui().last_focus_anchor_ms, stamp_ms);
}

#[test]
fn fresh_child_focus_anchor_selects_parent_and_queues_placement_and_hold() {
    let mut rig = Rig::new();
    let parent = zellij("terminal_2");
    let first = zellij("terminal_1");
    let child = zellij("terminal_child");
    let stamp_ms = crate::utils::time::unix_now_ms();
    let order = crate::sidebar_pane::render::FrozenOrder {
        groups: vec!["/repo/main".to_owned()],
        rows: vec![
            crate::sidebar_pane::render::FrozenRow {
                id: parent.to_string(),
                pane: Some(parent.to_string()),
            },
            crate::sidebar_pane::render::FrozenRow {
                id: first.to_string(),
                pane: Some(first.to_string()),
            },
        ],
        visible: HashSet::from([parent.to_string()]),
    };
    let mut anchor = requested_focus_anchor(child.clone(), 7, stamp_ms, Some(order.clone()));
    anchor.placement.as_mut().unwrap().row_id = parent.to_string();
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    let mut snapshot = snapshot_with_focused_pane(&rig.ws, parent.clone());
    let row = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )
    .iter_mut()
    .find(|row| row.pane.as_ref().unwrap().pane_id == parent)
    .unwrap();
    row.card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::default());
    row.as_agent_mut().unwrap().sub_agents.push(
        serde_json::from_value(serde_json::json!({
            "id": "child", "kind": "claude", "name": "explorer", "status": "running",
            "last_activity": snapshot.now, "pane": child,
        }))
        .unwrap(),
    );
    // The child's pane opened on this sidebar's tab, so its intent is this sidebar's.
    snapshot
        .own_view
        .as_mut()
        .unwrap()
        .working_pane_ids
        .push(child.clone());
    snapshot.focused_pane = Some(child);
    rig.fold(snapshot, SnapshotSource::Produced);
    assert_eq!(rig.view().ui().selected_pane, Some(parent));
    assert_eq!(rig.view().ui().scroll_offset, 0);
    assert_eq!(rig.view().ui().pending_jump(), anchor.placement.as_ref());
    assert_eq!(rig.view().ui().freeze.as_ref().unwrap().frozen, order);
    assert_eq!(rig.view().ui().last_focus_anchor_ms, stamp_ms);
}

#[test]
fn focus_anchor_stamp_applies_once() {
    let mut rig = Rig::new();
    let target = zellij("terminal_2");
    let stamp_ms = crate::utils::time::unix_now_ms();
    crate::mux::focus_anchor::store(
        &rig.runtime,
        &applied_focus_anchor(target.clone(), 7, stamp_ms, None),
    )
    .expect("store anchor");

    let snapshot = snapshot_with_focused_pane(&rig.ws, target.clone());
    rig.fold(snapshot, SnapshotSource::Produced);
    assert_eq!(rig.view().ui().scroll_offset, 0);
    assert!(rig.view().ui().pending_jump().is_some());

    rig.view().ui().scroll_offset = 4;
    rig.view().ui().request(ViewportIntent::DropJump);
    let snapshot = snapshot_with_focused_pane(&rig.ws, target);
    rig.fold(snapshot, SnapshotSource::Produced);

    assert_eq!(rig.view().ui().scroll_offset, 4);
    assert!(rig.view().ui().pending_jump().is_none());
}

#[test]
fn stale_focus_anchor_fences_unchanged_observation_to_unknown() {
    let mut rig = Rig::new();
    let target = zellij("terminal_2");
    let ttl_ms = crate::mux::focus_anchor::FOCUS_ANCHOR_FRESH.as_millis() as u64;
    let stale_stamp = crate::utils::time::unix_now_ms().saturating_sub(ttl_ms + 1);
    crate::mux::focus_anchor::store(
        &rig.runtime,
        &applied_focus_anchor(target.clone(), 7, stale_stamp, None),
    )
    .expect("store anchor");
    rig.view().ui().scroll_offset = 3;

    let snapshot = snapshot_with_focused_pane(&rig.ws, target);
    rig.fold(snapshot, SnapshotSource::Produced);

    assert_eq!(rig.view().ui().selected_pane, None);
    assert_eq!(rig.view().ui().scroll_offset, 3);
    assert_eq!(rig.view().ui().last_focus_anchor_ms, 0);
}

#[test]
fn superseding_client_observation_leaves_scroll_untouched() {
    let mut rig = Rig::new();
    let selected = zellij("terminal_2");
    let stamp_ms = crate::utils::time::unix_now_ms();
    let mut anchor = applied_focus_anchor(zellij("terminal_1"), 7, stamp_ms, None);
    anchor.pre_action = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(7),
        pane_id: anchor.pane_id.clone(),
    }];
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).expect("store anchor");
    rig.view().ui().scroll_offset = 3;

    let mut snapshot = snapshot_with_focused_pane(&rig.ws, selected.clone());
    snapshot.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    snapshot.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(7),
        pane_id: selected.clone(),
    }];
    rig.fold(snapshot, SnapshotSource::Produced);

    assert_eq!(rig.view().ui().selected_pane, Some(selected));
    assert_eq!(rig.view().ui().scroll_offset, 3);
    assert_eq!(rig.view().ui().last_focus_anchor_ms, 0);
}

#[test]
fn reload_key_preserves_control_reload_flow_without_freezing_order() {
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};

    let wakeup = Wakeup::Press {
        code: KeyCode::Char('R'),
        mods: KeyModifiers::NONE,
    };
    let mut rig = Rig::new();
    let (requests, received) = std::sync::mpsc::channel();
    rig.state.pane.request_reload = Box::new(move || {
        requests.send(()).unwrap();
    });
    rig.state.on_wakeup(&mut rig.terminal, wakeup).unwrap();
    assert_eq!(received.try_recv(), Ok(()));
    assert!(received.try_recv().is_err());
    assert!(
        rig.view().ui().freeze.is_none(),
        "reload must not freeze the refreshed order"
    );
}

#[test]
fn input_browse_arms_freeze_before_next_fold() {
    let mut rig = Rig::new();
    let panes = vec![pane("terminal_1", "tab_0"), pane("terminal_2", "tab_0")];
    let first = panes[0].pane_id.clone();
    let second = panes[1].pane_id.clone();
    rig.view().ctx().current = snapshot_with_panes(&rig.ws, panes);
    rig.view().ui().selected_pane = Some(first);
    rig.view().ui().selected_index = Some(0);
    {
        let mut guard = rig.view();
        let (ui, context) = guard.pair();
        ui.last_order = super::super::layout_freeze::capture_order(&context.current, ui);
    }

    rig.state
        .apply_input([Wakeup::Key(KeyAction::Down)], &mut rig.terminal)
        .unwrap();

    assert_eq!(rig.view().ui().selected_pane, Some(second));
    assert!(
        rig.view().ui().freeze.is_some(),
        "arrow-key browse arms the layout freeze immediately, without waiting for a fold"
    );
}

#[test]
fn browse_survives_a_frameless_escape_hatch_with_a_live_freeze() {
    let mut rig = Rig::new();
    let framed = agent_snapshot(&rig.ws);
    let selected = framed.worktree_groups[0].rows[0]
        .pane
        .as_ref()
        .unwrap()
        .pane_id
        .clone();
    rig.fold(framed.clone(), SnapshotSource::Produced);
    rig.input(KeyAction::Down);
    let browse = rig.view().ui().browse.clone();
    assert!(browse.is_some());
    assert!(rig.view().ui().freeze.is_some());
    assert_eq!(rig.view().ui().selected_pane, Some(selected.clone()));

    let mut frameless = framed.clone();
    frameless.panes_produced_at_ms = None;
    std::sync::Arc::make_mut(&mut frameless.worktree_groups).clear();
    rig.fold(frameless.clone(), SnapshotSource::Cached);
    assert_eq!(rig.view().ctx().gate.reject_streak, 1);
    assert_eq!(rig.view().ctx().current.panes_produced_at_ms, Some(1));
    assert_eq!(rig.view().ui().selected_pane, Some(selected.clone()));
    assert_eq!(rig.view().ui().browse, browse);

    let now_ms = jiff::Timestamp::now().as_millisecond();
    rig.view().ctx().gate.rejecting_since =
        Some(jiff::Timestamp::from_millisecond(now_ms - 1_000).unwrap());
    rig.fold(frameless, SnapshotSource::Cached);

    assert_eq!(rig.view().ctx().gate.reject_streak, 0);
    assert_eq!(rig.view().ctx().current.panes_produced_at_ms, None);
    assert!(rig.view().ctx().current.worktree_groups.is_empty());
    assert!(rig.view().ui().freeze.is_some());
    assert_eq!(rig.view().ui().selected_pane, Some(selected.clone()));
    assert_eq!(rig.view().ui().browse, browse);
    assert_eq!(rig.view().ui().selected_index, None);

    rig.fold(framed, SnapshotSource::Produced);

    assert_eq!(rig.view().ui().selected_pane, Some(selected));
    assert_eq!(rig.view().ui().browse, browse);
    assert_eq!(rig.view().ui().selected_index, Some(0));
}

#[test]
fn working_focus_without_a_client_sample_does_not_create_a_rank_hold() {
    let mut rig = Rig::new();
    let mut before = agent_snapshot(&rig.ws);
    set_agent_status(&mut before, crate::agents::AgentStatus::Running);
    let rows = Arc::make_mut(&mut Arc::make_mut(&mut before.worktree_groups)[0].rows);
    let focused = rows[0].pane.as_ref().unwrap().pane_id.clone();
    rows[0].attention_at_ms = Some(10);
    let mut other = rows[0].clone();
    other.id = "agent-2".into();
    other.pane = Some(pane("terminal_1", "tab_0"));
    other.attention_at_ms = Some(20);
    rows.push(other);
    before.focused_pane = Some(focused.clone());
    before.viewed_panes = vec![rig.state.pane.config.own_pane.clone()];
    before.sort_groups_for_presentation();
    rig.view().ctx().current = before.clone();
    rig.view().ui().selected_pane = Some(focused.clone());
    rig.view().ui().baseline_pane = Some(focused);
    assert!(!rig.views.lock().has_sample());

    let mut after = before;
    let row = Arc::make_mut(&mut Arc::make_mut(&mut after.worktree_groups)[0].rows)
        .iter_mut()
        .find(|row| row.id == "agent-1")
        .unwrap();
    row.as_agent_mut().unwrap().status = crate::agents::AgentStatus::Waiting;
    row.attention_at_ms = Some(30);
    rig.fold(after, SnapshotSource::Produced);
    assert_eq!(
        rig.view()
            .ctx()
            .current
            .rows()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        ["agent-1", "agent-2"]
    );
}

#[test]
fn answering_focused_agent_holds_the_pre_answer_order() {
    let mut rig = Rig::new();
    let mut before = agent_snapshot(&rig.ws);
    let selected = before.worktree_groups[0].rows[0]
        .pane
        .as_ref()
        .expect("agent pane")
        .pane_id
        .clone();
    let mut other = before.worktree_groups[0].rows[0].clone();
    other.id = "agent-2".to_owned();
    other.pane = Some(pane("terminal_1", "tab_0"));
    other.attention_score = 200;
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut before.worktree_groups)[0].rows)
        [0]
    .attention_score = 600;
    set_agent_status(&mut before, crate::agents::AgentStatus::Waiting);
    other.as_agent_mut().expect("agent row").status = crate::agents::AgentStatus::Running;
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut before.worktree_groups)[0].rows)
        .push(other);
    before.focused_pane = Some(selected.clone());
    before.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: selected.clone(),
    }];
    // Only the sidebar itself is viewed: the sidebar watches, and the fold stays independent of
    // the existing focus-read hold trigger.
    before.viewed_panes = vec![rig.state.pane.config.own_pane.clone()];
    before.sort_groups_for_presentation();
    let mut frame = super::super::super::fixtures::fold(
        before.clone(),
        Some(&rig.state.pane.config.own_pane),
        Vec::new(),
    )
    .frame
    .unwrap();
    Arc::make_mut(&mut frame).client_view_fresh = true;
    rig.views
        .lock()
        .reconcile_frame(&frame, rig.state.pane.clock.now(), Duration::from_secs(60));
    rig.view().ctx().current = before.clone();
    rig.view().ui().selected_pane = Some(selected.clone());
    rig.view().ui().baseline_pane = Some(selected);
    {
        let mut guard = rig.view();
        let (ui, context) = guard.pair();
        ui.last_order = super::super::layout_freeze::capture_order(&context.current, ui);
    }

    let mut after = before;
    after.panes_produced_at_ms = Some(2);
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut after.worktree_groups)[0].rows)
        [0]
    .attention_score = 200;
    set_agent_status(&mut after, crate::agents::AgentStatus::Running);
    let mut ranked = after.clone();
    ranked.sort_groups_for_presentation();
    assert_eq!(
        ranked.worktree_groups[0].rows[0].id, "agent-2",
        "the live rank moves the answered row down"
    );

    rig.fold(after.clone(), SnapshotSource::Produced);

    assert!(
        rig.view().ui().freeze.is_none(),
        "focus holds without a timer"
    );
    assert_eq!(
        rig.view().ctx().current.worktree_groups[0]
            .rows
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        vec!["agent-1", "agent-2"]
    );
    rig.state.pane.clock.advance(Duration::from_secs(31));
    rig.fold(after, SnapshotSource::Produced);
    assert_eq!(
        rig.view()
            .ctx()
            .current
            .rows()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        ["agent-1", "agent-2"]
    );
}

#[test]
fn mark_all_read_clears_every_unread_row_and_writes_receipts() {
    let mut rig = Rig::new();
    let mut snapshot = agent_snapshot(&rig.ws);
    let mut second = snapshot.worktree_groups[0].rows[0].clone();
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .id = "agent-1".to_owned();
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    second.id = "agent-2".to_owned();
    second.unread = true;
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)
        .push(second);
    rig.view().ctx().current = snapshot;
    rig.view().ui().unread_guard = Some("agent-1".to_owned());
    {
        let mut guard = rig.view();
        let (ui, context) = guard.pair();
        ui.last_order = super::super::layout_freeze::capture_order(&context.current, ui);
    }

    rig.input(KeyAction::MarkAllRead);

    assert!(
        rig.view()
            .ctx()
            .current
            .worktree_groups
            .iter()
            .flat_map(|group| group.rows.iter())
            .all(|row| !row.unread),
        "all unread bits clear locally"
    );
    assert_eq!(rig.view().ui().unread_guard, None);
    let marks = crate::sidebar::read_marks::ReadMarks::load(&rig.runtime);
    assert!(marks.cleared_at_ms("agent-1").is_some());
    assert!(marks.cleared_at_ms("agent-2").is_some());
    assert!(rig.state.pane.dirty);
    assert!(
        rig.next_request().is_some(),
        "mark-all schedules a convergence refetch"
    );
}

#[test]
fn pane_return_focuses_the_work_pane_the_room_frame_lists_beside_the_sidebar() {
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    let mut rig = Rig::new();
    let mut snapshot = process_snapshot(&rig.ws, 1);
    let remembered = pane("terminal_8", "tab_0").pane_id;
    let mut view = own_view();
    view.working_pane_ids.push(remembered.clone());
    view.sibling_count = 2;
    snapshot.own_view = Some(view);
    let own = rig.state.pane.config.own_pane.clone();
    let mut fold = super::super::super::fixtures::fold(snapshot.clone(), Some(&own), Vec::new());
    let frame = Arc::make_mut(fold.frame.as_mut().unwrap());
    let tab = frame
        .tabs
        .iter_mut()
        .find(|tab| tab.panes.iter().any(|pane| pane.pane_id == own))
        .unwrap();
    assert_eq!(
        tab.panes[0].pane_id.raw(),
        "terminal_9",
        "the first work pane"
    );
    tab.work_pane = Some(remembered.clone());
    rig.views.lock().fold = Some(Arc::new(fold));
    // An agent runs in the remembered pane, but `q` is no card act and carries no agent.
    let rows = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    );
    let mut agent = rows[0].clone();
    agent.id = "agent-8".to_owned();
    agent.name = "claude".to_owned();
    agent.pane = Some(pane("terminal_8", "tab_0"));
    agent.card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::default());
    rows.push(agent);
    rig.view().ctx().current = snapshot;
    let focus = vec![InputEffect::Return(remembered)];
    // The attach wire delivers the raw press; the key resolves only inside the reducer.
    let press = Wakeup::Press {
        code: KeyCode::Char('q'),
        mods: KeyModifiers::NONE,
    };
    let applied = rig.state.apply_input([press], &mut rig.terminal).unwrap();
    assert_eq!(applied.effects, focus, "a pressed q");
    assert!(
        rig.view().ctx().focus_rollback.is_some(),
        "q rolls back on failure"
    );
    assert_eq!(focus_agent(&mut rig), None, "q takes no hosting read");
    let applied = rig
        .state
        .apply_input([Wakeup::Key(KeyAction::PaneReturn)], &mut rig.terminal)
        .unwrap();
    assert_eq!(applied.effects, focus, "a resolved pane return");
}

#[test]
fn failed_return_focus_on_unowned_pane_sets_focus_failed_notice() {
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    let mut rig = Rig::new();
    let mut snapshot = process_snapshot(&rig.ws, 1);
    let unlisted = pane("terminal_88", "tab_0").pane_id;
    let mut view = own_view();
    view.working_pane_ids.push(unlisted.clone());
    view.sibling_count = 2;
    snapshot.own_view = Some(view);
    let own = rig.state.pane.config.own_pane.clone();
    let mut fold = super::super::super::fixtures::fold(snapshot.clone(), Some(&own), Vec::new());
    let frame = Arc::make_mut(fold.frame.as_mut().unwrap());
    let tab = frame
        .tabs
        .iter_mut()
        .find(|tab| tab.panes.iter().any(|pane| pane.pane_id == own))
        .unwrap();
    tab.work_pane = Some(unlisted.clone());
    rig.views.lock().fold = Some(Arc::new(fold));
    rig.view().ctx().current = snapshot;
    assert!(
        rig.view()
            .ctx()
            .current
            .row_owning_pane(&unlisted)
            .is_none(),
        "precondition: no row owns the return pane"
    );

    let press = Wakeup::Press {
        code: KeyCode::Char('q'),
        mods: KeyModifiers::NONE,
    };
    let applied = rig.state.apply_input([press], &mut rig.terminal).unwrap();
    assert_eq!(applied.effects, vec![InputEffect::Return(unlisted.clone())]);
    assert_eq!(
        rig.view().ctx().pending_input_focus.as_ref(),
        Some(&unlisted)
    );
    assert!(rig.view().ctx().focus_rollback.is_none());

    rig.state.pane.dirty = false;
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::FocusFailed {
                pane: unlisted.clone(),
            },
        )
        .unwrap();
    assert!(rig.view().ctx().pending_input_focus.is_none());
    assert_eq!(
        rig.view().ui().notice,
        Some(render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        }),
        "failed q focus on an unowned return pane must surface focus failed"
    );
    assert!(rig.state.pane.dirty, "notice must schedule a repaint");

    // A failure for a pane no longer pending must not set a notice.
    rig.view().ui().notice = None;
    rig.state
        .on_wakeup(&mut rig.terminal, Wakeup::FocusFailed { pane: unlisted })
        .unwrap();
    assert!(rig.view().ui().notice.is_none());
}

fn card_agent(kind: &str, session: &str) -> crate::sidebar_pane::app::focus::CardAgent {
    crate::sidebar_pane::app::focus::CardAgent {
        kind: crate::ids::AgentKind::new_unchecked(kind),
        session: session.into(),
    }
}

fn focus_agent(rig: &mut Rig) -> Option<crate::sidebar_pane::app::focus::CardAgent> {
    rig.view()
        .ctx()
        .focus_rollback
        .as_ref()
        .and_then(|rollback| rollback.agent.clone())
}

#[test]
fn a_card_focus_dispatches_only_to_the_pane_the_lookup_puts_its_agent_in() {
    use crate::sidebar_pane::app::focus::{CardHosting, vet_card_focus};
    let rig = Rig::new();
    let target = zellij("terminal_9");
    let agent = card_agent("claude", "agent-1");
    let failed = "the multiplexer could not be read: listing failed";
    let cases: [(std::result::Result<CardHosting, String>, Option<&str>); 5] = [
        (Ok(CardHosting::Unheld), None),
        (Ok(CardHosting::Pane(target.clone())), None),
        (
            Ok(CardHosting::Pane(zellij("terminal_4"))),
            Some("the agent is in pane zellij:terminal_4 now"),
        ),
        (
            Ok(CardHosting::Nowhere),
            Some("no pane hosts the agent now"),
        ),
        (Err(failed.to_owned()), Some(failed)),
    ];
    for (answer, refusal) in cases {
        let case = format!("{answer:?}");
        let anchor = requested_focus_anchor(target.clone(), 0, rig.state.pane.clock.now_ms(), None);
        crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let dispatched = std::cell::Cell::new(false);
        let outcome = finish_focus_request(
            &target,
            Some(&tx),
            Some(Ok(anchor.nonce)),
            None,
            None,
            None,
            |nonce| {
                vet_card_focus(Some(&agent), &target, nonce, &rig.runtime, None, |asked| {
                    assert_eq!(asked, &agent, "the read asks for the card's agent");
                    answer
                })
                .unwrap_or_else(|| {
                    dispatched.set(true);
                    Ok(true)
                })
            },
        );
        let Some(reason) = refusal else {
            assert!(dispatched.get(), "{case}");
            assert!(
                rx.try_recv().is_err(),
                "a dispatched focus reports no failure"
            );
            assert_eq!(crate::mux::focus_anchor::load(&rig.runtime), Some(anchor));
            continue;
        };
        assert!(!dispatched.get(), "a refusal dispatches nothing: {reason}");
        assert_eq!(outcome.2.as_deref(), Some(reason));
        assert_eq!(
            rx.try_recv(),
            Ok(Wakeup::FocusFailed {
                pane: target.clone(),
            })
        );
        assert!(rx.try_recv().is_err(), "a refusal reports once");
        assert_eq!(
            crate::mux::focus_anchor::load(&rig.runtime),
            None,
            "a refusal clears its own intent"
        );
    }

    let anchor = requested_focus_anchor(target.clone(), 0, rig.state.pane.clock.now_ms(), None);
    let newer = requested_focus_anchor(target.clone(), 0, rig.state.pane.clock.now_ms(), None);
    crate::mux::focus_anchor::store(&rig.runtime, &newer).unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    let input = crate::ids::FocusNonce::new();
    finish_focus_request(
        &target,
        Some(&tx),
        Some(Ok(anchor.nonce)),
        None,
        Some(input),
        None,
        |nonce| {
            vet_card_focus(Some(&agent), &target, nonce, &rig.runtime, None, |_| {
                Ok(CardHosting::Nowhere)
            })
            .unwrap_or_else(|| panic!("a refused focus must not dispatch"))
        },
    );
    assert_eq!(rx.try_recv(), Ok(Wakeup::FocusSuperseded { input }));
    assert_eq!(
        crate::mux::focus_anchor::load(&rig.runtime),
        Some(newer),
        "a refusal never clears another click's intent"
    );

    // A directory at the lock path fails the clear while this click's intent still stands.
    let lock = rig.runtime.focus_anchor_lock();
    let _ = std::fs::remove_file(&lock);
    std::fs::create_dir_all(&lock).unwrap();
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    let outcome = finish_focus_request(
        &target,
        Some(&tx),
        Some(Ok(anchor.nonce)),
        None,
        Some(input),
        None,
        |nonce| {
            vet_card_focus(Some(&agent), &target, nonce, &rig.runtime, None, |_| {
                Ok(CardHosting::Nowhere)
            })
            .unwrap_or_else(|| panic!("a refused focus must not dispatch"))
        },
    );
    assert_eq!(
        outcome.2.as_deref(),
        Some("no pane hosts the agent now"),
        "a refusal whose own intent could not be cleared still says why"
    );
    assert_eq!(
        rx.try_recv(),
        Ok(Wakeup::FocusFailed {
            pane: target.clone(),
        }),
    );
    assert_eq!(
        crate::mux::focus_anchor::load(&rig.runtime),
        Some(anchor.clone())
    );
    std::fs::remove_dir(&lock).unwrap();

    assert!(
        vet_card_focus(None, &target, anchor.nonce, &rig.runtime, None, |_| {
            panic!("an unkeyed focus takes no read")
        })
        .is_none()
    );
}

#[test]
fn a_card_focus_superseded_during_its_read_ends_silently() {
    use crate::sidebar_pane::app::focus::{CardHosting, vet_card_focus};
    let rig = Rig::new();
    let target = zellij("terminal_9");
    let plane = super::super::super::plane::DataPlane::detached();
    let peers = plane
        .focus_peers(
            rig.state.pane.config.instance_id.clone(),
            crate::diag::DiagSink::disabled(),
        )
        .without_push();
    let anchor = requested_focus_anchor(target.clone(), 0, rig.state.pane.clock.now_ms(), None);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    let lease = peers.arm(target.clone(), Instant::now());
    let verdict = vet_card_focus(
        Some(&card_agent("claude", "agent-1")),
        &target,
        anchor.nonce,
        &rig.runtime,
        Some(&lease),
        |_| {
            let _newer = peers.arm(target.clone(), Instant::now());
            Ok(CardHosting::Nowhere)
        },
    );
    assert!(
        matches!(verdict, Some(Ok(false))),
        "a click superseded during its read is superseded, not refused: {verdict:?}"
    );
    assert_eq!(crate::mux::focus_anchor::load(&rig.runtime), Some(anchor));
}

#[test]
fn a_card_focus_carries_the_agent_its_pane_shows_in_the_reducing_snapshot() {
    let (mut rig, _, [_, child]) = child_focus_rig();
    click_child(&mut rig, &child);
    assert_eq!(
        focus_agent(&mut rig),
        Some(card_agent("claude", "child-1")),
        "a child entry"
    );

    let (mut rig, _, _) = child_focus_rig();
    let parent = rig.state.views.mirror().worktree_groups[0].rows[1].clone();
    let line = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    rig.state.pane.click_guard = None;
    rig.state
        .apply_input(
            [Wakeup::MouseClick {
                column: 1,
                row: line,
            }],
            &mut rig.terminal,
        )
        .unwrap();
    assert_eq!(
        focus_agent(&mut rig),
        Some(card_agent("parent-at-click", &parent.id)),
        "the card's own agent"
    );
    rig.state.pane.click_guard = None;
    let press = |code| Wakeup::Press {
        code,
        mods: ratatui::crossterm::event::KeyModifiers::NONE,
    };
    rig.state
        .apply_input(
            [press(ratatui::crossterm::event::KeyCode::Enter)],
            &mut rig.terminal,
        )
        .unwrap();
    assert_eq!(
        focus_agent(&mut rig),
        Some(card_agent("parent-at-click", &parent.id)),
        "a pressed Enter"
    );

    // A provider registration re-keys the selected row on the same pane after the paint:
    // the focus carries the reducing snapshot's id.
    let mut snapshot = rig.state.views.mirror().clone();
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1]
    .id = "sess-registered".to_owned();
    rig.fold(snapshot, SnapshotSource::Produced);
    let applied = rig
        .state
        .apply_input(
            [press(ratatui::crossterm::event::KeyCode::Enter)],
            &mut rig.terminal,
        )
        .unwrap();
    assert_eq!(
        applied.effects,
        vec![InputEffect::Focus(parent.pane.unwrap().pane_id)]
    );
    assert_eq!(
        focus_agent(&mut rig),
        Some(card_agent("parent-at-click", "sess-registered"))
    );

    let (mut rig, _, picked) = picked_focus_rig();
    assert_eq!(
        rig.view().ctx().pending_input_focus,
        Some(picked),
        "the process row was focused"
    );
    assert_eq!(
        focus_agent(&mut rig),
        None,
        "a process row carries no agent"
    );
}

#[test]
fn an_awaited_entry_with_no_card_of_its_own_carries_its_holders_agent() {
    let (mut rig, _, _) = child_focus_rig();
    let awaited = zellij("terminal_30");
    let mut snapshot = rig.state.views.mirror().clone();
    let row = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[1];
    let parent = (row.id.clone(), row.pane.as_ref().unwrap().pane_id.clone());
    row.as_agent_mut().unwrap().awaited = vec![
        serde_json::from_value(serde_json::json!({
            "profile": "helper", "pane": awaited, "since": snapshot.now,
        }))
        .unwrap(),
    ];
    rig.fold(snapshot, SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, Instant::now())
        .unwrap();
    rig.state.pane.click_guard = None;
    let (column, line) = rig
        .state
        .pane
        .ui
        .interactions
        .line_for_target(&render::HitTarget::SubAgentPane(awaited))
        .expect("painted awaited entry");
    let applied = rig
        .state
        .apply_input(
            [Wakeup::MouseClick { column, row: line }],
            &mut rig.terminal,
        )
        .unwrap();
    assert_eq!(applied.effects, vec![InputEffect::Focus(parent.1)]);
    assert_eq!(
        focus_agent(&mut rig),
        Some(card_agent("parent-at-click", &parent.0))
    );
}

#[test]
fn a_refused_card_focus_rolls_the_selection_back_with_the_refusal_notice() {
    let (mut rig, baseline, picked) = picked_focus_rig();
    rig.state
        .on_wakeup(&mut rig.terminal, Wakeup::FocusFailed { pane: picked })
        .unwrap();
    assert_eq!(rig.view().ui().selected_pane, Some(baseline));
    assert!(rig.view().ctx().health.alert.is_none());
    assert_eq!(
        rig.view().ui().notice,
        Some(render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        })
    );
}

#[test]
fn finish_view_effects_never_blocks_on_focus_anchor_lock() {
    let mut rig = Rig::new();
    let first = zellij("terminal_1");
    let target = zellij("terminal_2");
    let snapshot = snapshot_with_focused_pane(&rig.ws, first);
    rig.fold(snapshot.clone(), SnapshotSource::Produced);

    let stamp = rig.state.pane.clock.now_ms();
    let mut anchor = requested_focus_anchor(target.clone(), 0, stamp, None);
    anchor.state = crate::mux::focus_anchor::FocusIntentState::Applied;
    anchor.applied_at_ms = Some(stamp);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();

    let mut confirmed = snapshot;
    confirmed.panes_observed_at_ms = Some(stamp);
    confirmed.focused_pane = Some(target.clone());
    confirmed.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: target,
    }];
    rig.send(FetchUpdate::Snapshot {
        snapshot: Box::new(confirmed),
        phase: FetchPhase::Final,
        source: SnapshotSource::Produced,
    });

    let lock_path = rig.runtime.focus_anchor_lock();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (unlock_tx, unlock_rx) = std::sync::mpsc::channel();
    let lock_held = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lock_held_bg = std::sync::Arc::clone(&lock_held);
    let holder = std::thread::spawn(move || {
        let _guard = crate::disk::lock::WorkspaceLock::acquire(&lock_path).unwrap();
        lock_held_bg.store(true, std::sync::atomic::Ordering::Release);
        locked_tx.send(()).unwrap();
        let _ = unlock_rx.recv_timeout(Duration::from_millis(500));
        lock_held_bg.store(false, std::sync::atomic::Ordering::Release);
    });
    locked_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let started = std::time::Instant::now();
    rig.state.on_snapshot();
    let elapsed = started.elapsed();
    let still_locked = lock_held.load(std::sync::atomic::Ordering::Acquire);

    let _ = unlock_tx.send(());
    holder.join().unwrap();
    rig.flush_effects();

    assert!(
        still_locked && elapsed < Duration::from_millis(200),
        "finish_view_effects blocked on focus-anchor.lock for {elapsed:?} (still_locked={still_locked})"
    );
    assert!(
        crate::mux::focus_anchor::load(&rig.runtime).is_none(),
        "background worker must clear the confirmed anchor once the lock releases"
    );
    assert_eq!(
        rig.state
            .inspect_view(|_, view| view.retired_anchor.map(|(_, at)| at)),
        Some(anchor.issued_at_ms),
        "retire_anchor must run on the render thread once clear_matching wins"
    );
}

#[test]
fn pending_read_mark_overlay_prevents_unread_flash_while_read_marks_lock_is_held() {
    let mut rig = Rig::new();
    let mut snapshot = agent_snapshot(&rig.ws);
    {
        let row = &mut std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )[0];
        row.unread = true;
    }
    rig.fold(snapshot.clone(), SnapshotSource::Produced);
    assert!(rig.state.views.mirror().rows().next().unwrap().unread);

    let lock_path = rig.runtime.read_marks_lock_path();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (unlock_tx, unlock_rx) = std::sync::mpsc::channel();
    let lock_held = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lock_held_bg = std::sync::Arc::clone(&lock_held);
    let holder = std::thread::spawn(move || {
        let _guard = crate::disk::lock::WorkspaceLock::acquire(&lock_path).unwrap();
        lock_held_bg.store(true, std::sync::atomic::Ordering::Release);
        locked_tx.send(()).unwrap();
        let _ = unlock_rx.recv_timeout(Duration::from_millis(500));
        lock_held_bg.store(false, std::sync::atomic::Ordering::Release);
    });
    locked_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let started = std::time::Instant::now();
    rig.state
        .on_input(Wakeup::Key(KeyAction::MarkAllRead), &mut rig.terminal)
        .unwrap();
    let elapsed = started.elapsed();
    let still_locked = lock_held.load(std::sync::atomic::Ordering::Acquire);

    // While read-marks.lock is still held (disk marks.json not yet updated), an
    // intervening fold with the pre-clear snapshot must not flash the row unread.
    rig.send(FetchUpdate::Snapshot {
        snapshot: Box::new(snapshot),
        phase: FetchPhase::Final,
        source: SnapshotSource::Produced,
    });
    rig.state.on_snapshot();
    let unread_during_inflight = rig.state.views.mirror().rows().next().unwrap().unread;

    let _ = unlock_tx.send(());
    holder.join().unwrap();
    rig.flush_effects();

    assert!(
        still_locked && elapsed < Duration::from_millis(200),
        "apply_read_clear blocked on read-marks.lock for {elapsed:?} (still_locked={still_locked})"
    );
    assert!(
        !unread_during_inflight,
        "in-flight pending read-mark overlay must prevent an intervening fold from flashing unread"
    );
    assert!(
        crate::sidebar::read_marks::ReadMarks::load(&rig.runtime)
            .cleared_at_ms("agent-1")
            .is_some(),
        "background worker must persist the read mark once read-marks.lock releases"
    );
}

#[cfg(unix)]
struct IsolatedZellijRoom {
    _temp: tempfile::TempDir,
    _shim_dir: tempfile::TempDir,
    project: std::path::PathBuf,
    workspace_id: WorkspaceId,
    state: crate::StatePaths,
    runtime: RuntimePaths,
    session: String,
    rig: Rig,
    wake_rx: std::sync::mpsc::Receiver<Wakeup>,
}

#[cfg(unix)]
impl IsolatedZellijRoom {
    fn new(session: &str, shim_panes_json: &str) -> Self {
        use crate::agents::AgentLifecycleObservation;
        use crate::agents::lifecycle::LifecycleSignal;
        use crate::store::event::EventEnvelope;

        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let run = temp.path().join("run");
        let project = temp.path().join("repo");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(&project).unwrap();

        let (shim_dir, shim) = crate::mux::zellij::tests::support::zellij_shim(
            r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/zellij.log"
if [ "$1" = "--version" ]; then printf 'zellij 0.44.3\n'; exit 0; fi
case " $* " in
  *" action list-clients "*)
    if [ -f "$dir/clients.txt" ]; then
      cat "$dir/clients.txt"
    else
      printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_1 rimz\n'
    fi
    ;;
  *" action list-panes --all --json "*)
    cat "$dir/panes.json"
    ;;
esac
exit 0
"#,
        );
        std::fs::write(shim_dir.path().join("panes.json"), shim_panes_json).unwrap();

        #[expect(
            unsafe_code,
            reason = "nextest runs each test in its own process, so process env edits are isolated"
        )]
        unsafe {
            std::env::set_var("RIMZ_HOME", &home);
            std::env::set_var("XDG_RUNTIME_DIR", &run);
            std::env::set_var("RIMZ_ZELLIJ_BIN", &shim);
        }

        let workspace_id = WorkspaceId::from_project_root(&project);
        let state = crate::StatePaths::for_workspace(workspace_id.clone()).unwrap();
        let runtime = RuntimePaths::for_workspace(workspace_id.clone()).unwrap();
        state.ensure_dirs().unwrap();
        runtime.ensure_dirs().unwrap();

        let record = crate::workspace::record::WorkspaceRecord {
            layout: 2,
            workspace_id: workspace_id.clone(),
            project_root: project.clone(),
            worktree_root: None,
            session_name: session.to_owned(),
            root_class: crate::workspace::RootClass::Repo,
            rimz_bin: None,
            rimz_build: None,
            host_pid_ns: None,
            pins: Default::default(),
            remote_control_off: Default::default(),
            agent_shell: None,
            terminal_path: None,
            skipped: Vec::new(),
            updated_at: Timestamp::now(),
        };
        std::fs::write(
            &state.workspace_record,
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();

        let mut obs = AgentLifecycleObservation::new(
            Some(crate::ids::AgentSessionId::from("live-1")),
            LifecycleSignal::Registered,
        );
        obs.pane_id = Some(zellij("terminal_2"));
        obs.worktree_path = Some(project.to_string_lossy().into_owned());
        let first = EventEnvelope::agent_lifecycle(
            workspace_id.clone(),
            session,
            "claude",
            "SessionStart",
            &obs,
        );
        crate::store::event_log::append(&state.events_log, &first).unwrap();

        let mut rig = Rig::with_own_pane(zellij("terminal_1"));
        rig.ws = workspace_id.clone();
        rig.runtime = runtime.clone();
        rig.state.pane.runtime = runtime.clone();
        rig.state.pane.config.room.workspace_id = workspace_id.clone();
        rig.state.pane.config.room.mux = MuxName::Zellij;
        rig.state.pane.config.room.session_name = session.to_owned();
        rig.state.pane.clock = LoopClock::wall();
        let (wake_tx, wake_rx) = std::sync::mpsc::sync_channel(32);
        rig.state.pane.wake = Some(wake_tx);
        rig.state.pane.focus_peers = None;

        let mut snapshot = agent_snapshot(&workspace_id);
        snapshot.pane_session_name = Some(session.to_owned());
        snapshot.presence = Some(crate::store::snapshot::SidebarPresence::Active);
        snapshot.focused_pane = Some(zellij("terminal_1"));
        snapshot.viewed_panes = vec![zellij("terminal_1")];
        snapshot.client_views = vec![crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: zellij("terminal_1"),
        }];
        snapshot.own_view = Some(SidebarOwnView {
            sibling_count: 1,
            working_pane_ids: vec![zellij("terminal_2")],
            own_view_is_daemon: false,
        });
        {
            let row = &mut std::sync::Arc::make_mut(
                &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
            )[0];
            row.id = "live-1".to_owned();
            row.name = "claude".to_owned();
            row.pane = Some(crate::pane::PaneRef {
                session_name: session.to_owned(),
                command: Some("claude".to_owned()),
                cwd: Some(project.to_string_lossy().into_owned()),
                ..pane("terminal_2", "tab_0")
            });
        }
        let group_key = snapshot.worktree_groups[0].key.clone();
        rig.view().ui().toggles.expanded_groups.insert(group_key);
        rig.fold(snapshot, SnapshotSource::Produced);
        rig.view().ui().selected_pane = Some(zellij("terminal_2"));
        rig.view().ui().selected_index = Some(0);
        rig.paint(true);

        Self {
            _temp: temp,
            _shim_dir: shim_dir,
            project,
            workspace_id,
            state,
            runtime,
            session: session.to_owned(),
            rig,
            wake_rx,
        }
    }

    fn write_topology(
        &self,
        produced_at_ms: u64,
        clients_withheld: bool,
        include_agent_pane: bool,
    ) {
        self.write_topology_with_writer(produced_at_ms, clients_withheld, include_agent_pane, None);
    }

    fn write_topology_with_writer(
        &self,
        produced_at_ms: u64,
        clients_withheld: bool,
        include_agent_pane: bool,
        writer: Option<crate::mux::zellij::pane_topology::TopologyWriter>,
    ) {
        use crate::mux::zellij::pane_topology::{
            PaneTopologyCache, PaneTopologyPane, TopologyClientView, TopologyClients, ZellijPaneId,
        };
        let mut panes = vec![PaneTopologyPane {
            id: 1,
            is_plugin: false,
            is_fullscreen: false,
            is_held: false,
            exited: false,
            is_suppressed: false,
            is_floating: false,
            tab_position: 0,
            tab_viewed: true,
            stable_tab_id: Some(0),
            tab_name: Some("tab-0".to_owned()),
            pane_columns: Some(30),
            pane_x: Some(0),
            title: Some("rimz".to_owned()),
            pane_command: Some("rimz".to_owned()),
            pane_cwd: Some(self.project.to_string_lossy().into_owned()),
            pane_pid: None,
            terminal_command: Some("rimz".to_owned()),
        }];
        if include_agent_pane {
            panes.push(PaneTopologyPane {
                id: 2,
                is_plugin: false,
                is_fullscreen: false,
                is_held: false,
                exited: false,
                is_suppressed: false,
                is_floating: false,
                tab_position: 0,
                tab_viewed: true,
                stable_tab_id: Some(0),
                tab_name: Some("tab-0".to_owned()),
                pane_columns: Some(80),
                pane_x: Some(30),
                title: Some("claude".to_owned()),
                pane_command: Some("claude".to_owned()),
                pane_cwd: Some(self.project.to_string_lossy().into_owned()),
                pane_pid: None,
                terminal_command: Some("claude".to_owned()),
            });
        }
        let cache = PaneTopologyCache {
            session_name: self.session.clone(),
            produced_at_ms,
            writer,
            focused_pane: Some(1),
            clients: Some(TopologyClients {
                human_clients: Some(1),
                viewed_panes: Some(vec![1]),
                views: vec![TopologyClientView {
                    client_id: 1,
                    pane_id: ZellijPaneId::Terminal(1),
                }],
            }),
            clients_withheld,
            panes,
        };
        std::fs::write(
            self.runtime.lane_path("pane-topology.json"),
            serde_json::to_vec(&cache).unwrap(),
        )
        .unwrap();
    }

    fn clear_shim_log(&self) {
        let _ = std::fs::remove_file(self._shim_dir.path().join("zellij.log"));
    }

    fn shim_log(&self) -> String {
        crate::mux::zellij::tests::support::shim_log(&self._shim_dir)
    }

    fn set_shim_panes(&self, panes_json: &str) {
        std::fs::write(self._shim_dir.path().join("panes.json"), panes_json).unwrap();
    }

    fn set_shim_clients(&self, clients_table: &str) {
        std::fs::write(self._shim_dir.path().join("clients.txt"), clients_table).unwrap();
    }

    fn press_enter_and_wait(&mut self) -> Wakeup {
        let before = self
            .rig
            .state
            .pane
            .clock
            .focus_calls
            .load(std::sync::atomic::Ordering::Relaxed);
        self.rig
            .state
            .on_input(Wakeup::Key(KeyAction::Enter), &mut self.rig.terminal)
            .unwrap();
        let after = self
            .rig
            .state
            .pane
            .clock
            .focus_calls
            .load(std::sync::atomic::Ordering::Relaxed);
        let (selected_pane, selected_index, rows) = {
            let mut view = self.rig.view();
            let (ui, ctx) = view.pair();
            (
                ui.selected_pane.clone(),
                ui.selected_index,
                ctx.current.rows().count(),
            )
        };
        assert_eq!(
            after,
            before + 1,
            "Enter must dispatch a focus call (selected_pane={selected_pane:?}, selected_index={selected_index:?}, rows={rows})",
        );
        loop {
            let wake = self
                .wake_rx
                .recv_timeout(Duration::from_secs(10))
                .unwrap_or_else(|err| {
                    panic!(
                        "focus worker outcome wakeup ({err}); shim log:\n{}",
                        self.shim_log()
                    )
                });
            if matches!(
                wake,
                Wakeup::FocusDispatched { .. }
                    | Wakeup::FocusFailed { .. }
                    | Wakeup::FocusSuperseded { .. }
            ) {
                return wake;
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn warm_focus_worker_reuses_rollup_cursor_with_zero_cold_parses_and_single_delta_fold() {
    use crate::agents::AgentLifecycleObservation;
    use crate::agents::lifecycle::LifecycleSignal;
    use crate::store::event::EventEnvelope;
    use std::sync::atomic::Ordering;

    let mut room = IsolatedZellijRoom::new("rimz-warm-focus", "[]");
    let panes_json = serde_json::json!([{
        "id": 2,
        "tab_id": 0,
        "tab_position": 0,
        "pane_command": "claude",
        "pane_cwd": room.project.to_string_lossy(),
    }])
    .to_string();
    room.set_shim_panes(&panes_json);
    room.write_topology(crate::utils::time::unix_now_ms(), false, true);

    // Seed a valid persisted `rollup.json` and stale `latest.json` so a cold
    // thread would read `latest.json` and cold-parse `rollup.json` on each click.
    let rollup_json = serde_json::json!({
        "version": 90,
        "extent": { "generation": 0, "offset": 0 },
        "raw_agents": [],
    });
    std::fs::write(
        room.state.rollup_cache().unwrap(),
        serde_json::to_vec(&rollup_json).unwrap(),
    )
    .unwrap();
    let stale_latest =
        SidebarSnapshot::build(room.workspace_id.clone(), Vec::new(), Timestamp::now());
    std::fs::write(
        room.state.latest_snapshot().unwrap(),
        serde_json::to_vec(&stale_latest).unwrap(),
    )
    .unwrap();

    // Click 1 warms the persistent focus worker's RollupCursor.
    assert!(matches!(
        room.press_enter_and_wait(),
        Wakeup::FocusDispatched { .. }
    ));

    // Append one new event and measure click 2 on the warm worker.
    let before_len = std::fs::metadata(&room.state.events_log).unwrap().len();
    let mut active = AgentLifecycleObservation::new(
        Some(crate::ids::AgentSessionId::from("live-1")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    active.pane_id = Some(zellij("terminal_2"));
    active.worktree_path = Some(room.project.to_string_lossy().into_owned());
    let delta_event = EventEnvelope::agent_lifecycle(
        room.workspace_id.clone(),
        &room.session,
        "claude",
        "UserPromptSubmit",
        &active,
    );
    crate::store::event_log::append(&room.state.events_log, &delta_event).unwrap();
    let delta_bytes = std::fs::metadata(&room.state.events_log).unwrap().len() - before_len;
    assert!(delta_bytes > 0);

    let rollup_before = crate::testkit::WORK_COUNTERS
        .rollup_bytes_parsed
        .load(Ordering::Relaxed);
    let latest_before = crate::testkit::WORK_COUNTERS
        .latest_bytes_parsed
        .load(Ordering::Relaxed);
    let read_before = crate::store::event_log::testkit::bytes_read_under(&room.state.events_log);

    assert!(matches!(
        room.press_enter_and_wait(),
        Wakeup::FocusDispatched { .. }
    ));

    let rollup_delta = crate::testkit::WORK_COUNTERS
        .rollup_bytes_parsed
        .load(Ordering::Relaxed)
        - rollup_before;
    let latest_delta = crate::testkit::WORK_COUNTERS
        .latest_bytes_parsed
        .load(Ordering::Relaxed)
        - latest_before;
    let read_delta =
        crate::store::event_log::testkit::bytes_read_under(&room.state.events_log) - read_before;

    assert_eq!(
        rollup_delta, 0,
        "warm focus worker must perform 0 cold rollup.json parses"
    );
    assert_eq!(
        latest_delta, 0,
        "warm focus worker must perform 0 latest.json parses"
    );
    assert_eq!(
        read_delta, delta_bytes,
        "warm focus worker must fold the appended delta at most once (expected {delta_bytes}, read {read_delta})"
    );

    // Click 3 with no new events appended must read 0 log bytes and 0 cache files.
    let read_before_idle =
        crate::store::event_log::testkit::bytes_read_under(&room.state.events_log);
    assert!(matches!(
        room.press_enter_and_wait(),
        Wakeup::FocusDispatched { .. }
    ));
    assert_eq!(
        crate::store::event_log::testkit::bytes_read_under(&room.state.events_log)
            - read_before_idle,
        0,
        "steady-state warm focus worker read with no new events must scan 0 log bytes"
    );
}

#[cfg(unix)]
#[test]
fn zellij_user_card_click_uses_single_focus_fork_and_falls_back_when_stale_or_withheld_or_missing()
{
    use crate::mux::zellij::tests::support::command_count;

    let mut room = IsolatedZellijRoom::new("rimz-single-fork", "[]");
    let authoritative_with_agent = serde_json::json!([{
        "id": 2,
        "tab_id": 0,
        "tab_position": 0,
        "pane_command": "claude",
        "pane_cwd": room.project.to_string_lossy(),
    }])
    .to_string();
    room.set_shim_panes(&authoritative_with_agent);

    let expected_pipe = r#"--session rimz-single-fork pipe --name rimz:focus_pane -- {"target":"terminal_2","source":"terminal_1"}"#;
    let exact_pipe_count = |log: &str| log.lines().filter(|line| *line == expected_pipe).count();

    // 1. Healthy fresh non-withheld topology hosting the clicked agent: 0 list-clients, 0
    //    list-panes, 0 focus-pane-id, 1 rimz:focus_pane pipe.
    room.write_topology(crate::utils::time::unix_now_ms(), false, true);
    room.clear_shim_log();
    assert!(matches!(
        room.press_enter_and_wait(),
        Wakeup::FocusDispatched { .. }
    ));
    let log = room.shim_log();
    assert_eq!(
        command_count(&log, "list-clients"),
        0,
        "fresh click log:\n{log}"
    );
    assert_eq!(
        command_count(&log, "list-panes"),
        0,
        "fresh click log:\n{log}"
    );
    assert_eq!(
        command_count(&log, "focus-pane-id"),
        0,
        "fresh click must not fall back to focus-pane-id:\n{log}"
    );
    assert_eq!(exact_pipe_count(&log), 1, "fresh click log:\n{log}");

    // 2. clients_withheld: falls back to live list-clients for pre_action, keeps 0 list-panes from
    //    fresh roster, still dispatches through the focus pipe.
    room.write_topology(crate::utils::time::unix_now_ms(), true, true);
    room.clear_shim_log();
    assert!(matches!(
        room.press_enter_and_wait(),
        Wakeup::FocusDispatched { .. }
    ));
    let log = room.shim_log();
    assert_eq!(
        command_count(&log, "list-clients"),
        1,
        "withheld log:\n{log}"
    );
    assert_eq!(command_count(&log, "list-panes"), 0, "withheld log:\n{log}");
    assert_eq!(
        command_count(&log, "focus-pane-id"),
        0,
        "withheld log:\n{log}"
    );
    assert_eq!(exact_pipe_count(&log), 1, "withheld log:\n{log}");

    // 3. Stale topology: falls back to live list-clients AND authoritative list-panes, still
    //    dispatches through the focus pipe.
    let stale_ms = crate::utils::time::unix_now_ms()
        .saturating_sub(crate::mux::PRESENCE_STAMP_FRESH.as_millis() as u64 + 10_000);
    room.write_topology(stale_ms, false, true);
    room.clear_shim_log();
    assert!(matches!(
        room.press_enter_and_wait(),
        Wakeup::FocusDispatched { .. }
    ));
    let log = room.shim_log();
    assert_eq!(command_count(&log, "list-clients"), 1, "stale log:\n{log}");
    assert_eq!(command_count(&log, "list-panes"), 1, "stale log:\n{log}");
    assert_eq!(command_count(&log, "focus-pane-id"), 0, "stale log:\n{log}");
    assert_eq!(exact_pipe_count(&log), 1, "stale log:\n{log}");

    // 4. Fresh topology omits terminal_2 for a runtime-visible agent (plugin-floor lag), while
    //    authoritative list-panes includes it: confirms once via list-panes and dispatches.
    room.write_topology(crate::utils::time::unix_now_ms(), false, false);
    room.clear_shim_log();
    assert!(matches!(
        room.press_enter_and_wait(),
        Wakeup::FocusDispatched { .. }
    ));
    let log = room.shim_log();
    assert_eq!(
        command_count(&log, "list-clients"),
        0,
        "lag confirm log:\n{log}"
    );
    assert_eq!(
        command_count(&log, "list-panes"),
        1,
        "lag confirm log:\n{log}"
    );
    assert_eq!(
        command_count(&log, "focus-pane-id"),
        0,
        "lag confirm log:\n{log}"
    );
    assert_eq!(exact_pipe_count(&log), 1, "lag confirm log:\n{log}");

    // 5. Fresh topology AND authoritative list-panes omit terminal_2: confirms once via list-panes
    //    and refuses without focusing.
    room.set_shim_panes("[]");
    room.write_topology(crate::utils::time::unix_now_ms(), false, false);
    room.clear_shim_log();
    assert!(matches!(
        room.press_enter_and_wait(),
        Wakeup::FocusFailed { .. }
    ));
    let log = room.shim_log();
    assert_eq!(
        command_count(&log, "list-clients"),
        0,
        "refusal log:\n{log}"
    );
    assert_eq!(command_count(&log, "list-panes"), 1, "refusal log:\n{log}");
    assert_eq!(
        command_count(&log, "focus-pane-id"),
        0,
        "refusal log:\n{log}"
    );
    assert_eq!(exact_pipe_count(&log), 0, "refusal log:\n{log}");

    // 6. AutomaticRepair still samples live list-clients even with fresh non-withheld topology, and
    //    dispatches through the presence focus pipe with the sidebar as source.
    room.write_topology(crate::utils::time::unix_now_ms(), false, true);
    room.clear_shim_log();
    let expected = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: zellij("terminal_1"),
    }];
    super::super::super::focus::spawn_pane_focus(
        &room.rig.state.pane.clock,
        Instant::now(),
        zellij("terminal_2"),
        Some(zellij("terminal_1")),
        &room.session,
        room.runtime.clone(),
        crate::mux::focus_anchor::FocusOrigin::AutomaticRepair,
        Some(expected),
        (None, None),
        Some(super::super::super::focus::FocusRepairDispatch {
            generation: 1,
            deadline_ms: Some(crate::utils::time::unix_now_ms() + 5_000),
        }),
        None,
        None,
        None,
        None,
        None,
        None,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && exact_pipe_count(&room.shim_log()) == 0 {
        std::thread::sleep(Duration::from_millis(10));
    }
    let log = room.shim_log();
    assert!(
        command_count(&log, "list-clients") >= 1,
        "AutomaticRepair must keep using live list-clients; log:\n{log}"
    );
    assert_eq!(
        command_count(&log, "focus-pane-id"),
        0,
        "AutomaticRepair must not use CLI focus-pane-id; log:\n{log}"
    );
    assert_eq!(
        exact_pipe_count(&log),
        1,
        "AutomaticRepair must dispatch rimz:focus_pane pipe; log:\n{log}"
    );
}

#[cfg(unix)]
#[test]
fn zellij_card_rpc_keeps_cli_focus_pane_id_routing() {
    use crate::mux::zellij::tests::support::command_count;
    use crate::sidebar_pane::app::card_commands::CardInput;
    use crate::sidebar_pane::{CardReply, CardRequest};

    let mut room = IsolatedZellijRoom::new("rimz-card-rpc", "[]");
    let authoritative_with_agent = serde_json::json!([{
        "id": 2,
        "tab_id": 0,
        "tab_position": 0,
        "pane_command": "claude",
        "pane_cwd": room.project.to_string_lossy(),
    }])
    .to_string();
    room.set_shim_panes(&authoritative_with_agent);
    room.write_topology(crate::utils::time::unix_now_ms(), false, true);
    let now = room.rig.state.pane.clock.now();
    let clients = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: zellij("terminal_2"),
    }];
    let mut sidebar_pane = pane("terminal_1", "tab_0");
    sidebar_pane.command = Some("rimz-sidebar".into());
    let mut frame = crate::sidebar::frame::assemble_frame(
        vec![sidebar_pane, pane("terminal_2", "tab_0")],
        room.rig.state.pane.clock.now_ms(),
        &room.session,
    );
    frame.client_views = clients;
    frame.client_view_fresh = true;
    let current = room.rig.view().ctx().current.clone();
    deliver_sampled(&mut room.rig, current, frame);
    let (view, _) = room
        .rig
        .views
        .lock()
        .presentation(&zellij("terminal_1"), now, false);
    let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
    let card_input = Wakeup::Card(Arc::new(CardInput {
        answer: std::sync::Mutex::new(None),
        request: CardRequest::Slot { n: 1 },
        reply: reply_tx,
        expires: now + Duration::from_secs(5),
        view,
    }));
    room.clear_shim_log();
    room.rig
        .state
        .on_input(card_input, &mut room.rig.terminal)
        .unwrap();
    assert_eq!(
        reply_rx.try_recv(),
        Ok(CardReply::Done),
        "card RPC must focus the slot's card"
    );
    loop {
        let wake = room
            .wake_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("card RPC focus outcome");
        if matches!(wake, Wakeup::FocusDispatched { .. }) {
            break;
        }
        assert!(
            !matches!(
                wake,
                Wakeup::FocusFailed { .. } | Wakeup::FocusSuperseded { .. }
            ),
            "unexpected card RPC focus outcome: {wake:?}"
        );
    }
    let log = room.shim_log();
    assert!(
        log.lines()
            .any(|line| line == "--session rimz-card-rpc action focus-pane-id terminal_2"),
        "card RPC must keep CLI action focus-pane-id:\n{log}"
    );
    assert_eq!(
        command_count(&log, "rimz:focus_pane"),
        0,
        "card RPC must not take the plugin focus pipe:\n{log}"
    );
}

#[cfg(unix)]
#[test]
fn zellij_sidebar_click_refuses_mismatched_presence_plugin_build_with_reload_notice() {
    use crate::mux::zellij::pane_topology::TopologyWriter;

    let mut room = IsolatedZellijRoom::new("rimz-build-skew", "[]");
    let diag_dir = tempfile::tempdir().unwrap();
    let diag = crate::diag::DiagSink::under(
        diag_dir.path().to_path_buf(),
        room.workspace_id.clone(),
        &room.session,
        None,
    );
    room.rig.state.pane.diag = diag.clone();
    room.write_topology_with_writer(
        crate::utils::time::unix_now_ms(),
        false,
        true,
        Some(TopologyWriter {
            plugin_id: 1,
            client_id: Some(1),
            loaded_at_ms: 100,
            build: Some("stale-plugin-build".to_owned()),
            config: None,
        }),
    );
    room.clear_shim_log();

    let outcome = room.press_enter_and_wait();
    assert_eq!(
        outcome,
        Wakeup::FocusFailed {
            pane: zellij("terminal_2"),
        }
    );
    assert!(
        room.shim_log().is_empty(),
        "build-skew refusal must spawn no mux command:\n{}",
        room.shim_log()
    );
    room.rig
        .state
        .on_wakeup(&mut room.rig.terminal, outcome)
        .unwrap();
    assert_eq!(
        room.rig.view().ui().notice,
        Some(render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        })
    );
    let diag_log =
        std::fs::read_to_string(diag.log_path().unwrap()).expect("SidebarKeyFailed diag written");
    assert!(
        diag_log.contains("sidebar_key_failed") && diag_log.contains("rimz reload"),
        "diag must record build-skew reload advice:\n{diag_log}"
    );
}

#[cfg(unix)]
#[test]
fn zellij_multi_client_strand_repair_dispatches_through_focus_pipe() {
    use crate::mux::zellij::tests::support::command_count;

    let mut room = IsolatedZellijRoom::new("rimz-multi-strand", "[]");
    room.set_shim_clients(
        "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_1 rimz\n2 terminal_9 zsh\n",
    );
    room.clear_shim_log();

    let repair = PendingFocusRepair {
        pane_id: zellij("terminal_1"),
        generation: 7,
        clients: vec![
            crate::pane::ClientPaneView {
                client_id: crate::ids::MuxClientId::Zellij(1),
                pane_id: zellij("terminal_1"),
            },
            crate::pane::ClientPaneView {
                client_id: crate::ids::MuxClientId::Zellij(2),
                pane_id: zellij("terminal_9"),
            },
        ],
        sent_at_ms: room.rig.state.pane.clock.now_ms(),
    };
    assert!(
        room.rig.state.handle_focus_stranded(&repair),
        "multi-client strand repair must dispatch on Zellij"
    );
    let expected_pipe = r#"--session rimz-multi-strand pipe --name rimz:focus_pane -- {"target":"terminal_2","source":"terminal_1"}"#;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !room.shim_log().lines().any(|line| line == expected_pipe) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let log = room.shim_log();
    assert!(
        log.lines().any(|line| line == expected_pipe),
        "multi-client strand repair must dispatch rimz:focus_pane:\n{log}"
    );
    assert_eq!(
        command_count(&log, "focus-pane-id"),
        0,
        "multi-client strand repair must not run CLI focus-pane-id:\n{log}"
    );
}

#[test]
fn late_focus_anchor_cleared_wakeup_does_not_hide_newer_folded_anchor() {
    let mut rig = Rig::new();
    let first = zellij("terminal_1");
    let target_a = zellij("terminal_2");
    let target_b = zellij("terminal_3");
    let mut baseline = snapshot_with_panes(
        &rig.ws,
        vec![
            pane("terminal_1", "tab_0"),
            pane("terminal_2", "tab_0"),
            pane("terminal_3", "tab_0"),
        ],
    );
    baseline.pane_session_name = Some("rimz-test".to_owned());
    baseline.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    baseline.focused_pane = Some(first.clone());
    baseline.viewed_panes = vec![first.clone()];
    baseline.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: first.clone(),
    }];
    rig.fold(baseline.clone(), SnapshotSource::Produced);

    // 1. Anchor A confirms and queues its background clear, producing `Wakeup::FocusAnchorCleared`
    //    in `rig.wake_rx` without delivering it to the loop yet.
    let stamp = rig.state.pane.clock.now_ms();
    let mut anchor_a = requested_focus_anchor(target_a.clone(), 0, stamp, None);
    anchor_a.state = crate::mux::focus_anchor::FocusIntentState::Applied;
    anchor_a.applied_at_ms = Some(stamp);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor_a).unwrap();

    let mut confirmed_a = baseline.clone();
    confirmed_a.panes_observed_at_ms = Some(stamp);
    confirmed_a.focused_pane = Some(target_a.clone());
    confirmed_a.viewed_panes = vec![target_a.clone()];
    confirmed_a.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: target_a,
    }];
    rig.send(FetchUpdate::Snapshot {
        snapshot: Box::new(confirmed_a),
        phase: FetchPhase::Final,
        source: SnapshotSource::Produced,
    });
    rig.state.on_snapshot();
    rig.state.pane.effects.flush();
    let late_clear_a = rig
        .wake_rx
        .try_recv()
        .expect("worker must emit FocusAnchorCleared for anchor A");
    assert!(matches!(late_clear_a, Wakeup::FocusAnchorCleared { .. }));

    // 2. Before A's FocusAnchorCleared wakeup runs, jump B is stored and folded into the same view.
    let anchor_b = requested_focus_anchor(target_b.clone(), 0, stamp + 10, None);
    let nonce_b = anchor_b.nonce;
    crate::mux::focus_anchor::store(&rig.runtime, &anchor_b).unwrap();
    let inputs_b = Arc::new(super::super::super::fetch::FoldInputs {
        sampled_at: rig.state.pane.clock.now(),
        anchor: Some(anchor_b),
        ..Default::default()
    });
    rig.send(FetchUpdate::Shared {
        update: Box::new(FetchUpdate::Snapshot {
            snapshot: Box::new(baseline.clone()),
            phase: FetchPhase::Final,
            source: SnapshotSource::Produced,
        }),
        context: Arc::new(super::super::super::fetch::FoldShared {
            inputs: inputs_b.clone(),
            ..Default::default()
        }),
    });
    rig.state.on_snapshot();
    assert_eq!(
        rig.view().ctx().current.focused_pane,
        Some(target_b.clone()),
        "anchor B must be presented before A's late wakeup arrives"
    );

    // 3. A's late FocusAnchorCleared arrives now. A subsequent fold whose inputs were sampled at or
    //    before the wakeup instant must still present B rather than fencing/hiding it.
    rig.state
        .on_wakeup(&mut rig.terminal, late_clear_a)
        .unwrap();
    assert_eq!(
        rig.view()
            .ctx()
            .observed_anchor
            .as_ref()
            .and_then(|(_, anchor)| anchor.as_ref())
            .map(|anchor| anchor.nonce),
        Some(nonce_b),
        "late FocusAnchorCleared for A must not overwrite newer observed_anchor B"
    );
    rig.send(FetchUpdate::Shared {
        update: Box::new(FetchUpdate::Snapshot {
            snapshot: Box::new(baseline),
            phase: FetchPhase::Final,
            source: SnapshotSource::Produced,
        }),
        context: Arc::new(super::super::super::fetch::FoldShared {
            inputs: inputs_b,
            ..Default::default()
        }),
    });
    rig.state.on_snapshot();
    assert_eq!(
        rig.view().ctx().current.focused_pane,
        Some(target_b.clone()),
        "late FocusAnchorCleared for A must not fence or hide newer folded anchor B"
    );
    assert_eq!(
        rig.view().ui().selected_pane,
        Some(target_b),
        "selection must remain on target B"
    );
}

#[test]
fn same_ms_read_then_unread_while_write_inflight_preserves_unread_episode() {
    let clock = LoopClock::play(Timestamp::from_millisecond(5_000).unwrap());
    let mut rig = Rig::with_clock(None, BodyLens::default(), None, clock);
    let mut snapshot = agent_snapshot(&rig.ws);
    {
        let row = &mut std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )[0];
        row.last_activity = Timestamp::from_millisecond(4_000).unwrap();
        row.unread = true;
    }
    let pane = snapshot.worktree_groups[0].rows[0]
        .pane
        .as_ref()
        .unwrap()
        .pane_id
        .clone();
    rig.fold(snapshot.clone(), SnapshotSource::Produced);
    rig.view().ui().selected_pane = Some(pane);
    rig.view().ui().selected_index = Some(0);
    rig.paint(true);

    // Hold read-marks.lock so the MarkRead write stays in-flight (pending overlay only).
    let lock_path = rig.runtime.read_marks_lock_path();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (unlock_tx, unlock_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _guard = crate::disk::lock::WorkspaceLock::acquire(&lock_path).unwrap();
        locked_tx.send(()).unwrap();
        let _ = unlock_rx.recv_timeout(Duration::from_secs(5));
    });
    locked_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    // Mark read and immediately mark unread again at the exact same millisecond (5_000).
    rig.state
        .on_input(Wakeup::Key(KeyAction::MarkToggle), &mut rig.terminal)
        .unwrap();
    assert!(
        !rig.state.views.mirror().rows().next().unwrap().unread,
        "first toggle marks the row read locally"
    );
    rig.state
        .on_input(Wakeup::Key(KeyAction::MarkToggle), &mut rig.terminal)
        .unwrap();
    assert!(
        rig.state.views.mirror().rows().next().unwrap().unread,
        "second toggle marks the row unread locally"
    );

    let _ = unlock_tx.send(());
    holder.join().unwrap();
    rig.flush_effects();

    let marks = crate::sidebar::read_marks::ReadMarks::load(&rig.runtime);
    let mut episodes = crate::sidebar::unread::UnreadEpisodes::load(&rig.runtime);
    assert_eq!(marks.cleared_at_ms("agent-1"), Some(5_000));
    let row = &snapshot.worktree_groups[0].rows[0];
    assert!(
        !episodes.remove_reached_for_row(row, 5_000),
        "same-ms read then unread must open above the pending receipt at 5_000 so the unread episode survives"
    );
    assert!(
        episodes.remove_reached_for_row(row, 5_001),
        "episode must have opened at pending_receipt + 1 (5_001)"
    );
}

#[test]
fn pending_read_mark_does_not_suppress_newer_manual_unread_and_failed_write_skips_trace() {
    let clock = LoopClock::play(Timestamp::from_millisecond(5_000).unwrap());
    let mut rig = Rig::with_clock(None, BodyLens::default(), None, clock);
    rig.state.pane.diag = crate::diag::DiagSink::under(
        rig._dir.path().to_path_buf(),
        rig.ws.clone(),
        "rimz-test",
        None,
    );
    let notify_trace = crate::StatePaths::class_path(
        rig._dir.path(),
        crate::disk::paths::Class::Audit,
        "notify.log.jsonl",
    );

    let mut snapshot = agent_snapshot(&rig.ws);
    {
        let row = &mut std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )[0];
        row.last_activity = Timestamp::from_millisecond(4_000).unwrap();
        row.unread = true;
    }
    let row_clone = snapshot.worktree_groups[0].rows[0].clone();
    rig.fold(snapshot.clone(), SnapshotSource::Produced);

    // Part 1: hold read-marks.lock, mark read at 5_000, then let another caller/CLI open
    // a newer manual unread episode at 5_001 while the write is still pending.
    let lock_path = rig.runtime.read_marks_lock_path();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (unlock_tx, unlock_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _guard = crate::disk::lock::WorkspaceLock::acquire(&lock_path).unwrap();
        locked_tx.send(()).unwrap();
        let _ = unlock_rx.recv_timeout(Duration::from_secs(5));
    });
    locked_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    rig.state
        .on_input(Wakeup::Key(KeyAction::MarkAllRead), &mut rig.terminal)
        .unwrap();
    crate::sidebar::unread::mark_rows_unread(&rig.runtime, std::slice::from_ref(&row_clone), 5_001)
        .expect("external manual unread");

    rig.send(FetchUpdate::Snapshot {
        snapshot: Box::new(snapshot.clone()),
        phase: FetchPhase::Final,
        source: SnapshotSource::Produced,
    });
    rig.state.on_snapshot();
    let unread_with_newer_episode = rig.state.views.mirror().rows().next().unwrap().unread;

    let _ = unlock_tx.send(());
    holder.join().unwrap();
    rig.flush_effects();

    assert!(
        unread_with_newer_episode,
        "pending read mark at 5_000 must not suppress a newer manual unread episode at 5_001"
    );

    // Part 2: when `write_read_marks` fails, no `unread_cleared` trace may be emitted,
    // while the convergence refetch still fires so the row restores on the next fold.
    let _ = std::fs::remove_file(&notify_trace);
    while rig.next_request().is_some() {}
    let lock_path = rig.runtime.read_marks_lock_path();
    let _ = std::fs::remove_file(&lock_path);
    std::fs::create_dir_all(&lock_path).expect("poison lock path with directory");

    let mut fresh_unread = snapshot;
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut fresh_unread.worktree_groups)[0].rows,
    )[0]
    .last_activity = Timestamp::from_millisecond(6_000).unwrap();
    rig.state.pane.clock.advance(Duration::from_secs(2));
    rig.fold(fresh_unread, SnapshotSource::Produced);
    while rig.next_request().is_some() {}

    rig.input(KeyAction::MarkAllRead);
    assert!(
        !notify_trace.exists(),
        "a failed read-mark write must not emit an unread_cleared trace"
    );
    assert!(
        rig.next_request().is_some(),
        "a failed read-mark write must still request a convergence fold"
    );
}

#[test]
fn source_routed_focus_miss_at_bound_rolls_back_with_notice_diag_and_retirement() {
    use crate::mux::focus_anchor::{FOCUS_ANCHOR_FRESH, FocusAnchor, FocusIntentState};

    let clock = LoopClock::play("2026-12-08T12:00:00Z".parse().unwrap());
    let own = zellij("terminal_0");
    let baseline = zellij("terminal_1");
    let target = zellij("terminal_2");
    let mut rig = Rig::with_clock(Some(own.clone()), BodyLens::default(), None, clock);
    let diag_dir = tempfile::tempdir().unwrap();
    let diag = crate::diag::DiagSink::under(
        diag_dir.path().to_path_buf(),
        rig.ws.clone(),
        "rimz-test",
        None,
    );
    rig.state.pane.diag = diag.clone();

    let mut snap = snapshot_with_focused_pane(&rig.ws, baseline.clone());
    snap.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    snap.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: baseline.clone(),
    }];
    snap.panes_observed_at_ms = Some(rig.state.pane.clock.now_ms());
    rig.fold(snap.clone(), SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();

    // Click card B (row 1).
    let row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    assert_eq!(rig.view().ui().selected_pane, Some(target.clone()));
    let input = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    let started_ms = rig.state.pane.clock.now_ms();

    // Dispatch completes 300 ms later (simulating cross-tab paint wait).
    rig.state.pane.clock.advance(Duration::from_millis(300));
    let applied_ms = rig.state.pane.clock.now_ms();
    let pre_action = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: own.clone(),
    }];
    let anchor = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(started_ms),
        issued_at_ms: started_ms + 50,
        applied_at_ms: Some(applied_ms),
        state: FocusIntentState::Applied,
        pre_action: pre_action.clone(),
        source_pane: Some(own.clone()),
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.state.fold_focus_intent(anchor.clone());
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::FocusDispatched {
                input,
                nonce: anchor.nonce,
            },
        )
        .unwrap();

    // At started_ms + FOCUS_ANCHOR_FRESH (still 300 ms before applied_ms + FOCUS_ANCHOR_FRESH),
    // rollback and pending_input_focus must stay alive while the anchor is still open.
    rig.state
        .pane
        .clock
        .advance(FOCUS_ANCHOR_FRESH - Duration::from_millis(300));
    let mut off_target = snap.clone();
    off_target.focused_pane = Some(own.clone());
    off_target.viewed_panes = vec![own.clone()];
    off_target.client_views = pre_action;
    off_target.panes_observed_at_ms = Some(applied_ms + 100);
    rig.fold(off_target.clone(), SnapshotSource::Produced);
    assert_eq!(rig.view().ctx().pending_input_focus, Some(target.clone()));
    assert!(rig.view().ctx().focus_rollback.is_some());
    assert_eq!(rig.view().ui().selected_pane, Some(target));
    assert!(rig.view().ui().notice.is_none());

    // Advance past applied_ms + FOCUS_ANCHOR_FRESH: off-target post-dispatch observation fails.
    rig.state.pane.clock.advance(Duration::from_millis(301));
    rig.fold(off_target, SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();

    assert_eq!(
        rig.view().ui().drawn_selection,
        Some(baseline.to_string()),
        "failed focus at observation bound must roll back selection to baseline"
    );
    assert_eq!(
        rig.view().ui().notice,
        Some(render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        }),
    );
    assert!(rig.view().ctx().pending_input_focus.is_none());
    assert!(rig.view().ctx().focus_rollback.is_none());
    assert!(
        crate::mux::focus_anchor::load(&rig.runtime).is_none(),
        "failed anchor must be retired on disk"
    );
    let log = std::fs::read_to_string(diag.log_path().unwrap()).expect("focus diag log");
    let events: Vec<_> = log
        .lines()
        .map(|line| {
            serde_json::from_str::<crate::diag::record::DiagEnvelope>(line)
                .unwrap()
                .event
        })
        .collect();
    assert_eq!(
        events.len(),
        1,
        "exactly one failure diag record: {events:?}"
    );
    assert!(matches!(
        &events[0],
        crate::diag::record::DiagEvent::SidebarKeyFailed {
            action: crate::diag::record::SidebarKeyAction::Focus,
            error,
            ..
        } if error.contains("did not land")
    ));
}

#[test]
fn plugin_route_focus_with_no_post_dispatch_observation_fails_at_bound() {
    use crate::mux::focus_anchor::{FOCUS_ANCHOR_FRESH, FocusAnchor, FocusIntentState};

    let clock = LoopClock::play("2026-12-08T12:00:00Z".parse().unwrap());
    let own = zellij("terminal_0");
    let baseline = zellij("terminal_1");
    let target = zellij("terminal_2");
    let mut rig = Rig::with_clock(Some(own.clone()), BodyLens::default(), None, clock);
    let diag_dir = tempfile::tempdir().unwrap();
    let diag = crate::diag::DiagSink::under(
        diag_dir.path().to_path_buf(),
        rig.ws.clone(),
        "rimz-test",
        None,
    );
    rig.state.pane.diag = diag.clone();

    let mut snap = snapshot_with_focused_pane(&rig.ws, baseline.clone());
    snap.presence = None;
    snap.client_views.clear();
    snap.panes_observed_at_ms = Some(rig.state.pane.clock.now_ms());
    rig.fold(snap.clone(), SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();

    let row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    let input = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    let now_ms = rig.state.pane.clock.now_ms();
    let anchor = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(now_ms),
        issued_at_ms: now_ms,
        applied_at_ms: Some(now_ms),
        state: FocusIntentState::Applied,
        pre_action: vec![crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: own.clone(),
        }],
        source_pane: Some(own),
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.state.fold_focus_intent(anchor.clone());
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::FocusDispatched {
                input,
                nonce: anchor.nonce,
            },
        )
        .unwrap();

    // Dead plugin: no post-dispatch observation arrives. Maintenance at the bound fails it.
    rig.state
        .pane
        .clock
        .advance(FOCUS_ANCHOR_FRESH + Duration::from_millis(1));
    rig.state.run_maintenance(&mut rig.terminal);
    rig.flush_effects();
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();

    assert_eq!(rig.view().ui().drawn_selection, Some(baseline.to_string()));
    assert_eq!(
        rig.view().ui().notice,
        Some(render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        }),
    );
    assert!(crate::mux::focus_anchor::load(&rig.runtime).is_none());
    let log = std::fs::read_to_string(diag.log_path().unwrap()).expect("focus diag log");
    assert!(log.contains("sidebar_key_failed"));
    assert!(log.contains("no post-dispatch"));
}

#[test]
fn tmux_focus_miss_with_presence_refresh_fails_and_unknown_presence_fences() {
    use crate::mux::focus_anchor::{FOCUS_ANCHOR_FRESH, FocusAnchor, FocusIntentState};

    let clock = LoopClock::play("2026-12-08T12:00:00Z".parse().unwrap());
    let own = tmux("%0");
    let baseline = tmux("%1");
    let target = tmux("%2");
    let mut rig = Rig::with_clock(Some(own.clone()), BodyLens::default(), None, clock);
    rig.state.pane.config.room.mux = MuxName::Tmux;
    let diag_dir = tempfile::tempdir().unwrap();
    let diag = crate::diag::DiagSink::under(
        diag_dir.path().to_path_buf(),
        rig.ws.clone(),
        "rimz-test",
        None,
    );
    rig.state.pane.diag = diag.clone();

    let start_ms = rig.state.pane.clock.now_ms();
    let mut snap = tmux_focus_snapshot(&rig, "@3", start_ms);
    snap.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    let mut panes: Vec<_> = snap.rows().filter_map(|row| row.pane.clone()).collect();
    let mut sidebar_pane = pane("%0", "@1");
    sidebar_pane.pane_id = own.clone();
    sidebar_pane.view_kind = Some(crate::ids::ViewKind::Window);
    sidebar_pane.command = Some("rimz-sidebar".into());
    panes.push(sidebar_pane);
    let mut frame = crate::sidebar::frame::assemble_frame(panes.clone(), start_ms, "rimz-test");
    frame.client_views = snap.client_views.clone();
    frame.client_view_fresh = true;
    frame.client_view_at_ms = Some(start_ms);
    frame.presence = Some(crate::store::snapshot::PresenceSample {
        sampled_at_ms: start_ms,
        human_clients: 1,
        last_input_ms: Some(start_ms),
        client_input_ms: Default::default(),
        client_views: snap.client_views.clone(),
    });
    frame.presence_views_at_ms = Some(start_ms);
    rig.deliver(FetchUpdate::Fold {
        fold: Arc::new(WorkspaceFold {
            sampled_at: rig.state.pane.clock.now(),
            workspace: crate::sidebar::enrich::WorkspaceSnapshot(snap.clone()),
            frame: Some(Arc::new(frame.clone())),
        }),
        phase: FetchPhase::Final,
        source: SnapshotSource::Produced,
    });
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();

    // Click %2 on tmux (anchor without source_pane).
    let row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    let input = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    let issued_ms = rig.state.pane.clock.now_ms();
    let anchor = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(issued_ms),
        issued_at_ms: issued_ms,
        applied_at_ms: Some(issued_ms + 50),
        state: FocusIntentState::Applied,
        pre_action: snap.client_views.clone(),
        source_pane: None,
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.state.fold_focus_intent(anchor.clone());
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::FocusDispatched {
                input,
                nonce: anchor.nonce,
            },
        )
        .unwrap();

    // 1 s tmux presence refresh updates presence_views_at_ms while topology observed_at_ms stays
    // stale (simulating 10 s EVENT_PANE_TTL): client is still on %1.
    rig.state
        .pane
        .clock
        .advance(FOCUS_ANCHOR_FRESH + Duration::from_millis(51));
    let refresh_ms = issued_ms + 1_050;
    frame.presence.as_mut().unwrap().sampled_at_ms = refresh_ms;
    frame.presence_views_at_ms = Some(refresh_ms);
    rig.deliver(FetchUpdate::Fold {
        fold: Arc::new(WorkspaceFold {
            sampled_at: rig.state.pane.clock.now(),
            workspace: crate::sidebar::enrich::WorkspaceSnapshot(snap),
            frame: Some(Arc::new(frame)),
        }),
        phase: FetchPhase::Final,
        source: SnapshotSource::Produced,
    });
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();

    assert_eq!(rig.view().ui().drawn_selection, Some(baseline.to_string()));
    assert_eq!(
        rig.view().ui().notice,
        Some(render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        }),
    );
    assert!(crate::mux::focus_anchor::load(&rig.runtime).is_none());
    let log = std::fs::read_to_string(diag.log_path().unwrap()).expect("tmux diag log");
    assert!(log.contains("sidebar_key_failed"));

    // Part 2: unknown presence on a tmux anchor without source_pane still fences (no
    // rollback/notice).
    let row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    rig.view().ui().notice = None;
    let input2 = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    let issued2 = rig.state.pane.clock.now_ms();
    let anchor2 = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(issued2),
        issued_at_ms: issued2,
        applied_at_ms: Some(issued2),
        state: FocusIntentState::Applied,
        pre_action: vec![crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Tmux("test-client".to_owned()),
            pane_id: baseline,
        }],
        source_pane: None,
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&rig.runtime, &anchor2).unwrap();
    rig.state.fold_focus_intent(anchor2.clone());
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::FocusDispatched {
                input: input2,
                nonce: anchor2.nonce,
            },
        )
        .unwrap();
    rig.state
        .pane
        .clock
        .advance(FOCUS_ANCHOR_FRESH + Duration::from_millis(1));
    let mut unknown_frame = crate::sidebar::frame::assemble_frame(panes, issued2, "rimz-test");
    unknown_frame.presence = None;
    unknown_frame.client_view_fresh = false;
    unknown_frame.client_view_at_ms = None;
    unknown_frame.presence_views_at_ms = None;
    let mut unknown_snap = tmux_focus_snapshot(&rig, "@3", issued2);
    unknown_snap.presence = None;
    rig.deliver(FetchUpdate::Fold {
        fold: Arc::new(WorkspaceFold {
            sampled_at: rig.state.pane.clock.now(),
            workspace: crate::sidebar::enrich::WorkspaceSnapshot(unknown_snap),
            frame: Some(Arc::new(unknown_frame)),
        }),
        phase: FetchPhase::Final,
        source: SnapshotSource::Produced,
    });
    assert_eq!(rig.view().ui().selected_pane, Some(target));
    assert!(rig.view().ui().notice.is_none());
    assert!(
        crate::mux::focus_anchor::load(&rig.runtime).is_some(),
        "unknown presence on tmux anchor without source_pane keeps Fence without retiring"
    );
}

#[test]
fn two_client_landed_jump_and_supersede_never_roll_back_or_show_notice() {
    use crate::mux::focus_anchor::{FocusAnchor, FocusIntentState};

    let clock = LoopClock::play("2026-12-08T12:00:00Z".parse().unwrap());
    let own = zellij("terminal_0");
    let baseline = zellij("terminal_1");
    let target = zellij("terminal_2");
    let third = zellij("terminal_3");
    let mut rig = Rig::with_clock(Some(own.clone()), BodyLens::default(), None, clock);
    let diag_dir = tempfile::tempdir().unwrap();
    let diag = crate::diag::DiagSink::under(
        diag_dir.path().to_path_buf(),
        rig.ws.clone(),
        "rimz-test",
        None,
    );
    rig.state.pane.diag = diag.clone();

    let mut snap = snapshot_with_panes(
        &rig.ws,
        vec![
            pane("terminal_1", "tab_1"),
            pane("terminal_2", "tab_2"),
            pane("terminal_3", "tab_3"),
        ],
    );
    snap.own_view = Some(crate::store::snapshot::SidebarOwnView {
        sibling_count: 1,
        working_pane_ids: vec![baseline.clone()],
        own_view_is_daemon: false,
    });
    snap.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    snap.focused_pane = Some(baseline.clone());
    snap.viewed_panes = vec![own.clone(), baseline.clone(), third.clone()];
    snap.client_views = vec![
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: baseline.clone(),
        },
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: third.clone(),
        },
    ];
    snap.panes_observed_at_ms = Some(rig.state.pane.clock.now_ms());
    rig.fold(snap.clone(), SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();

    // Case 1: client 1 clicks target while client 2 stays on third -> confirms cleanly.
    rig.state.pane.clock.advance(Duration::from_millis(10));
    let row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    let input = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    let issued_ms = rig.state.pane.clock.now_ms();
    let pre1 = vec![
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: own.clone(),
        },
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: third.clone(),
        },
    ];
    let anchor = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(issued_ms),
        issued_at_ms: issued_ms,
        applied_at_ms: Some(issued_ms),
        state: FocusIntentState::Applied,
        pre_action: pre1,
        source_pane: Some(own.clone()),
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.state.fold_focus_intent(anchor.clone());
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::FocusDispatched {
                input,
                nonce: anchor.nonce,
            },
        )
        .unwrap();
    assert!(
        crate::mux::focus_anchor::load(&rig.runtime).is_some(),
        "pre-request observation must keep anchor open until post-click landing arrives"
    );

    rig.state.pane.clock.advance(Duration::from_millis(50));
    let mut landed = snap.clone();
    landed.focused_pane = Some(target.clone());
    landed.viewed_panes = vec![own.clone(), target.clone(), third.clone()];
    landed.client_views = vec![
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: target.clone(),
        },
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: third.clone(),
        },
    ];
    landed.panes_observed_at_ms = Some(rig.state.pane.clock.now_ms());
    rig.fold(landed.clone(), SnapshotSource::Produced);
    assert!(crate::mux::focus_anchor::load(&rig.runtime).is_none());
    assert_eq!(rig.view().ui().selected_pane, Some(target.clone()));
    assert!(rig.view().ui().notice.is_none());

    // Case 2: user moves on to third before bound -> supersedes with no rollback or notice.
    rig.state.pane.clock.advance(Duration::from_millis(10));
    let row0 = rig.state.pane.ui.interactions.line_for_row(0).unwrap() as u16;
    rig.state
        .apply_input(
            [Wakeup::MouseClick {
                column: 1,
                row: row0,
            }],
            &mut rig.terminal,
        )
        .unwrap();
    let input2 = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    let issued2 = rig.state.pane.clock.now_ms();
    let pre2 = vec![
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: target.clone(),
        },
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: third.clone(),
        },
    ];
    let anchor2 = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: baseline.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(issued2),
        issued_at_ms: issued2,
        applied_at_ms: Some(issued2),
        state: FocusIntentState::Applied,
        pre_action: pre2,
        source_pane: Some(own.clone()),
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&rig.runtime, &anchor2).unwrap();
    rig.state.fold_focus_intent(anchor2.clone());
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::FocusDispatched {
                input: input2,
                nonce: anchor2.nonce,
            },
        )
        .unwrap();
    assert!(
        crate::mux::focus_anchor::load(&rig.runtime).is_some(),
        "anchor2 stays open until client 1 moves elsewhere"
    );

    rig.state.pane.clock.advance(Duration::from_millis(50));
    let mut moved_on = landed;
    moved_on.focused_pane = Some(third.clone());
    moved_on.viewed_panes = vec![own.clone(), third.clone()];
    moved_on.client_views = vec![
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: third.clone(),
        },
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: third.clone(),
        },
    ];
    moved_on.panes_observed_at_ms = Some(rig.state.pane.clock.now_ms());
    rig.fold(moved_on.clone(), SnapshotSource::Produced);
    assert!(crate::mux::focus_anchor::load(&rig.runtime).is_none());
    assert_eq!(rig.view().ui().selected_pane, Some(third.clone()));
    assert!(rig.view().ui().notice.is_none());

    // Case 3: a newer click before the first click's bound replaces the anchor and lands cleanly.
    rig.state.pane.clock.advance(Duration::from_millis(10));
    rig.state
        .apply_input(
            [Wakeup::MouseClick {
                column: 1,
                row: row0,
            }],
            &mut rig.terminal,
        )
        .unwrap();
    let input3 = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    let issued3 = rig.state.pane.clock.now_ms();
    let anchor3 = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: baseline,
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(issued3),
        issued_at_ms: issued3,
        applied_at_ms: Some(issued3),
        state: FocusIntentState::Applied,
        pre_action: moved_on.client_views.clone(),
        source_pane: Some(own.clone()),
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&rig.runtime, &anchor3).unwrap();
    rig.state.fold_focus_intent(anchor3.clone());
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::FocusDispatched {
                input: input3,
                nonce: anchor3.nonce,
            },
        )
        .unwrap();

    // Before anchor3 reaches its bound, the user clicks target instead.
    rig.state.pane.clock.advance(Duration::from_millis(200));
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    let input4 = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    let issued4 = rig.state.pane.clock.now_ms();
    let anchor4 = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(issued4),
        issued_at_ms: issued4,
        applied_at_ms: Some(issued4),
        state: FocusIntentState::Applied,
        pre_action: moved_on.client_views.clone(),
        source_pane: Some(own.clone()),
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&rig.runtime, &anchor4).unwrap();
    rig.state.fold_focus_intent(anchor4.clone());
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::FocusDispatched {
                input: input4,
                nonce: anchor4.nonce,
            },
        )
        .unwrap();
    rig.state.pane.clock.advance(Duration::from_millis(50));
    let mut landed4 = moved_on;
    landed4.focused_pane = Some(target.clone());
    landed4.viewed_panes = vec![own, target.clone(), third.clone()];
    landed4.client_views = vec![
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: target.clone(),
        },
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: third,
        },
    ];
    landed4.panes_observed_at_ms = Some(rig.state.pane.clock.now_ms());
    rig.fold(landed4, SnapshotSource::Produced);
    assert!(crate::mux::focus_anchor::load(&rig.runtime).is_none());
    assert_eq!(rig.view().ui().selected_pane, Some(target));
    assert!(rig.view().ui().notice.is_none());
    assert!(
        diag.log_path().is_none_or(|path| !path.exists()),
        "landed and superseded jumps must emit no SidebarKeyFailed diag"
    );
}

#[test]
fn automatic_repair_failure_at_bound_logs_failed_repair_and_retires_anchor() {
    use crate::mux::focus_anchor::{FOCUS_ANCHOR_FRESH, FocusAnchor, FocusIntentState};

    let clock = LoopClock::play("2026-12-08T12:00:00Z".parse().unwrap());
    let own = zellij("terminal_0");
    let sibling = zellij("terminal_1");
    let mut rig = Rig::with_clock(Some(own.clone()), BodyLens::default(), None, clock);
    let mut snap = snapshot_with_focused_pane(&rig.ws, own.clone());
    snap.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    snap.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: own.clone(),
    }];
    snap.panes_observed_at_ms = Some(rig.state.pane.clock.now_ms());
    rig.fold(snap.clone(), SnapshotSource::Produced);

    let issued_ms = rig.state.pane.clock.now_ms();
    let anchor = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: sibling,
        origin: FocusOrigin::AutomaticRepair,
        repair_generation: Some(7),
        input_at_ms: None,
        issued_at_ms: issued_ms,
        applied_at_ms: Some(issued_ms),
        state: FocusIntentState::Applied,
        pre_action: snap.client_views.clone(),
        source_pane: Some(own.clone()),
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.state.fold_focus_intent(anchor);

    crate::diag::focus_repair::take_appends();
    rig.state
        .pane
        .clock
        .advance(FOCUS_ANCHOR_FRESH + Duration::from_millis(1));
    snap.panes_observed_at_ms = Some(issued_ms + 100);
    rig.fold(snap, SnapshotSource::Produced);

    assert!(
        crate::mux::focus_anchor::load(&rig.runtime).is_none(),
        "failed AutomaticRepair anchor must be retired on disk"
    );
    assert_eq!(
        crate::diag::focus_repair::take_appends(),
        1,
        "failed AutomaticRepair must append one FocusRepairRecord"
    );
}

#[test]
fn stale_anchor_failure_for_same_target_does_not_roll_back_newer_dispatched_click() {
    use crate::mux::focus_anchor::{FOCUS_ANCHOR_FRESH, FocusAnchor, FocusIntentState};

    let clock = LoopClock::play("2026-12-08T12:00:00Z".parse().unwrap());
    let own = zellij("terminal_0");
    let baseline = zellij("terminal_1");
    let target = zellij("terminal_2");
    let mut rig = Rig::with_clock(Some(own.clone()), BodyLens::default(), None, clock);

    let mut snap = snapshot_with_focused_pane(&rig.ws, baseline.clone());
    snap.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    snap.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: baseline.clone(),
    }];
    snap.panes_observed_at_ms = Some(rig.state.pane.clock.now_ms());
    rig.fold(snap.clone(), SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();

    // First click on target creates anchor1 (nonce1).
    let row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    let input1 = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    let issued1 = rig.state.pane.clock.now_ms();
    let pre1 = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: own.clone(),
    }];
    let anchor1 = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(issued1),
        issued_at_ms: issued1,
        applied_at_ms: Some(issued1),
        state: FocusIntentState::Applied,
        pre_action: pre1.clone(),
        source_pane: Some(own.clone()),
        placement: None,
        order: None,
    };
    let mut off_target = snap;
    off_target.focused_pane = Some(own);
    off_target.client_views = pre1;
    off_target.panes_observed_at_ms = Some(issued1);
    rig.fold(off_target.clone(), SnapshotSource::Produced);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor1).unwrap();
    rig.state.fold_focus_intent(anchor1.clone());
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::FocusDispatched {
                input: input1,
                nonce: anchor1.nonce,
            },
        )
        .unwrap();
    assert!(crate::mux::focus_anchor::load(&rig.runtime).is_some());

    // User clicks target again before anchor1's bound and receives a newer nonce (nonce2),
    // while anchor1 (nonce1) is still observed past its bound.
    rig.state.pane.clock.advance(Duration::from_millis(500));
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    let input2 = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    let nonce2 = crate::ids::FocusNonce::new();
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::FocusDispatched {
                input: input2,
                nonce: nonce2,
            },
        )
        .unwrap();

    rig.state
        .pane
        .clock
        .advance(FOCUS_ANCHOR_FRESH - Duration::from_millis(499));
    off_target.panes_observed_at_ms = Some(issued1 + 200);
    rig.fold(off_target, SnapshotSource::Produced);

    assert!(
        crate::mux::focus_anchor::load(&rig.runtime).is_none(),
        "stale anchor1 must retire at its bound"
    );
    assert_eq!(
        rig.view().ctx().focus_rollback.as_ref().map(|rb| rb.input),
        Some(input2),
        "stale anchor1 failure must not roll back newer dispatched click"
    );
    assert_eq!(rig.view().ctx().pending_input_focus, Some(target.clone()));
    assert_eq!(rig.view().ui().selected_pane, Some(target));
    assert!(rig.view().ui().notice.is_none());
}

#[test]
fn prior_anchor_failure_does_not_roll_back_newer_unacked_click_on_same_target() {
    use crate::mux::focus_anchor::{FOCUS_ANCHOR_FRESH, FocusAnchor, FocusIntentState};

    let clock = LoopClock::play("2026-12-08T12:00:00Z".parse().unwrap());
    let own = zellij("terminal_0");
    let baseline = zellij("terminal_1");
    let target = zellij("terminal_2");
    let mut rig = Rig::with_clock(Some(own.clone()), BodyLens::default(), None, clock);

    let mut snap = snapshot_with_focused_pane(&rig.ws, baseline.clone());
    snap.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    snap.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: baseline,
    }];
    snap.panes_observed_at_ms = Some(rig.state.pane.clock.now_ms());
    rig.fold(snap.clone(), SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();

    // First click on target creates anchor1 (nonce1).
    let row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    let input1 = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    let issued1 = rig.state.pane.clock.now_ms();
    let pre1 = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: own.clone(),
    }];
    let anchor1 = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(issued1),
        issued_at_ms: issued1,
        applied_at_ms: Some(issued1),
        state: FocusIntentState::Applied,
        pre_action: pre1.clone(),
        source_pane: Some(own.clone()),
        placement: None,
        order: None,
    };
    let mut off_target = snap;
    off_target.focused_pane = Some(own);
    off_target.client_views = pre1;
    off_target.panes_observed_at_ms = Some(issued1);
    rig.fold(off_target.clone(), SnapshotSource::Produced);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor1).unwrap();
    rig.state.fold_focus_intent(anchor1.clone());
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::FocusDispatched {
                input: input1,
                nonce: anchor1.nonce,
            },
        )
        .unwrap();
    assert!(crate::mux::focus_anchor::load(&rig.runtime).is_some());

    // User clicks target again while anchor1 is open, recording anchor_before_input = Some(nonce1),
    // and click 2 has not yet been acked when anchor1 hits its bound.
    rig.state.pane.clock.advance(Duration::from_millis(500));
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    let input2 = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    assert_eq!(
        rig.view()
            .ctx()
            .focus_rollback
            .as_ref()
            .unwrap()
            .anchor_before_input,
        Some(anchor1.nonce),
    );

    rig.state
        .pane
        .clock
        .advance(FOCUS_ANCHOR_FRESH - Duration::from_millis(499));
    off_target.panes_observed_at_ms = Some(issued1 + 200);
    rig.fold(off_target, SnapshotSource::Produced);

    assert!(
        crate::mux::focus_anchor::load(&rig.runtime).is_none(),
        "prior anchor1 must retire at its bound"
    );
    assert_eq!(
        rig.view().ctx().focus_rollback.as_ref().map(|rb| rb.input),
        Some(input2),
        "prior anchor1 failure must not roll back newer unacked click"
    );
    assert_eq!(rig.view().ctx().pending_input_focus, Some(target.clone()));
    assert_eq!(rig.view().ui().selected_pane, Some(target));
    assert!(rig.view().ui().notice.is_none());
}

#[test]
fn carried_over_zellij_views_past_bound_do_not_fail_as_off_target() {
    use crate::mux::focus_anchor::{
        FOCUS_ANCHOR_FRESH, FocusAnchor, FocusFailureReason, FocusIntentState,
        FocusObservationOutcome, FocusPresentation,
    };

    let clock = LoopClock::play("2026-12-08T12:00:00Z".parse().unwrap());
    let own = zellij("terminal_0");
    let target = zellij("terminal_2");
    let ws = workspace();

    let issued_ms = clock.now_ms();
    let applied_ms = issued_ms + 50;
    let carried_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: own.clone(),
    }];

    // Mirrors `enrich_core` after `frame_client_view` carries prior Zellij views on client-read
    // failure: `snap` carries `presence: Some(Active)` and a post-dispatch `panes_observed_at_ms`,
    // while `frame` marks `client_view_fresh = false` with `presence_views_at_ms = None`.
    let mut snap = snapshot_with_focused_pane(&ws, own.clone());
    snap.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    snap.client_views = carried_views.clone();
    snap.panes_observed_at_ms = Some(applied_ms + 500);

    let mut panes: Vec<_> = snap.rows().filter_map(|row| row.pane.clone()).collect();
    let mut sidebar_pane = pane("terminal_0", "tab_1");
    sidebar_pane.pane_id = own.clone();
    sidebar_pane.command = Some("rimz-sidebar".into());
    panes.push(sidebar_pane);
    let mut frame = crate::sidebar::frame::assemble_frame(panes, applied_ms + 500, "rimz-test");
    frame.client_views = carried_views.clone();
    frame.client_view_fresh = false;
    frame.client_view_at_ms = None;
    frame.client_sample_withheld = false;
    frame.presence = Some(crate::store::snapshot::PresenceSample {
        sampled_at_ms: issued_ms.saturating_sub(1_000),
        human_clients: 1,
        last_input_ms: None,
        client_input_ms: Default::default(),
        client_views: carried_views.clone(),
    });
    frame.presence_views_at_ms = None;

    let bound_ms = applied_ms + FOCUS_ANCHOR_FRESH.as_millis() as u64 + 1;
    let events = EventStore::default();
    let mut ctx = ViewContext::new(snap, clock.now());
    let mut ui = ViewState::default();

    let without_source = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(issued_ms),
        issued_at_ms: issued_ms,
        applied_at_ms: Some(applied_ms),
        state: FocusIntentState::Applied,
        pre_action: carried_views.clone(),
        source_pane: None,
        placement: None,
        order: None,
    };
    let (presentation, outcome) = ctx.pending_focus_intent(
        &mut ui,
        Some(&without_source),
        Some(&frame),
        &events,
        bound_ms,
    );
    assert!(
        matches!(presentation, Some(FocusPresentation::Fence)),
        "carried-over Zellij views without source_pane must fence as unknown presence, got {presentation:?} / {outcome:?}"
    );
    assert_eq!(outcome, None);

    let source_routed = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target,
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(issued_ms),
        issued_at_ms: issued_ms,
        applied_at_ms: Some(applied_ms),
        state: FocusIntentState::Applied,
        pre_action: carried_views,
        source_pane: Some(own),
        placement: None,
        order: None,
    };
    let (presentation, outcome) = ctx.pending_focus_intent(
        &mut ui,
        Some(&source_routed),
        Some(&frame),
        &events,
        bound_ms,
    );
    assert!(presentation.is_none());
    assert_eq!(
        outcome,
        Some(FocusObservationOutcome::Failed(
            FocusFailureReason::NoObservation
        )),
        "carried-over Zellij views on a source-routed anchor must report NoObservation, not OffTarget"
    );
}

#[test]
fn plugin_route_user_action_from_work_pane_cache_fails_on_miss_and_confirms_with_placement_on_hit()
{
    use crate::mux::focus_anchor::{
        FOCUS_ANCHOR_FRESH, FocusActionRequest, FocusIntentState, FocusPlacement,
    };
    use crate::mux::zellij::pane_topology::{
        PaneTopologyCache, TopologyClientView, TopologyClients, ZellijPaneId,
    };

    let own = zellij("terminal_0");
    let work = zellij("terminal_1");
    let target = zellij("terminal_2");
    let bystander = zellij("terminal_3");
    let clock = LoopClock::play(Timestamp::now());
    let mut rig = Rig::with_clock(Some(own.clone()), BodyLens::default(), None, clock);
    let diag_dir = tempfile::tempdir().unwrap();
    let diag = crate::diag::DiagSink::under(
        diag_dir.path().to_path_buf(),
        rig.ws.clone(),
        "rimz-test",
        None,
    );
    rig.state.pane.diag = diag.clone();

    let mut snap = snapshot_with_panes(
        &rig.ws,
        vec![
            pane("terminal_1", "tab_1"),
            pane("terminal_2", "tab_2"),
            pane("terminal_3", "tab_3"),
        ],
    );
    snap.pane_session_name = Some("rimz-test".to_owned());
    snap.own_view = Some(SidebarOwnView {
        sibling_count: 1,
        working_pane_ids: vec![work.clone()],
        own_view_is_daemon: false,
    });
    snap.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    snap.focused_pane = Some(work.clone());
    snap.viewed_panes = vec![own.clone(), work.clone()];
    snap.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: work.clone(),
    }];
    snap.panes_observed_at_ms = Some(rig.state.pane.clock.now_ms());
    rig.fold(snap.clone(), SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();
    assert_eq!(rig.view().ui().baseline_pane, Some(work.clone()));

    let write_cache = |runtime: &RuntimePaths, views: Vec<TopologyClientView>| {
        let path = runtime.lane_path("pane-topology.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let cache = PaneTopologyCache {
            session_name: "rimz-test".to_owned(),
            produced_at_ms: crate::utils::time::unix_now_ms(),
            writer: None,
            focused_pane: Some(1),
            clients: Some(TopologyClients {
                human_clients: Some(views.len() as u32),
                viewed_panes: Some(vec![1]),
                views,
            }),
            clients_withheld: false,
            panes: Vec::new(),
        };
        std::fs::write(path, serde_json::to_vec(&cache).unwrap()).unwrap();
    };

    // Part 1 (1b): fresh pre-click cache still has client 1 on work pane W; click focuses
    // sidebar S, pipe misses leaving client 1 on S -> rollback, notice, and diag at bound.
    write_cache(
        &rig.runtime,
        vec![TopologyClientView {
            client_id: 1,
            pane_id: ZellijPaneId::Terminal(1),
        }],
    );
    let row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    let input = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    let backend = crate::mux::backend_for(MuxName::Zellij);
    let nonce = crate::mux::focus_anchor::request_user_action(
        backend.as_ref(),
        &rig.runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id: target.clone(),
            source_pane: Some(&own),
            origin: FocusOrigin::User,
            input_at_ms: Some(rig.state.pane.clock.now_ms()),
            repair_generation: None,
            expected_pre_action: None,
            placement: None,
            order: None,
        },
        || true,
    )
    .expect("request_user_action against fresh work-pane cache");
    let mut anchor = crate::mux::focus_anchor::load(&rig.runtime).expect("stored anchor");
    assert_eq!(anchor.nonce, nonce);
    assert_eq!(anchor.source_pane, Some(own.clone()));
    assert_eq!(
        anchor.pre_action,
        vec![crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: work.clone(),
        }]
    );
    let applied_ms = rig.state.pane.clock.now_ms().max(anchor.issued_at_ms);
    anchor.issued_at_ms = applied_ms;
    anchor.state = FocusIntentState::Applied;
    anchor.applied_at_ms = Some(applied_ms);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.state.fold_focus_intent(anchor.clone());
    rig.state
        .on_wakeup(&mut rig.terminal, Wakeup::FocusDispatched { input, nonce })
        .unwrap();

    // Post-dispatch observation: click moved client 1 onto sidebar S, pipe missed.
    let mut missed = snap.clone();
    missed.focused_pane = Some(own.clone());
    missed.viewed_panes = vec![own.clone()];
    missed.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: own.clone(),
    }];
    missed.panes_observed_at_ms = Some(applied_ms + 20);
    let advance_to = applied_ms + FOCUS_ANCHOR_FRESH.as_millis() as u64 + 10;
    let delta = advance_to.saturating_sub(rig.state.pane.clock.now_ms());
    rig.state.pane.clock.advance(Duration::from_millis(delta));
    rig.fold(missed, SnapshotSource::Produced);
    rig.flush_effects();
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();

    assert_eq!(
        rig.view().ui().drawn_selection,
        Some(work.to_string()),
        "1b: missed plugin click from work-pane cache must roll back to baseline"
    );
    assert_eq!(
        rig.view().ui().notice,
        Some(render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        }),
        "1b: missed plugin click from work-pane cache must show focus failed notice"
    );
    assert!(
        crate::mux::focus_anchor::load(&rig.runtime).is_none(),
        "1b: failed anchor must retire on disk"
    );
    let log = std::fs::read_to_string(diag.log_path().unwrap()).expect("focus diag log");
    assert!(
        log.contains("sidebar_key_failed"),
        "1b: missed plugin click must emit sidebar_key_failed diag:\n{log}"
    );

    // Part 2 (1a + 1d): two-client fresh pre-click cache with clicker on W and bystander on Z;
    // plugin hit lands clicker on T while bystander stays on Z -> Confirmed with landing
    // placement and confirmation stamp.
    rig.view().ui().notice = None;
    write_cache(
        &rig.runtime,
        vec![
            TopologyClientView {
                client_id: 1,
                pane_id: ZellijPaneId::Terminal(1),
            },
            TopologyClientView {
                client_id: 2,
                pane_id: ZellijPaneId::Terminal(3),
            },
        ],
    );
    let row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    let target_row_id = rig
        .view()
        .ctx()
        .current
        .row_owning_pane(&target)
        .unwrap()
        .id
        .clone();
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    let input2 = rig.view().ctx().focus_rollback.as_ref().unwrap().input;
    let placement = FocusPlacement {
        row_id: target_row_id,
        viewport_row: 3,
        held: Default::default(),
    };
    let nonce2 = crate::mux::focus_anchor::request_user_action(
        backend.as_ref(),
        &rig.runtime,
        "rimz-test",
        FocusActionRequest {
            pane_id: target.clone(),
            source_pane: Some(&own),
            origin: FocusOrigin::User,
            input_at_ms: Some(rig.state.pane.clock.now_ms()),
            repair_generation: None,
            expected_pre_action: None,
            placement: Some(placement.clone()),
            order: None,
        },
        || true,
    )
    .expect("request_user_action two-client hit");
    let mut anchor2 = crate::mux::focus_anchor::load(&rig.runtime).expect("stored anchor2");
    assert_eq!(anchor2.source_pane, Some(own.clone()));
    let applied2_ms = rig.state.pane.clock.now_ms().max(anchor2.issued_at_ms);
    anchor2.issued_at_ms = applied2_ms;
    anchor2.state = FocusIntentState::Applied;
    anchor2.applied_at_ms = Some(applied2_ms);
    crate::mux::focus_anchor::store(&rig.runtime, &anchor2).unwrap();
    rig.state.fold_focus_intent(anchor2.clone());
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::FocusDispatched {
                input: input2,
                nonce: nonce2,
            },
        )
        .unwrap();

    let mut landed = snap;
    landed.focused_pane = Some(target.clone());
    landed.viewed_panes = vec![own, target.clone(), bystander.clone()];
    landed.client_views = vec![
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: target.clone(),
        },
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: bystander,
        },
    ];
    landed.panes_observed_at_ms = Some(applied2_ms + 25);
    rig.fold(landed, SnapshotSource::Produced);
    rig.flush_effects();

    assert!(
        crate::mux::focus_anchor::load(&rig.runtime).is_none(),
        "1a/1d: confirmed anchor must retire on disk"
    );
    assert_eq!(rig.view().ui().selected_pane, Some(target));
    assert!(rig.view().ui().notice.is_none());
    assert_eq!(
        rig.view().ui().last_focus_anchor_ms,
        anchor2.issued_at_ms,
        "1a/1d: confirmation must record the anchor's confirmation stamp"
    );
    assert_eq!(
        rig.view()
            .ctx()
            .focus_landing
            .as_ref()
            .and_then(|(a, _)| a.placement.as_ref()),
        Some(&placement),
        "1a/1d: confirmation must apply the anchor's landing placement"
    );
}

#[cfg(unix)]
#[test]
fn zellij_multi_client_strand_repair_survives_bystander_move() {
    let mut room = IsolatedZellijRoom::new("rimz-bystander-move", "[]");
    // Evidence had bystander client 2 on terminal_9, but by the time repair samples live
    // clients, client 2 has moved to terminal_10 while stranded client 1 is still on terminal_1.
    room.set_shim_clients(
        "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_1 rimz\n2 terminal_10 zsh\n",
    );
    room.clear_shim_log();

    let repair = PendingFocusRepair {
        pane_id: zellij("terminal_1"),
        generation: 9,
        clients: vec![
            crate::pane::ClientPaneView {
                client_id: crate::ids::MuxClientId::Zellij(1),
                pane_id: zellij("terminal_1"),
            },
            crate::pane::ClientPaneView {
                client_id: crate::ids::MuxClientId::Zellij(2),
                pane_id: zellij("terminal_9"),
            },
        ],
        sent_at_ms: room.rig.state.pane.clock.now_ms(),
    };
    assert!(room.rig.state.handle_focus_stranded(&repair));

    let expected_pipe = r#"--session rimz-bystander-move pipe --name rimz:focus_pane -- {"target":"terminal_2","source":"terminal_1"}"#;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !room.shim_log().lines().any(|line| line == expected_pipe) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let log = room.shim_log();
    assert!(
        log.lines().any(|line| line == expected_pipe),
        "A6: bystander moving to another pane must not stall multi-client strand repair:\n{log}"
    );
}

#[test]
fn confirmed_focus_before_held_panes_land_disarms_deadline_after_landing() {
    use crate::mux::focus_anchor::{FOCUS_ANCHOR_FRESH, FocusAnchor, FocusIntentState};

    let (mut rig, own, baseline, target) = sampled_focus_rig(MuxName::Zellij);
    let snap = rig.view().ctx().current.clone();
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();

    // Click target card (creates pending_input_focus + focus_rollback; dispatch ack delayed).
    let row = rig.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    rig.state
        .apply_input([Wakeup::MouseClick { column: 1, row }], &mut rig.terminal)
        .unwrap();
    let issued_ms = rig.state.pane.clock.now_ms();
    // Anchor without source_pane so a singleton FocusChanged confirms before held_panes catches up.
    let anchor = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(issued_ms),
        issued_at_ms: issued_ms,
        applied_at_ms: Some(issued_ms),
        state: FocusIntentState::Applied,
        pre_action: vec![crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: baseline.clone(),
        }],
        source_pane: None,
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.state.fold_focus_intent(anchor);

    // 1. Confirm through singleton FocusChanged before held_panes lands on target.
    // The anchor retires on disk while pending_input_focus and focus_rollback remain alive
    // waiting for held_panes to land (delayed dispatch ack).
    rig.state.pane.clock.advance(Duration::from_millis(10));
    rig.event(SidebarEvent::FocusChanged {
        focused: vec![target.clone()],
        unfocused: vec![baseline],
    });
    rig.flush_effects();
    while let Ok(wakeup) = rig.wake_rx.try_recv() {
        rig.state.on_wakeup(&mut rig.terminal, wakeup).unwrap();
    }
    assert!(
        rig.view().ctx().pending_input_focus.is_some(),
        "pick waits for held_panes to land"
    );
    assert!(
        rig.view().ctx().focus_rollback.is_some(),
        "rollback waits with pick before landing"
    );

    // 2. held_panes lands on target, clearing pending_input_focus while focus_rollback
    // remains behind (anchor was already retired by FocusChanged).
    let mut panes: Vec<_> = snap.rows().filter_map(|r| r.pane.clone()).collect();
    let mut sidebar = pane(own.raw(), "tab_1");
    sidebar.pane_id = own;
    sidebar.command = Some("rimz-sidebar".into());
    panes.push(sidebar);
    let mut landed_snap = snap;
    landed_snap.focused_pane = Some(target.clone());
    landed_snap.viewed_panes = vec![target.clone()];
    let mut frame =
        crate::sidebar::frame::assemble_frame(panes, rig.state.pane.clock.now_ms(), "rimz-test");
    frame.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: target,
    }];
    frame.client_view_fresh = true;
    deliver_sampled(&mut rig, landed_snap, frame);
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();
    assert!(
        rig.view().ctx().pending_input_focus.is_none(),
        "landing must clear pending_input_focus"
    );
    assert!(
        rig.view().ctx().focus_rollback.is_some(),
        "rollback remains behind after landing cleared its pick"
    );

    // 3. Advance past the observation bound and let maintenance run.
    rig.state
        .pane
        .clock
        .advance(FOCUS_ANCHOR_FRESH + Duration::from_millis(500));
    rig.state.pane.dirty = false;
    rig.state.run_maintenance(&mut rig.terminal);
    // Clear any animation/dwell once, then verify maintenance does not keep refolding and
    // frame_timing does not sit at FRAME_MIN_TIMEOUT.
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();
    rig.state.pane.dirty = false;
    rig.state.run_maintenance(&mut rig.terminal);
    assert!(
        !rig.state.pane.dirty,
        "B2: maintenance must stop refolding once pick has landed"
    );
    let (_, timeout) = rig.state.frame_timing();
    assert_ne!(
        timeout, FRAME_MIN_TIMEOUT,
        "B2: frame_timing must not pin at FRAME_MIN_TIMEOUT after pick lands (got {timeout:?})"
    );
}

#[test]
fn idle_room_failed_automatic_repair_wakes_and_resolves_at_bound_then_disarms() {
    use crate::mux::focus_anchor::{FOCUS_ANCHOR_FRESH, FocusAnchor, FocusIntentState};

    let clock = LoopClock::play("2026-12-08T12:00:00Z".parse().unwrap());
    let own = zellij("terminal_0");
    let sibling = zellij("terminal_1");
    let mut rig = Rig::with_clock(Some(own.clone()), BodyLens::default(), None, clock);
    let mut snap = snapshot_with_focused_pane(&rig.ws, own.clone());
    snap.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    snap.own_view = Some(SidebarOwnView {
        sibling_count: 1,
        working_pane_ids: vec![sibling.clone()],
        own_view_is_daemon: false,
    });
    snap.viewed_panes = vec![own.clone()];
    snap.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: own.clone(),
    }];
    snap.panes_observed_at_ms = Some(rig.state.pane.clock.now_ms());
    rig.fold(snap.clone(), SnapshotSource::Produced);
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();

    let issued_ms = rig.state.pane.clock.now_ms();
    let anchor = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: sibling,
        origin: FocusOrigin::AutomaticRepair,
        repair_generation: Some(11),
        input_at_ms: None,
        issued_at_ms: issued_ms,
        applied_at_ms: Some(issued_ms),
        state: FocusIntentState::Applied,
        pre_action: snap.client_views.clone(),
        source_pane: Some(own.clone()),
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.state.fold_focus_intent(anchor);
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();

    // While the AutomaticRepair anchor is open in an idle room, frame_timing caps to its bound.
    let (_, armed_timeout) = rig.state.frame_timing();
    assert!(
        armed_timeout <= FOCUS_ANCHOR_FRESH + Duration::from_millis(10),
        "A5: idle room must cap frame_timing to open AutomaticRepair bound (got {armed_timeout:?})"
    );

    // Advance past the bound with no external fold: idle maintenance resolves the failed repair.
    crate::diag::focus_repair::take_appends();
    rig.state
        .pane
        .clock
        .advance(FOCUS_ANCHOR_FRESH + Duration::from_millis(1));
    rig.state.run_maintenance(&mut rig.terminal);
    rig.flush_effects();

    assert!(
        crate::mux::focus_anchor::load(&rig.runtime).is_none(),
        "A5: idle maintenance must retire failed AutomaticRepair anchor at bound"
    );
    assert_eq!(
        crate::diag::focus_repair::take_appends(),
        1,
        "A5: idle maintenance must append one FocusRepairOutcome::Failed record"
    );

    // Once resolved, the deadline disarms and maintenance stops refolding.
    rig.state
        .paint_now(&mut rig.terminal, rig.state.pane.clock.now())
        .unwrap();
    rig.state.pane.dirty = false;
    rig.state.run_maintenance(&mut rig.terminal);
    assert!(
        !rig.state.pane.dirty,
        "A5/B2: maintenance must not refold after AutomaticRepair resolves"
    );
    let (_, disarmed_timeout) = rig.state.frame_timing();
    assert_ne!(
        disarmed_timeout, FRAME_MIN_TIMEOUT,
        "A5/B2: frame_timing must disarm after AutomaticRepair resolves (got {disarmed_timeout:?})"
    );
}

#[test]
fn destination_attachment_failing_user_anchor_rolls_back_and_wakes_clicker() {
    use crate::mux::focus_anchor::{FOCUS_ANCHOR_FRESH, FocusAnchor, FocusIntentState};

    let clock = LoopClock::play("2026-12-08T12:00:00Z".parse().unwrap());
    let clicker_pane = zellij("terminal_0");
    let dest_pane = zellij("terminal_10");
    let baseline = zellij("terminal_1");
    let target = zellij("terminal_2");

    let mut clicker = Rig::with_clock(
        Some(clicker_pane.clone()),
        BodyLens::default(),
        None,
        clock.clone(),
    );
    let mut dest = Rig::with_clock(Some(dest_pane.clone()), BodyLens::default(), None, clock);
    dest.runtime = clicker.runtime.clone();
    dest.state.pane.runtime = clicker.runtime.clone();

    let views = clicker.views.clone();
    let make_frame = |client1_pane: &PaneId, client2_pane: &PaneId| {
        let mut clicker_sidebar = pane("terminal_0", "tab_1");
        clicker_sidebar.command = Some("rimz-sidebar".into());
        let mut dest_sidebar = pane("terminal_10", "tab_2");
        dest_sidebar.command = Some("rimz-sidebar".into());
        let mut frame = crate::sidebar::frame::assemble_frame(
            vec![
                clicker_sidebar,
                pane("terminal_1", "tab_1"),
                dest_sidebar,
                pane("terminal_2", "tab_2"),
            ],
            1,
            "rimz-test",
        );
        frame.client_view_fresh = true;
        frame.client_views = vec![
            crate::pane::ClientPaneView {
                client_id: crate::ids::MuxClientId::Zellij(1),
                pane_id: client1_pane.clone(),
            },
            crate::pane::ClientPaneView {
                client_id: crate::ids::MuxClientId::Zellij(2),
                pane_id: client2_pane.clone(),
            },
        ];
        frame
    };
    views.lock().reconcile_frame(
        &make_frame(&baseline, &target),
        clicker.state.pane.clock.now(),
        Duration::from_secs(60),
    );
    dest.share_views(views.clone());

    let (clicker_wake_tx, clicker_wake_rx) = std::sync::mpsc::sync_channel(8);
    {
        let guard = views.lock();
        let mut subscribers = guard.subscribers.lock().unwrap();
        subscribers.insert(
            clicker.state.pane.config.instance_id.as_str().to_owned(),
            super::super::super::fetch::Subscriber {
                instance_id: clicker.state.pane.config.instance_id.clone(),
                own_pane: clicker_pane.clone(),
                tick_seconds: 10,
                completion: clicker.completion.clone(),
                wake: clicker_wake_tx,
                mirror_offer: Arc::new(AtomicBool::new(false)),
                deferred_revision: Arc::default(),
            },
        );
    }

    let make_snap = |ws: &WorkspaceId, own: &PaneId, working: Vec<PaneId>, obs_ms: u64| {
        let mut s = snapshot_with_panes(
            ws,
            vec![pane("terminal_1", "tab_1"), pane("terminal_2", "tab_2")],
        );
        s.pane_session_name = Some("rimz-test".to_owned());
        s.presence = Some(crate::store::snapshot::SidebarPresence::Active);
        s.own_view = Some(SidebarOwnView {
            sibling_count: working.len(),
            working_pane_ids: working,
            own_view_is_daemon: false,
        });
        s.focused_pane = Some(baseline.clone());
        s.viewed_panes = vec![own.clone(), baseline.clone(), target.clone()];
        s.client_views = vec![
            crate::pane::ClientPaneView {
                client_id: crate::ids::MuxClientId::Zellij(1),
                pane_id: clicker_pane.clone(),
            },
            crate::pane::ClientPaneView {
                client_id: crate::ids::MuxClientId::Zellij(2),
                pane_id: dest_pane.clone(),
            },
        ];
        s.panes_observed_at_ms = Some(obs_ms);
        s
    };

    let start_ms = clicker.state.pane.clock.now_ms();
    clicker.fold(
        make_snap(&clicker.ws, &clicker_pane, vec![baseline.clone()], start_ms),
        SnapshotSource::Produced,
    );
    clicker
        .state
        .paint_now(&mut clicker.terminal, clicker.state.pane.clock.now())
        .unwrap();
    assert_eq!(clicker.view().ui().baseline_pane, Some(baseline.clone()));
    dest.fold(
        make_snap(&dest.ws, &dest_pane, vec![target.clone()], start_ms),
        SnapshotSource::Produced,
    );
    dest.state
        .paint_now(&mut dest.terminal, dest.state.pane.clock.now())
        .unwrap();

    // Clicker clicks target (row 1).
    let row = clicker.state.pane.ui.interactions.line_for_row(1).unwrap() as u16;
    clicker
        .state
        .apply_input(
            [Wakeup::MouseClick { column: 1, row }],
            &mut clicker.terminal,
        )
        .unwrap();
    let input = clicker.view().ctx().focus_rollback.as_ref().unwrap().input;
    // The click put client 1 on the clicker sidebar; the pipe missed leaving it there.
    views.lock().reconcile_frame(
        &make_frame(&clicker_pane, &dest_pane),
        clicker.state.pane.clock.now(),
        Duration::from_secs(60),
    );
    let issued_ms = clicker.state.pane.clock.now_ms();
    let anchor = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: Some(issued_ms),
        issued_at_ms: issued_ms,
        applied_at_ms: Some(issued_ms),
        state: FocusIntentState::Applied,
        pre_action: vec![
            crate::pane::ClientPaneView {
                client_id: crate::ids::MuxClientId::Zellij(1),
                pane_id: clicker_pane.clone(),
            },
            crate::pane::ClientPaneView {
                client_id: crate::ids::MuxClientId::Zellij(2),
                pane_id: dest_pane.clone(),
            },
        ],
        source_pane: Some(clicker_pane.clone()),
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&clicker.runtime, &anchor).unwrap();
    clicker.state.fold_focus_intent(anchor.clone());
    clicker
        .state
        .on_wakeup(
            &mut clicker.terminal,
            Wakeup::FocusDispatched {
                input,
                nonce: anchor.nonce,
            },
        )
        .unwrap();

    // Advance past bound and let the DESTINATION attachment fold first.
    clicker
        .state
        .pane
        .clock
        .advance(FOCUS_ANCHOR_FRESH + Duration::from_millis(1));
    dest.fold(
        make_snap(&dest.ws, &dest_pane, vec![target.clone()], issued_ms + 100),
        SnapshotSource::Produced,
    );
    dest.flush_effects();

    assert!(
        crate::mux::focus_anchor::load(&clicker.runtime).is_none(),
        "A1: destination folding past bound retires the anchor on disk"
    );
    assert!(
        dest.view().ui().notice.is_none(),
        "A1: non-initiating destination attachment must not show the clicker's failure notice"
    );
    assert_eq!(
        clicker.view().ui().notice,
        Some(render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        }),
        "A1: clicker's view must show the focus failed notice even when destination folds first"
    );
    assert!(
        clicker.view().ctx().pending_input_focus.is_none()
            && clicker.view().ctx().focus_rollback.is_none(),
        "A1: clicker's pick and rollback must be cleared when destination folds first"
    );
    assert!(
        matches!(clicker_wake_rx.try_recv(), Ok(Wakeup::Tick)),
        "A1: clicker attachment must be woken to repaint its rolled-back view"
    );

    // Woken clicker runs maintenance and paints its rolled-back baseline selection.
    clicker.state.pane.dirty = false;
    clicker.state.run_maintenance(&mut clicker.terminal);
    assert!(
        clicker.state.pane.dirty,
        "A1: woken clicker must mark dirty and refold on maintenance"
    );
    clicker
        .state
        .paint_now(&mut clicker.terminal, clicker.state.pane.clock.now())
        .unwrap();
    assert_eq!(
        clicker.view().ui().drawn_selection,
        Some(baseline.to_string()),
        "A1: clicker must repaint rolled-back baseline selection"
    );
}

#[test]
fn failed_typed_execute_action_anchor_emits_no_sidebar_key_failed_diag() {
    use crate::mux::focus_anchor::{FOCUS_ANCHOR_FRESH, FocusAnchor, FocusIntentState};

    let clock = LoopClock::play("2026-12-08T12:00:00Z".parse().unwrap());
    let own = zellij("terminal_0");
    let baseline = zellij("terminal_1");
    let target = zellij("terminal_2");
    let mut rig = Rig::with_clock(Some(own.clone()), BodyLens::default(), None, clock);
    let diag_dir = tempfile::tempdir().unwrap();
    let diag = crate::diag::DiagSink::under(
        diag_dir.path().to_path_buf(),
        rig.ws.clone(),
        "rimz-test",
        None,
    );
    rig.state.pane.diag = diag.clone();

    let mut snap = snapshot_with_panes(
        &rig.ws,
        vec![pane("terminal_1", "tab_1"), pane("terminal_2", "tab_1")],
    );
    snap.pane_session_name = Some("rimz-test".to_owned());
    snap.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    snap.own_view = Some(SidebarOwnView {
        sibling_count: 2,
        working_pane_ids: vec![baseline.clone(), target.clone()],
        own_view_is_daemon: false,
    });
    snap.focused_pane = Some(baseline.clone());
    snap.viewed_panes = vec![own.clone(), baseline.clone()];
    snap.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: baseline,
    }];
    let start_ms = rig.state.pane.clock.now_ms();
    snap.panes_observed_at_ms = Some(start_ms);
    let mut panes: Vec<_> = snap.rows().filter_map(|row| row.pane.clone()).collect();
    let mut sidebar = pane(own.raw(), "tab_1");
    sidebar.pane_id = own;
    sidebar.command = Some("rimz-sidebar".into());
    panes.push(sidebar);
    let mut frame = crate::sidebar::frame::assemble_frame(panes, start_ms, "rimz-test");
    frame.client_views = snap.client_views.clone();
    frame.client_view_fresh = true;
    frame.client_view_at_ms = Some(start_ms);
    deliver_sampled(&mut rig, snap.clone(), frame.clone());

    // Typed CLI `execute_action` writes FocusOrigin::User with input_at_ms: None.
    let issued_ms = rig.state.pane.clock.now_ms();
    let anchor = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target,
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: None,
        issued_at_ms: issued_ms,
        applied_at_ms: Some(issued_ms),
        state: FocusIntentState::Applied,
        pre_action: snap.client_views.clone(),
        source_pane: None,
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
    rig.state.fold_focus_intent(anchor);

    rig.state
        .pane
        .clock
        .advance(FOCUS_ANCHOR_FRESH + Duration::from_millis(1));
    snap.panes_observed_at_ms = Some(issued_ms + 100);
    frame.client_view_at_ms = Some(issued_ms + 100);
    deliver_sampled(&mut rig, snap, frame);
    rig.flush_effects();

    assert!(
        crate::mux::focus_anchor::load(&rig.runtime).is_none(),
        "A7: failed typed execute_action anchor must still retire on disk"
    );
    assert!(
        diag.log_path().is_none_or(|path| !path.exists()),
        "A7: failed typed execute_action anchor (input_at_ms: None) must emit no SidebarKeyFailed diag"
    );
}
