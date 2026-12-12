use super::*;

fn mirror_pair(mux: MuxName) -> super::scroll::SharedPanes {
    let mut pair = super::scroll::SharedPanes::new(mux);
    set_cost(&mut pair.snapshot, 1.0);
    let now = pair.snapshot.now;
    Arc::make_mut(&mut Arc::make_mut(&mut pair.snapshot.worktree_groups)[0].rows)[1].pane = None;
    let card = Arc::make_mut(&mut Arc::make_mut(&mut pair.snapshot.worktree_groups)[0].rows)[0]
        .as_agent_mut()
        .unwrap();
    card.sub_agents = vec![
        serde_json::from_value(serde_json::json!({
            "id": "mirror-child", "kind": "claude", "name": "mirror-child",
            "status": "running", "last_activity": now,
        }))
        .unwrap(),
    ];
    pair.sample(&[(1, 0)]);
    pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
        v.state.freeze = None;
    });
    for rig in &mut pair.panes {
        settle_width(rig);
        rig.state.pane.optimistic_watch_until = None;
    }
    pair.panes[0].state.pane.dirty = true;
    pair.clock.advance(Duration::from_secs(1));
    advance_wakeup(&mut pair.panes[0], Wakeup::Snapshot);
    advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot);
    pair
}

fn repaint_source(pair: &mut super::scroll::SharedPanes) {
    let rig = &mut pair.panes[0];
    rig.state.pane.dirty = true;
    rig.state.pane.next_frame = pair.clock.now();
    rig.state
        .advance(
            &mut super::scroll::queued([Wakeup::Snapshot]),
            &mut rig.terminal,
        )
        .unwrap();
}

fn card_less_mirror_pair(mux: MuxName, keys: &[&str]) -> super::scroll::SharedPanes {
    let mut pair = mirror_pair(mux);
    let workflow = crate::sidebar::scenario::Scenario::parse("workflow", "preset workflow")
        .unwrap()
        .at(Duration::ZERO);
    let mut group = workflow.worktree_groups[0].clone();
    group.rows = Arc::new(Vec::new());
    pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
        Arc::make_mut(&mut v.context.current.worktree_groups).splice(
            0..0,
            keys.iter().map(|key| {
                let mut group = group.clone();
                group.key = (*key).into();
                group.label = group.key.clone();
                group
            }),
        );
        v.state.scroll_offset = 0;
        v.state.request(ViewportIntent::Hold);
    });
    repaint_source(&mut pair);
    pair.clock
        .advance(super::super::super::timing::MIRROR_QUIET);
    assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Tick));
    pair
}

fn painted_workflow_sections(rig: &Rig) -> Vec<String> {
    rig.state
        .pane
        .ui
        .sections
        .iter()
        .map(|label| label.as_str())
        .filter(|label| label.starts_with("#wf-"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn hidden_mirror_draws_an_open_inactive_peek_without_changing_its_source() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
            Arc::make_mut(&mut Arc::make_mut(&mut v.context.current.worktree_groups)[0].rows)
                .truncate(1);
            let mut old = v.context.current.worktree_groups[0].clone();
            old.key = "inactive-work".into();
            old.label = old.key.clone();
            old.inactive = Some(crate::store::snapshot::SidebarInactive::Unlanded);
            let rows = Arc::make_mut(&mut old.rows);
            rows.truncate(1);
            rows[0].id = "old-agent".into();
            rows[0].name = "old-agent".into();
            rows[0].pane = None;
            Arc::make_mut(&mut v.context.current.worktree_groups).push(old);
            v.state.toggles.inactive_peek = Some(Default::default());
            v.state.scroll_offset = 0;
        });
        repaint_source(&mut pair);
        let output = FrameOutput::default();
        let hidden = &mut pair.panes[1];
        hidden.terminal = Terminal::with_options(
            PaneBackend::headless(output.clone()),
            ratatui::TerminalOptions {
                viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 80, 40)),
            },
        )
        .unwrap();
        pair.clock.advance(animation_frame(&pair.snapshot));
        let painted = advance_wakeup(&mut pair.panes[1], Wakeup::Tick);
        assert!(painted, "{mux:?}");
        let mut screen = vt100::Parser::new(40.try_into().unwrap(), 80.try_into().unwrap(), 0);
        screen.process(&output.0.lock().unwrap());
        let text = screen.screen().contents();
        assert!(text.contains("1 inactive"), "{mux:?}: {text}");
        assert!(
            text.contains("[ ▾ 1 inactive · 1 unlanded ]"),
            "{mux:?}: {text}"
        );
        assert!(
            text.contains("inactive-work") && text.contains("old-agent"),
            "{mux:?}: {text}"
        );
        assert!(pair.view(0).toggles.inactive_peek.is_some());
    }
}

#[test]
fn wheel_gestures_paint_no_hidden_mirrors_until_one_sweep_at_rest() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        pair.add_hidden(5);
        repaint_source(&mut pair);
        pair.clock.advance(Duration::from_secs(1));
        for rig in pair.panes.iter_mut().skip(1) {
            advance_wakeup(rig, Wakeup::Tick);
        }
        let before = pair
            .panes
            .iter()
            .map(|rig| rig.state.pane.paints)
            .collect::<Vec<_>>();
        for _ in 0..5 {
            pair.clock.advance(Duration::from_millis(40));
            pair.input(0);
            for rig in pair.panes.iter_mut().skip(1) {
                advance_wakeup(rig, Wakeup::Tick);
            }
        }
        let during = pair
            .panes
            .iter()
            .skip(1)
            .enumerate()
            .map(|(index, rig)| rig.state.pane.paints - before[index + 1])
            .collect::<Vec<_>>();
        assert_eq!(during, vec![0; 6], "{mux:?}: no hidden paint during input");
        pair.clock
            .advance(super::super::super::timing::MIRROR_QUIET);
        for rig in pair.panes.iter_mut().skip(1) {
            advance_wakeup(rig, Wakeup::Tick);
        }
        let after = pair
            .panes
            .iter()
            .skip(1)
            .enumerate()
            .map(|(index, rig)| rig.state.pane.paints - before[index + 1])
            .collect::<Vec<_>>();
        assert_eq!(
            after,
            vec![1; 6],
            "{mux:?}: one paint per hidden peer at rest"
        );
    }
}

#[test]
fn a_mid_gesture_native_switch_keeps_the_latest_mirror_target() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        pair.add_hidden(5);
        pair.input(0);
        pair.sample(&[(1, 1)]);
        pair.paint(1);
        let target = pair.plane.views.read().mirror_target;
        let before = pair
            .panes
            .iter()
            .map(|rig| rig.state.pane.paints)
            .collect::<Vec<_>>();
        for (index, rig) in pair
            .panes
            .iter_mut()
            .enumerate()
            .filter(|(index, _)| *index != 1)
        {
            assert!(!advance_wakeup(rig, Wakeup::Tick), "{mux:?}, pane {index}");
        }
        pair.clock
            .advance(super::super::super::timing::MIRROR_QUIET);
        for (index, rig) in pair
            .panes
            .iter_mut()
            .enumerate()
            .filter(|(index, _)| *index != 1)
        {
            assert!(advance_wakeup(rig, Wakeup::Tick), "{mux:?}, pane {index}");
            assert_eq!(rig.state.pane.paints, before[index] + 1);
            assert_eq!(
                rig.state.pane.mirrored.as_ref().map(|last| last.target),
                target
            );
        }
    }
}

#[test]
fn structural_publications_are_prompt_at_rest_but_wait_during_input() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        for input in [false, true] {
            let mut pair = mirror_pair(mux);
            if input {
                pair.input(0);
            }
            let before = pair.plane.views.read().mirror_target;
            pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
                v.state.toggles.expanded_groups.clear();
            });
            repaint_source(&mut pair);
            assert_ne!(pair.plane.views.read().mirror_target, before);
            let offered = pair
                .plane
                .views
                .mirrors
                .step(
                    pair.clock.now(),
                    vec![pair.panes[1].state.pane.config.own_pane.clone()],
                )
                .0;
            assert_eq!(offered.is_empty(), input, "{mux:?}, input={input}");
            assert_eq!(advance_wakeup(&mut pair.panes[1], Wakeup::Tick), !input);
            if input {
                pair.clock
                    .advance(super::super::super::timing::MIRROR_QUIET);
                assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Tick));
            }
        }
    }
}

#[test]
fn hidden_mirrors_structural_layouts_on_both_backends() {
    let mut results = Vec::new();
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        for change in ["appear", "leave", "reorder", "scroll", "open", "close"] {
            let mut pair = mirror_pair(mux);
            if change == "close" {
                let pin = crate::sidebar_pane::render::DelegationPin::current(
                    &pair.snapshot,
                    "agent-0",
                    true,
                );
                pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
                    v.state.toggles.delegation_overrides.extend([pin.clone()]);
                });
                repaint_source(&mut pair);
            }
            let before = pair.plane.views.read().mirror_target;
            match change {
                "appear" | "leave" => {
                    let rows = Arc::make_mut(
                        &mut Arc::make_mut(&mut pair.snapshot.worktree_groups)[0].rows,
                    );
                    if change == "appear" {
                        let mut row = rows[0].clone();
                        row.id = "mirror-new".into();
                        row.name = "mirror-new".into();
                        row.pane = None;
                        rows.insert(1, row);
                    } else {
                        rows.remove(1);
                    }
                    pair.sample(&[(1, 0)]);
                }
                "reorder" => pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
                    Arc::make_mut(
                        &mut Arc::make_mut(&mut v.context.current.worktree_groups)[0].rows,
                    )
                    .swap(0, 1);
                    v.state.scroll_offset = 0;
                    v.state.request(ViewportIntent::Hold);
                }),
                "scroll" => {
                    let source = &mut pair.panes[0];
                    source
                        .state
                        .on_input(Wakeup::Scroll { down: true }, &mut source.terminal)
                        .unwrap();
                }
                _ => {
                    let pin = crate::sidebar_pane::render::DelegationPin::current(
                        &pair.snapshot,
                        "agent-0",
                        change == "open",
                    );
                    pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
                        v.state.toggles.delegation_overrides.extend([pin.clone()]);
                    });
                }
            }
            repaint_source(&mut pair);
            let target = pair.plane.views.read().mirror_target;
            let expected = pair
                .view(0)
                .anchored_rows
                .iter()
                .map(|(id, y)| {
                    (
                        id.clone(),
                        y + pair.panes[0].state.pane.ui.scroll_zone_top as isize,
                    )
                })
                .collect::<Vec<_>>();
            pair.clock.advance(
                animation_frame(&pair.snapshot).max(super::super::super::timing::MIRROR_QUIET),
            );
            let counts = host_pass::thread_counters();
            counts.reset();
            let painted = advance_wakeup(&mut pair.panes[1], Wakeup::Tick);
            results.push((
                mux,
                change,
                target != before,
                painted,
                pair.panes[1].state.pane.ui.painted_rows == expected,
                counts.get(Counter::ViewsLock),
            ));
        }
    }
    let expected = results
        .iter()
        .map(|(mux, change, ..)| (*mux, *change, true, true, true, 1))
        .collect::<Vec<_>>();
    assert_eq!(results, expected);
}

#[test]
fn hidden_mirrors_card_less_group_moves_on_both_backends() {
    let mut results = Vec::new();
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = card_less_mirror_pair(mux, &["wf-a", "wf-b"]);
        let before = pair.plane.views.read().mirror_target;
        let sections = painted_workflow_sections(&pair.panes[1]);
        pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
            Arc::make_mut(&mut v.context.current.worktree_groups).swap(0, 1);
        });
        repaint_source(&mut pair);
        let expected = painted_workflow_sections(&pair.panes[0]);
        assert_ne!(expected, sections, "{mux:?}: the drawn groups swapped");
        pair.clock
            .advance(super::super::super::timing::MIRROR_QUIET);
        let painted = advance_wakeup(&mut pair.panes[1], Wakeup::Tick);
        results.push((
            mux,
            pair.plane.views.read().mirror_target != before,
            painted,
            painted_workflow_sections(&pair.panes[1]) == expected,
        ));
    }
    assert_eq!(
        results,
        vec![
            (MuxName::Tmux, true, true, true),
            (MuxName::Zellij, true, true, true)
        ],
        "card-less group moves must publish and paint the new group order"
    );
}

#[test]
fn hidden_mirrors_card_less_group_scrolls_on_both_backends() {
    let mut results = Vec::new();
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = card_less_mirror_pair(
            mux,
            &[
                "wf-a", "wf-b", "wf-c", "wf-d", "wf-e", "wf-f", "wf-g", "wf-h",
            ],
        );
        assert!(pair.view(0).anchored_rows.is_empty());
        assert!(pair.panes[0].state.pane.ui.painted_rows.is_empty());
        let before = pair.plane.views.read().mirror_target;
        let sections = painted_workflow_sections(&pair.panes[1]);
        pair.input(0);
        assert_eq!(pair.view(0).scroll_offset, 3);
        assert!(pair.view(0).anchored_rows.is_empty());
        pair.clock
            .advance(super::super::super::timing::MIRROR_QUIET);
        repaint_source(&mut pair);
        let expected = painted_workflow_sections(&pair.panes[0]);
        assert_ne!(expected, sections, "{mux:?}: the drawn groups scrolled");
        let painted = advance_wakeup(&mut pair.panes[1], Wakeup::Tick);
        results.push((
            mux,
            pair.plane.views.read().mirror_target != before,
            painted,
            painted_workflow_sections(&pair.panes[1]) == expected,
        ));
    }
    assert_eq!(
        results,
        vec![
            (MuxName::Tmux, true, true, true),
            (MuxName::Zellij, true, true, true)
        ],
        "card-less group scrolls must publish and paint the target window"
    );
}

#[test]
fn hidden_mirrors_last_card_height_changes_in_a_fitting_roster() {
    let mut results = Vec::new();
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        let rows = Arc::make_mut(&mut Arc::make_mut(&mut pair.snapshot.worktree_groups)[0].rows);
        let mut child = rows[0].as_agent().unwrap().sub_agents[0].clone();
        child.id = "tail-existing-child".into();
        child.name = "tail-existing-child".into();
        let last = rows[1].as_agent_mut().unwrap();
        last.delegated_cost_usd = Some(1.0);
        last.sub_agents = vec![child];
        for rig in &mut pair.panes {
            rig.terminal = Terminal::with_options(
                PaneBackend::headless(std::io::sink()),
                ratatui::TerminalOptions {
                    viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 80, 160)),
                },
            )
            .unwrap();
        }
        pair.sample(&[(1, 0)]);
        let pin =
            crate::sidebar_pane::render::DelegationPin::current(&pair.snapshot, "agent-1", true);
        pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
            v.state.toggles.delegation_overrides.extend([pin.clone()]);
        });
        repaint_source(&mut pair);
        assert_eq!(
            pair.view(0).anchored_rows.last().map(|(id, _)| id.as_str()),
            Some("agent-1")
        );
        let output = FrameOutput::default();
        pair.panes[1]
            .terminal
            .backend_mut()
            .play_output(output.clone());
        pair.clock.advance(animation_frame(&pair.snapshot));
        assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Tick));
        let mut screen = vt100::Parser::new(160.try_into().unwrap(), 80.try_into().unwrap(), 0);
        screen.process(&std::mem::take(&mut *output.0.lock().unwrap()));
        assert!(screen.screen().contents().contains("tail-existing-child"));
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let _subscription = pair.plane.subscribe(&pair.panes[1].state.pane.config, send);
        for adding in [true, false] {
            let before = pair.plane.views.read().mirror_target;
            let starts = pair.view(0).anchored_rows;
            let rows =
                Arc::make_mut(&mut Arc::make_mut(&mut pair.snapshot.worktree_groups)[0].rows);
            let mut child = rows[0].as_agent().unwrap().sub_agents[0].clone();
            child.id = "tail-child".into();
            child.name = "tail-child".into();
            // A model gives the new entry its second line, so the last card changes height.
            child.model = Some("Opus".into());
            let last = rows[1].as_agent_mut().unwrap();
            if adding {
                last.sub_agents.push(child);
            } else {
                last.sub_agents.pop();
            }
            pair.sample(&[(1, 0)]);
            repaint_source(&mut pair);
            assert_eq!(pair.panes[0].state.pane.ui.drawn_scroll_max, Some(0));
            assert_eq!(pair.view(0).anchored_rows, starts);
            pair.clock.advance(animation_frame(&pair.snapshot));
            let painted = advance_wakeup(&mut pair.panes[1], Wakeup::Tick);
            screen.process(&std::mem::take(&mut *output.0.lock().unwrap()));
            results.push((
                mux,
                adding,
                pair.plane.views.read().mirror_target != before,
                matches!(receive.try_recv(), Ok(Wakeup::Tick)),
                painted,
                screen.screen().contents().contains("tail-child") == adding,
            ));
        }
    }
    let expected = results
        .iter()
        .map(|(mux, adding, ..)| (*mux, *adding, true, true, true, true))
        .collect::<Vec<_>>();
    assert_eq!(results, expected);
}

#[test]
fn a_mirror_ahead_of_its_source_paint_writes_the_layout_only_once() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        let before = pair.plane.views.read().mirror_target;
        pair.snapshot.theme.display.card_density = crate::config::CardDensityMode::Expanded;
        pair.sample(&[(1, 0)]);
        pair.panes[0].state.on_snapshot();
        assert_eq!(pair.plane.views.read().mirror_target, before);

        let output = FrameOutput::default();
        pair.panes[1]
            .terminal
            .backend_mut()
            .play_output(output.clone());
        pair.panes[1].state.pane.mirrored = None;
        assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Tick));
        assert!(!std::mem::take(&mut *output.0.lock().unwrap()).is_empty());
        assert_ne!(
            pair.panes[1].state.pane.ui.painted_rows,
            pair.panes[0].state.pane.ui.painted_rows
        );

        repaint_source(&mut pair);
        let target = pair.plane.views.read().mirror_target;
        assert_ne!(target, before);
        assert_eq!(
            pair.panes[1].state.pane.ui.painted_rows,
            pair.panes[0].state.pane.ui.painted_rows
        );
        advance_wakeup(&mut pair.panes[1], Wakeup::Tick);
        let repeated = std::mem::take(&mut *output.0.lock().unwrap());
        assert_eq!(
            repeated, b"",
            "{mux:?}: publishing the already-mirrored layout emits no bytes"
        );
        assert_eq!(
            pair.panes[1]
                .state
                .pane
                .mirrored
                .as_ref()
                .map(|last| last.target),
            target
        );

        pair.snapshot.theme.display.card_density = crate::config::CardDensityMode::Auto;
        pair.sample(&[(1, 0)]);
        repaint_source(&mut pair);
        assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Tick));
        assert!(!output.0.lock().unwrap().is_empty());
    }
}

#[test]
fn hidden_mirrors_coalesce_at_grant_to_the_latest_layout() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        let paints = pair.panes[1].state.pane.paints;
        for offset in [3, 6] {
            pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
                v.state.scroll_offset = offset;
                v.state.request(ViewportIntent::Hold);
            });
            repaint_source(&mut pair);
            pair.clock.advance(Duration::from_millis(150));
            let rig = &mut pair.panes[1];
            let (painted, _) = rig
                .state
                .advance(&mut super::scroll::queued([]), &mut rig.terminal)
                .unwrap();
            assert!(!painted, "{mux:?}: a due mirror needs an offer");
        }
        assert!(
            advance_wakeup(&mut pair.panes[1], Wakeup::Tick),
            "{mux:?}: latest layout mirrors"
        );
        assert_eq!(pair.panes[1].state.pane.paints, paints + 1);
        assert_eq!(
            pair.panes[1].state.pane.ui.painted_rows,
            pair.panes[0].state.pane.ui.painted_rows
        );
        assert!(!advance_wakeup(&mut pair.panes[1], Wakeup::Tick));
    }
}

#[test]
fn layout_publications_ignore_numbers_clocks_and_scroll_easing() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        let target = pair.plane.views.read().mirror_target;
        assert!(target.is_some(), "a painted layout is published");
        let paints = pair.panes[1].state.pane.paints;
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let _subscription = pair.plane.subscribe(&pair.panes[1].state.pane.config, send);
        Arc::make_mut(&mut Arc::make_mut(&mut pair.snapshot.worktree_groups)[0].rows)[0].name =
            "renamed-card-0".into();
        pair.sample(&[(1, 0)]);
        repaint_source(&mut pair);
        assert_eq!(
            pair.plane.views.read().mirror_target,
            target,
            "{mux:?}: rename only"
        );
        assert!(
            receive.try_recv().is_err(),
            "{mux:?}: rename wakes no hidden pane"
        );
        assert!(!advance_wakeup(&mut pair.panes[1], Wakeup::Tick));
        set_cost(&mut pair.snapshot, 5.0);
        pair.sample(&[(1, 0)]);
        for elapsed in [1, 100, 1000, 11000] {
            pair.clock.advance(Duration::from_millis(elapsed));
            repaint_source(&mut pair);
            assert_eq!(
                pair.plane.views.read().mirror_target,
                target,
                "{mux:?}: number/clock only"
            );
            let counts = host_pass::thread_counters();
            counts.reset();
            assert!(!advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot));
            assert_eq!(counts.get(Counter::ViewsLock), 0);
        }
        assert_eq!(pair.panes[1].state.pane.paints, paints);
        let source = &mut pair.panes[0];
        source
            .state
            .on_input(Wakeup::Scroll { down: true }, &mut source.terminal)
            .unwrap();
        let scrolled = pair.plane.views.read().mirror_target;
        assert_ne!(scrolled, target);
        for _ in 0..5 {
            pair.clock.advance(animation_frame(&pair.snapshot));
            repaint_source(&mut pair);
            assert_eq!(
                pair.plane.views.read().mirror_target,
                scrolled,
                "ease frames keep target placements"
            );
        }
    }
}

#[test]
fn the_mirror_driver_offers_only_unmapped_subscribers() {
    let mut results = Vec::new();
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        let mut subscriptions = Vec::new();
        let mut receivers = Vec::new();
        for rig in &pair.panes {
            let (send, receive) = std::sync::mpsc::sync_channel(1);
            subscriptions.push(pair.plane.subscribe(&rig.state.pane.config, send));
            receivers.push(receive);
        }
        pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
            v.state.toggles.expanded_groups.clear();
        });
        repaint_source(&mut pair);
        assert!(
            receivers
                .iter()
                .all(|receiver| receiver.try_recv().is_err())
        );
        pair.plane.views.mirrors.dispatch(pair.clock.now());
        results.push((
            mux,
            receivers[0].try_recv().is_err(),
            matches!(receivers[1].try_recv(), Ok(Wakeup::Tick)),
        ));
    }
    assert_eq!(
        results,
        [(MuxName::Tmux, true, true), (MuxName::Zellij, true, true)]
    );
}

#[test]
fn hidden_mirror_preserves_view_and_arrival_obligations() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
            v.state.scroll_offset = 3;
            v.state.request(ViewportIntent::Hold);
        });
        repaint_source(&mut pair);
        pair.clock.advance(animation_frame(&pair.snapshot));
        assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Tick));
        assert_eq!(
            pair.panes[1]
                .state
                .pane
                .mirrored
                .as_ref()
                .map(|last| last.target),
            pair.plane.views.read().mirror_target,
            "{mux:?}: consume the scrolled target before resizing"
        );
        let baseline = pair.panes[1].state.pane.painted_baseline.clone();
        let cursor = pair.panes[1].state.pane.own.revision;
        let reductions = pair.panes[1].state.pane.content_applications;
        let state = format!("{:?}", pair.view(0));
        let context = pair.panes[0].state.inspect_view(|_, v| {
            (
                v.anim_start,
                v.tab_read_dwell_until,
                v.last_folded_focus_intent,
            )
        });
        pair.panes[1].terminal = terminal_with_width(39);
        pair.clock.advance(animation_frame(&pair.snapshot));
        assert!(
            advance_wakeup(&mut pair.panes[1], Wakeup::Resize),
            "{mux:?}: a real resize re-mirrors"
        );
        assert_eq!(
            pair.panes[1].state.pane.mirrored.as_ref().unwrap().size,
            ratatui::layout::Size::new(39, 24)
        );
        let own = &pair.panes[1].state.pane.config.own_pane;
        assert_eq!(pair.plane.record_binding(own), (false, false));
        assert_eq!(format!("{:?}", pair.view(0)), state);
        assert_eq!(
            pair.panes[0].state.inspect_view(|_, v| (
                v.anim_start,
                v.tab_read_dwell_until,
                v.last_folded_focus_intent
            )),
            context
        );
        assert_eq!(pair.panes[1].state.pane.painted_baseline, baseline);
        assert_eq!(pair.panes[1].state.pane.own.revision, cursor);
        assert_eq!(pair.panes[1].state.pane.content_applications, reductions);
        pair.sample(&[]);
        set_cost(&mut pair.snapshot, 5.0);
        pair.sample(&[]);
        pair.sample(&[(1, 1)]);
        pair.clock.advance(animation_frame(&pair.snapshot));
        assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot));
        let arrived = pair.view(1);
        assert!(arrived.freeze.is_some());
        assert_eq!(arrived.last_order.rows, arrived.freeze.unwrap().frozen.rows);
        assert!(
            pair.panes[1]
                .state
                .inspect_view(|_, v| v.tab_read_dwell_until.is_some())
        );
        assert!(!arrived.cost_rolls.any_rolling(
            arrived.frame_ms,
            pair.snapshot.theme.display.resolved_refresh_ms()
        ));
    }
}

#[test]
fn auto_density_arrival_only_shifts_rows_below_the_new_selection() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = super::scroll::SharedPanes::new(mux);
        pair.snapshot.theme.display.card_density = crate::config::CardDensityMode::Auto;
        for row in Arc::make_mut(&mut Arc::make_mut(&mut pair.snapshot.worktree_groups)[0].rows) {
            let card = row.as_agent_mut().unwrap();
            card.prompt = Some("inspect auth".into());
            card.usage.total_tokens = Some(1000);
            card.usage.cache_read_input_tokens = Some(500);
        }
        for rig in &mut pair.panes {
            rig.terminal = Terminal::with_options(
                PaneBackend::headless(std::io::sink()),
                ratatui::TerminalOptions {
                    viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 80, 160)),
                },
            )
            .unwrap();
            settle_width(rig);
            rig.state.pane.optimistic_watch_until = None;
        }
        let rows = &pair.snapshot.worktree_groups[0].rows;
        let source = rows[0].pane.as_ref().unwrap().pane_id.clone();
        let destination = rows[10].pane.as_ref().unwrap().pane_id.clone();
        pair.snapshot.focused_pane = Some(source.clone());
        pair.sample_with(&[(1, 0)], |frame| {
            frame.client_views[0].pane_id = source;
        });
        pair.clock.advance(Duration::from_secs(1));
        repaint_source(&mut pair);
        pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
            v.state.freeze = None;
        });
        repaint_source(&mut pair);
        assert_eq!(pair.view(0).drawn_selection.as_deref(), Some("agent-0"));
        assert!(pair.view(0).freeze.is_none());
        assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot));
        let mirrored_rows = pair.panes[1].state.pane.ui.painted_rows.clone();
        assert_eq!(mirrored_rows.len(), 20);
        assert_eq!(pair.panes[1].state.pane.ui.drawn_scroll_max, Some(0));
        assert_eq!(
            pair.plane
                .record_binding(&pair.panes[1].state.pane.config.own_pane),
            (false, false)
        );

        pair.snapshot.focused_pane = Some(destination.clone());
        pair.sample_with(&[(1, 1)], |frame| {
            frame.client_views[0].pane_id = destination.clone();
        });
        pair.clock.advance(animation_frame(&pair.snapshot));
        let paints = pair.panes[1].state.pane.paints;
        assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot));
        assert_eq!(pair.panes[1].state.pane.paints, paints + 1);
        assert_eq!(pair.view(1).selected_pane, Some(destination));
        let arrived_rows = &pair.panes[1].state.pane.ui.painted_rows;
        assert_eq!(arrived_rows.len(), mirrored_rows.len());
        let selected = mirrored_rows
            .iter()
            .position(|(id, _)| id == "agent-10")
            .unwrap();
        assert_eq!(
            arrived_rows[..=selected],
            mirrored_rows[..=selected],
            "{mux:?}: arrival preserves every row through the newly selected card's start"
        );
        let mirrored_height = mirrored_rows[selected + 1].1 - mirrored_rows[selected].1;
        let arrived_height = arrived_rows[selected + 1].1 - arrived_rows[selected].1;
        assert!(
            arrived_height > mirrored_height,
            "{mux:?}: the newly selected card opens"
        );
        let growth = arrived_height - mirrored_height;
        let shifted = mirrored_rows[selected + 1..]
            .iter()
            .map(|(id, row)| (id.clone(), *row + growth))
            .collect::<Vec<_>>();
        assert_eq!(
            &arrived_rows[selected + 1..],
            shifted.as_slice(),
            "{mux:?}: every following row moves by exactly the card's growth"
        );
    }
}

#[test]
fn tmux_hidden_mirrors_defer_pixel_transmissions_until_arrival() {
    use crate::sidebar_pane::pets::{PetAssets, PetBody, PetGridSize, PetPixelView, PetView};
    use crate::sidebar_pane::pixel::PixelRenderCaps;

    for resident_pet in [false, true] {
        let mut pair = mirror_pair(MuxName::Tmux);
        pair.snapshot.theme.mode = crate::config::ThemeMode::Truecolor;
        pair.snapshot.theme.display.pixel = crate::config::PixelMode::Auto;
        pair.snapshot.theme.pets.enabled = false;
        Arc::make_mut(&mut Arc::make_mut(&mut pair.snapshot.worktree_groups)[0].rows)[0]
            .as_agent_mut()
            .unwrap()
            .usage
            .context_pct = Some(50);
        pair.panes[1].state.pane.paint = FramePainter::with_assets(
            PetAssets::test_loaded_pixel_frame("codex"),
            PixelRenderCaps {
                pixel_transport: true,
                kitty_clients: true,
            },
            true,
        );
        if resident_pet {
            // The pet went resident while a client sample still placed the pane on screen.
            pair.sample(&[(1, 1)]);
            let rig = &mut pair.panes[1];
            let permit = rig
                .state
                .image_permit(pair.clock.now())
                .expect("a sampled pane holds a permit");
            rig.state.pane.ui.pet = Some(PetView {
                body: Some(PetBody::Pixel(PetPixelView {
                    pet_id: "codex".into(),
                    sprite_index: 0,
                    image_id: 0x520000,
                    size: PetGridSize { cols: 2, rows: 1 },
                })),
                caption: None,
                frame_interval: None,
            });
            rig.state
                .pane
                .paint
                .ensure_pixel_transmitted(&mut Vec::new(), &rig.state.pane.ui, &permit)
                .unwrap();
        }
        let rig = &mut pair.panes[1];
        let output = FrameOutput::default();
        rig.terminal.backend_mut().play_output(output.clone());
        pair.sample(&[(1, 0)]);
        pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
            v.state.toggles.expanded_groups.clear();
        });
        repaint_source(&mut pair);
        pair.clock.advance(animation_frame(&pair.snapshot));
        assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Tick));
        let bytes = std::mem::take(&mut *output.0.lock().unwrap());
        assert!(
            !bytes.windows(3).any(|bytes| bytes == b"\x1b_G"),
            "a tmux mirror emits no graphics, including deletes and slot sweeps"
        );
        let rig = &mut pair.panes[1];
        assert!(
            rig.state.pane.ui.meter_pixels.is_none(),
            "a mirror draws the cell meter"
        );
        pair.sample(&[(1, 1)]);
        pair.clock.advance(animation_frame(&pair.snapshot));
        assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot));
        let bytes = output.0.lock().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.contains("a=d,d=I,i=5373952,") && text.matches("a=d,d=I").count() >= 512,
            "arrival sweeps the slot it takes"
        );
        assert!(
            text.contains("a=t"),
            "arrival transmits the meter that the mirror did not mark resident"
        );
    }
}

const SLOT_CAPS: crate::sidebar_pane::pixel::PixelRenderCaps =
    crate::sidebar_pane::pixel::PixelRenderCaps {
        pixel_transport: true,
        kitty_clients: true,
    };

/// The first slot base free in `rig`'s pool, or `None` with every slot held.
/// It probes the lock files directly, so it takes no slot a painter counts.
fn first_free_slot(rig: &Rig) -> Option<u32> {
    (0..=u8::MAX)
        .find(|&index| hold_slot_lock(rig, index).is_some())
        .map(|index| crate::sidebar_pane::pixel::PixelSlot::new(index).base())
}

/// Hold slot `index` of `rig`'s pool as another sidebar would, if it is free.
fn hold_slot_lock(rig: &Rig, index: u8) -> Option<crate::disk::lock::WorkspaceLock> {
    crate::disk::lock::WorkspaceLock::try_acquire(&rig.runtime.shared_pixel_slot_lock(index))
        .unwrap()
}

fn amend_for_pixel_meters(snapshot: &mut SidebarSnapshot) {
    snapshot.theme.mode = crate::config::ThemeMode::Truecolor;
    snapshot.theme.display.pixel = crate::config::PixelMode::Auto;
    snapshot.theme.pets.enabled = false;
    Arc::make_mut(&mut Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)[0]
        .as_agent_mut()
        .unwrap()
        .usage
        .context_pct = Some(50);
}

/// A tmux pair whose hidden pane 1 can draw pixel meters, then arrives and takes slot 0.
fn arrived_pixel_pair(
    caps: crate::sidebar_pane::pixel::PixelRenderCaps,
) -> (super::scroll::SharedPanes, FrameOutput) {
    let mut pair = mirror_pair(MuxName::Tmux);
    amend_for_pixel_meters(&mut pair.snapshot);
    let rig = &mut pair.panes[1];
    rig.state.pane.paint = FramePainter::new(caps, true, rig.runtime.clone());
    let output = FrameOutput::default();
    rig.terminal.backend_mut().play_output(output.clone());
    pair.sample(&[(1, 1)]);
    pair.clock.advance(animation_frame(&pair.snapshot));
    assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot));
    let arrival = std::mem::take(&mut *output.0.lock().unwrap());
    assert_eq!(
        String::from_utf8_lossy(&arrival).contains("a=t"),
        caps == SLOT_CAPS
    );
    (pair, output)
}

#[test]
fn a_departed_pixel_pane_mirrors_once_blank_and_returns_its_slot() {
    for caps in [
        SLOT_CAPS,
        crate::sidebar_pane::pixel::PixelRenderCaps::default(),
    ] {
        let holds = caps == SLOT_CAPS;
        let (mut pair, output) = arrived_pixel_pair(caps);
        assert_eq!(
            first_free_slot(&pair.panes[1]),
            Some(if holds { 0x520200 } else { 0x520000 })
        );
        pair.sample(&[(1, 0)]);
        repaint_source(&mut pair);
        let paints = pair.panes[1].state.pane.paints;
        for _ in 0..4 {
            pair.clock.advance(
                super::super::super::timing::MIRROR_QUIET + animation_frame(&pair.snapshot),
            );
            advance_wakeup(&mut pair.panes[1], Wakeup::Tick);
        }
        assert_eq!(
            pair.panes[1].state.pane.paints - paints,
            u64::from(holds),
            "only a held slot makes an unchanged layout due a mirror"
        );
        let bytes = output.0.lock().unwrap();
        assert!(!bytes.windows(3).any(|bytes| bytes == b"\x1b_G"));
        assert!(!String::from_utf8_lossy(&bytes).contains('\u{10eeee}'));
        drop(bytes);
        assert!(!pair.panes[1].state.pane.paint.holds_slot());
        assert_eq!(first_free_slot(&pair.panes[1]), Some(0x520000));
    }
}

#[test]
fn an_on_screen_pane_returns_its_slot_after_the_frame_of_deletes_once_pixels_turn_off() {
    let (mut pair, output) = arrived_pixel_pair(SLOT_CAPS);
    assert_eq!(first_free_slot(&pair.panes[1]), Some(0x520200));
    pair.snapshot.theme.display.pixel = crate::config::PixelMode::Off;
    pair.sample(&[(1, 1)]);
    pair.clock.advance(animation_frame(&pair.snapshot));
    assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot));
    let first =
        String::from_utf8_lossy(&std::mem::take(&mut *output.0.lock().unwrap())).into_owned();
    assert!(
        first.contains("a=d"),
        "the first frame deletes the ids: {}",
        first.escape_debug()
    );
    assert!(
        pair.panes[1].state.pane.paint.holds_slot(),
        "the slot outlives the frame that carries its deletes"
    );
    assert_eq!(first_free_slot(&pair.panes[1]), Some(0x520200));

    let paints = pair.panes[1].state.pane.paints;
    let rig = &mut pair.panes[1];
    rig.state.pane.dirty = true;
    pair.clock.advance(animation_frame(&pair.snapshot));
    rig.state.pane.next_frame = pair.clock.now();
    advance_wakeup(rig, Wakeup::Snapshot);
    assert!(rig.state.pane.paints > paints, "a second frame paints");
    assert!(
        !rig.state.pane.paint.holds_slot(),
        "the pass after the written deletes returns the slot"
    );
    assert_eq!(first_free_slot(rig), Some(0x520000));
}

#[test]
fn a_pane_returning_before_its_mirror_grant_keeps_its_slot() {
    let (mut pair, output) = arrived_pixel_pair(SLOT_CAPS);
    pair.sample(&[(1, 0)]);
    repaint_source(&mut pair);
    let paints = pair.panes[1].state.pane.paints;
    let rig = &mut pair.panes[1];
    rig.state
        .advance(
            &mut super::scroll::queued([Wakeup::Tick]),
            &mut rig.terminal,
        )
        .unwrap();
    assert_eq!(rig.state.pane.paints, paints, "no grant yet");
    pair.sample(&[(1, 1)]);
    pair.clock.advance(animation_frame(&pair.snapshot));
    assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot));
    let text = String::from_utf8_lossy(&output.0.lock().unwrap()).into_owned();
    assert!(!text.contains("a=d"), "no sweep: {}", text.escape_debug());
    assert!(
        !text.contains("a=t"),
        "no transmit: {}",
        text.escape_debug()
    );
    assert!(pair.panes[1].state.pane.paint.holds_slot());
    assert_eq!(first_free_slot(&pair.panes[1]), Some(0x520200));
}

/// Paint `rig` once more on a dirty pass and return what it wrote.
fn forced_frame(rig: &mut Rig, clock: &LoopClock, output: &FrameOutput) -> String {
    rig.state.pane.dirty = true;
    rig.state.pane.next_frame = clock.now();
    assert!(advance_wakeup(rig, Wakeup::Snapshot), "the pass paints");
    String::from_utf8_lossy(&std::mem::take(&mut *output.0.lock().unwrap())).into_owned()
}

#[test]
fn a_client_new_to_the_session_resends_a_held_slots_images_once_in_place() {
    let (mut pair, output) = arrived_pixel_pair(SLOT_CAPS);
    pair.sample(&[(1, 1), (2, 1)]);
    assert!(
        advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot),
        "the attach paints without another trigger"
    );
    let attach =
        String::from_utf8_lossy(&std::mem::take(&mut *output.0.lock().unwrap())).into_owned();
    assert!(attach.contains("a=t"), "{}", attach.escape_debug());
    assert!(!attach.contains("a=d"), "{}", attach.escape_debug());
    let after = forced_frame(&mut pair.panes[1], &pair.clock, &output);
    assert!(!after.contains("a=t"), "{}", after.escape_debug());

    for (clients, why) in [
        (&[(1, 1), (2, 1)][..], "the same clients"),
        (&[(1, 1), (2, 0)][..], "a client moving between panes"),
        (&[(1, 1)][..], "a client leaving"),
    ] {
        pair.sample(clients);
        pair.clock.advance(animation_frame(&pair.snapshot));
        let frame = forced_frame(&mut pair.panes[1], &pair.clock, &output);
        assert!(!frame.contains("a=t"), "{why}: {}", frame.escape_debug());
    }

    // A pane off screen keeps its slot until its mirror grant, and resends on its return.
    pair.sample(&[(1, 0)]);
    repaint_source(&mut pair);
    pair.sample(&[(1, 0), (3, 0)]);
    let rig = &mut pair.panes[1];
    rig.state
        .advance(
            &mut super::scroll::queued([Wakeup::Snapshot]),
            &mut rig.terminal,
        )
        .unwrap();
    assert!(rig.state.pane.paint.holds_slot());
    pair.sample(&[(1, 1), (3, 0)]);
    pair.clock.advance(animation_frame(&pair.snapshot));
    assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot));
    let back = String::from_utf8_lossy(&output.0.lock().unwrap()).into_owned();
    assert!(back.contains("a=t"), "{}", back.escape_debug());
    assert!(!back.contains("a=d"), "{}", back.escape_debug());
}

#[test]
fn a_held_back_paint_asks_once_per_client_attach_and_resends_when_it_paints() {
    let (mut pair, output) = arrived_pixel_pair(SLOT_CAPS);
    let rig = &mut pair.panes[1];
    rig.state
        .pane
        .paint_hold
        .engage(rig.state.pane.clock.now(), u64::MAX);
    pair.sample(&[(1, 1), (2, 1)]);
    assert!(
        !advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot),
        "the hold blocks paint"
    );
    let rig = &mut pair.panes[1];
    let later = pair.clock.now() + Duration::from_secs(1);
    rig.state.pane.dirty = false;
    rig.state.pane.next_frame = later;
    advance_wakeup(rig, Wakeup::Snapshot);
    assert!(
        rig.state.pane.next_frame > pair.clock.now(),
        "a pass that saw the count already does not ask for a frame at once again"
    );

    rig.state.pane.paint_hold.release();
    output.0.lock().unwrap().clear();
    let painted = forced_frame(rig, &pair.clock, &output);
    assert!(painted.contains("a=t"), "{}", painted.escape_debug());
    assert!(!painted.contains("a=d"), "{}", painted.escape_debug());
}

#[test]
fn a_slot_taken_after_a_client_attach_sends_its_images_once() {
    let mut pair = mirror_pair(MuxName::Tmux);
    amend_for_pixel_meters(&mut pair.snapshot);
    let rig = &mut pair.panes[1];
    rig.state.pane.paint = FramePainter::new(SLOT_CAPS, true, rig.runtime.clone());
    let output = FrameOutput::default();
    rig.terminal.backend_mut().play_output(output.clone());
    pair.sample(&[(1, 0), (2, 0)]);
    advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot);
    pair.sample(&[(1, 1), (2, 0)]);
    pair.clock.advance(animation_frame(&pair.snapshot));
    assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot));
    let arrival =
        String::from_utf8_lossy(&std::mem::take(&mut *output.0.lock().unwrap())).into_owned();
    assert!(arrival.contains("a=t"), "the take sends");
    pair.clock.advance(animation_frame(&pair.snapshot));
    let second = forced_frame(&mut pair.panes[1], &pair.clock, &output);
    assert!(!second.contains("a=t"), "{}", second.escape_debug());
}

#[test]
fn a_hidden_pane_without_a_painted_view_returns_its_slot_unpainted() {
    let (mut pair, output) = arrived_pixel_pair(SLOT_CAPS);
    pair.sample(&[]);
    for rig in &mut pair.panes {
        rig.state.pane.optimistic_watch_until = None;
    }
    pair.clock.advance(animation_frame(&pair.snapshot));
    advance_wakeup(&mut pair.panes[0], Wakeup::Snapshot);
    let paints = pair.panes[1].state.pane.paints;
    assert!(!advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot));
    assert!(pair.plane.views.read().mirror_target.is_none());
    assert_eq!(pair.panes[1].state.pane.paints, paints);
    assert!(
        output.0.lock().unwrap().is_empty(),
        "the release paints nothing"
    );
    assert_eq!(first_free_slot(&pair.panes[1]), Some(0x520000));
}

#[test]
fn a_denied_pane_retries_on_its_next_arrival_without_a_mirror() {
    let mut pair = mirror_pair(MuxName::Tmux);
    amend_for_pixel_meters(&mut pair.snapshot);
    let rig = &mut pair.panes[1];
    rig.state.pane.paint = FramePainter::new(SLOT_CAPS, true, rig.runtime.clone());
    let mut held = (0..=u8::MAX)
        .map(|index| hold_slot_lock(rig, index).unwrap())
        .collect::<Vec<_>>();
    let output = FrameOutput::default();
    rig.terminal.backend_mut().play_output(output.clone());
    let start = pair.clock.now();
    pair.sample(&[(1, 1)]);
    pair.clock.advance(animation_frame(&pair.snapshot));
    assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot));
    let denied = std::mem::take(&mut *output.0.lock().unwrap());
    assert!(!String::from_utf8_lossy(&denied).contains("a=t"));

    pair.sample(&[(1, 0)]);
    repaint_source(&mut pair);
    let paints = pair.panes[1].state.pane.paints;
    pair.clock.advance(animation_frame(&pair.snapshot));
    advance_wakeup(&mut pair.panes[1], Wakeup::Tick);
    assert_eq!(
        pair.panes[1].state.pane.paints, paints,
        "a pane holding no slot is due no mirror"
    );

    drop(held.pop());
    pair.sample(&[(1, 1)]);
    pair.clock.advance(animation_frame(&pair.snapshot));
    assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot));
    assert!(
        pair.clock.now() < start + Duration::from_secs(2),
        "the arrival lands inside the on-screen retry spacing"
    );
    let arrival = String::from_utf8_lossy(&output.0.lock().unwrap()).into_owned();
    assert!(
        arrival.contains("a=t"),
        "the arrival retries the take: {}",
        arrival.escape_debug()
    );
}

#[test]
fn no_painted_view_publishes_no_hidden_mirror() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        assert!(pair.plane.views.read().mirror_target.is_some());
        pair.sample(&[]);
        for rig in &mut pair.panes {
            rig.state.pane.optimistic_watch_until = None;
            advance_wakeup(rig, Wakeup::Snapshot);
        }
        assert!(pair.plane.views.read().mirror_target.is_none());
        Arc::make_mut(&mut Arc::make_mut(&mut pair.snapshot.worktree_groups)[0].rows).remove(0);
        pair.sample(&[]);
        pair.clock.advance(animation_frame(&pair.snapshot));
        for rig in &mut pair.panes {
            assert!(!advance_wakeup(rig, Wakeup::Snapshot));
        }
    }
}

#[test]
fn blocked_hidden_pass_requests_nothing_but_releases_an_offer() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        let rig = &mut pair.panes[1];
        let size = rig.terminal.get_frame().area().as_size();
        rig.terminal = Terminal::new(PaneBackend::captured(size.width, size.height + 1)).unwrap();
        let queue = rig.state.views.registry.mirrors.clone();
        rig.state
            .paint_hidden_mirror_if_due(&mut rig.terminal, false)
            .unwrap();
        queue.dispatch(pair.clock.now());
        assert!(
            !rig.state.views.mirror_offer.load(Ordering::Acquire),
            "{mux:?}: a blocked due pass must not request an offer"
        );
        rig.state
            .paint_hidden_mirror_if_due(&mut rig.terminal, true)
            .unwrap();
        queue.dispatch(pair.clock.now());
        assert!(rig.state.views.mirror_offer.load(Ordering::Acquire));
        let paints = rig.state.pane.paints;
        rig.state
            .paint_hidden_mirror_if_due(&mut rig.terminal, false)
            .unwrap();
        queue.dispatch(pair.clock.now());
        assert!(!rig.state.views.mirror_offer.load(Ordering::Acquire));
        assert_eq!(rig.state.pane.paints, paints);
        rig.state
            .paint_hidden_mirror_if_due(&mut rig.terminal, true)
            .unwrap();
        queue.dispatch(pair.clock.now());
        rig.state
            .paint_hidden_mirror_if_due(&mut rig.terminal, true)
            .unwrap();
        assert_eq!(rig.state.pane.paints, paints + 1);
    }
}

#[test]
fn unsized_hidden_pass_requests_nothing_but_releases_an_offer() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        let rig = &mut pair.panes[1];
        let size = rig.terminal.get_frame().area().as_size();
        rig.terminal = Terminal::new(PaneBackend::captured(0, 0)).unwrap();
        assert!(rig.terminal.backend().is_unsized());
        rig.state.pane.mirrored = None;
        let queue = rig.state.views.registry.mirrors.clone();
        let paints = rig.state.pane.paints;
        rig.state
            .paint_hidden_mirror_if_due(&mut rig.terminal, true)
            .unwrap();
        queue.dispatch(pair.clock.now());
        assert!(
            !rig.state.views.mirror_offer.load(Ordering::Acquire),
            "{mux:?}: an unsized hidden pass must not request an offer"
        );
        assert!(
            queue
                .take(&rig.state.pane.config.own_pane, pair.clock.now())
                .is_none()
        );
        queue.dispatch(pair.clock.now());
        assert!(rig.state.views.mirror_offer.load(Ordering::Acquire));
        rig.state
            .paint_hidden_mirror_if_due(&mut rig.terminal, true)
            .unwrap();
        queue.dispatch(pair.clock.now());
        assert!(!rig.state.views.mirror_offer.load(Ordering::Acquire));
        assert_eq!(rig.state.pane.paints, paints);
        rig.terminal = Terminal::new(PaneBackend::captured(size.width, size.height)).unwrap();
        rig.state
            .paint_hidden_mirror_if_due(&mut rig.terminal, true)
            .unwrap();
        queue.dispatch(pair.clock.now());
        assert!(rig.state.views.mirror_offer.load(Ordering::Acquire));
        rig.state
            .paint_hidden_mirror_if_due(&mut rig.terminal, true)
            .unwrap();
        assert_eq!(rig.state.pane.paints, paints + 1);
    }
}

#[test]
fn hidden_mirror_retries_after_the_jump_fence_releases() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        pair.panes[1].state.pane.focus_peers = Some(pair.plane.focus_peers(
            pair.panes[1].state.pane.config.instance_id.clone(),
            crate::diag::DiagSink::disabled(),
        ));
        let lease = pair
            .plane
            .focus_peers(SidebarInstanceId::new(), crate::diag::DiagSink::disabled())
            .arm(
                pair.panes[1].state.pane.config.own_pane.clone(),
                pair.clock.now(),
            );
        pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
            v.state.toggles.expanded_groups.clear();
        });
        repaint_source(&mut pair);
        pair.clock.advance(animation_frame(&pair.snapshot));
        assert!(!advance_wakeup(&mut pair.panes[1], Wakeup::Tick));
        lease.release();
        assert!(
            advance_wakeup(&mut pair.panes[1], Wakeup::Tick),
            "{mux:?}: refused mirror stays due"
        );
    }
}

fn settled_shared_hidden(mux: MuxName) -> Rig {
    settled_shared_hidden_with(mux, |_| {})
}

fn settled_shared_hidden_with(mux: MuxName, amend: impl FnOnce(&mut SidebarSnapshot)) -> Rig {
    let own = PaneId::from_parts(
        mux,
        if mux == MuxName::Tmux {
            "%501"
        } else {
            "sidebar_hidden"
        },
    );
    let working = PaneId::from_parts(
        mux,
        if mux == MuxName::Tmux {
            "%502"
        } else {
            "working_hidden"
        },
    );
    let mut rig = Rig::with_own_pane(own.clone());
    let mut snapshot = agent_snapshot(&rig.ws);
    snapshot.own_view = Some(SidebarOwnView {
        sibling_count: 1,
        working_pane_ids: vec![working.clone()],
        own_view_is_daemon: false,
    });
    Arc::make_mut(&mut Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)[0]
        .pane
        .as_mut()
        .unwrap()
        .pane_id = working;
    snapshot.viewed_panes.clear();
    snapshot.focused_pane = None;
    amend(&mut snapshot);
    rig.fold(snapshot, SnapshotSource::Produced);
    settle_width(&mut rig);
    rig.state.frame_timing();
    assert!(!rig.state.watched());
    assert!(rig.views.lock().peek(&own).is_none());
    rig
}

fn source_baseline_landing_probe(mux: MuxName, retain_baseline: bool) {
    let mut rig = settled_shared_hidden(mux);
    let target = rig
        .state
        .views
        .mirror()
        .own_view
        .as_ref()
        .unwrap()
        .working_pane_ids[0]
        .clone();
    let source_pane = PaneId::from_parts(
        mux,
        if mux == MuxName::Tmux {
            "%503"
        } else {
            "source"
        },
    );
    let source_work = PaneId::from_parts(
        mux,
        if mux == MuxName::Tmux {
            "%504"
        } else {
            "source_work"
        },
    );
    let published = rig.views.lock().fold.clone().unwrap();
    let mut panes = published.frame.as_ref().unwrap().to_pane_refs();
    for (id, command) in [(&source_pane, "rimz-sidebar"), (&source_work, "zsh")] {
        let mut entry = pane(id.raw(), "tab_source");
        entry.pane_id = id.clone();
        entry.command = Some(command.into());
        panes.push(entry);
    }
    let workspace = published
        .workspace
        .0
        .clone()
        .with_live_panes(panes.clone(), None);
    let frame = crate::sidebar::frame::assemble_frame(panes, 1, "rimz-test");
    let fold = WorkspaceFold {
        sampled_at: rig.state.pane.clock.now(),
        workspace: crate::sidebar::enrich::WorkspaceSnapshot(workspace),
        frame: Some(Arc::new(frame)),
    };
    let current = LoopState::project_fold(&fold, Some(&source_pane), None);
    assert_eq!(
        current.own_view.as_ref().unwrap().working_pane_ids,
        vec![source_work]
    );
    assert!(
        !current
            .own_view
            .as_ref()
            .unwrap()
            .working_pane_ids
            .contains(&target)
    );
    assert!(rig.state.owns_focus_target(&target));
    let now = rig.state.pane.clock.now();
    let source = {
        let mut views = rig.views.lock();
        let revision = views.revision;
        let (id, entry) = views.presentation(&source_pane, now, false);
        let mut context = ViewContext::new(current.clone(), now);
        let (fused, _) = context.fuse_pulled(
            current,
            EventStore::default(),
            Some(&crate::mux::focus_anchor::FocusPresentation::Fence),
            rig.state.pane.clock.now_ms(),
        );
        context.current = fused;
        assert!(context.overlay_baseline.is_some());
        if !retain_baseline {
            context.overlay_baseline = None;
        }
        entry.context = Some(context);
        entry.cursor.revision = revision;
        id
    };
    assert!(rig.state.pending_preview().is_none());
    let anchor = crate::mux::focus_anchor::FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target.clone(),
        origin: crate::mux::focus_anchor::FocusOrigin::User,
        repair_generation: None,
        input_at_ms: None,
        issued_at_ms: rig.state.pane.clock.now_ms(),
        applied_at_ms: None,
        state: crate::mux::focus_anchor::FocusIntentState::Requested,
        pre_action: Vec::new(),
        source_pane: None,
        placement: None,
        order: None,
    };
    let (mut push, ack) = focus_push(&mut rig, anchor);
    push.source_view = Some(source);
    let paints = rig.state.pane.paints;
    rig.state.on_focus_push(push, &mut rig.terminal).unwrap();
    let report = ack.try_recv();
    assert!(
        rig.state.owns_focus_target(&target) && rig.state.pane.paints > paints,
        "{mux:?} retained={retain_baseline}: destination must remain owner and paint, \
         report={report:?}, owns_after={}, paints_before={paints}, paints_after={}",
        rig.state.owns_focus_target(&target),
        rig.state.pane.paints,
    );
}

#[test]
fn tmux_source_baseline_absent_control() {
    source_baseline_landing_probe(MuxName::Tmux, false);
}

#[test]
fn zellij_source_baseline_absent_control() {
    source_baseline_landing_probe(MuxName::Zellij, false);
}

#[test]
fn tmux_source_baseline_retained_preserves_destination() {
    source_baseline_landing_probe(MuxName::Tmux, true);
}

#[test]
fn zellij_source_baseline_retained_preserves_destination() {
    source_baseline_landing_probe(MuxName::Zellij, true);
}

fn advance_wakeup(rig: &mut Rig, wakeup: Wakeup) -> bool {
    let registry = &rig.state.views.registry;
    registry.mirrors.dispatch(rig.state.pane.clock.now());
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    send.send(wakeup).unwrap();
    let painted = rig
        .state
        .advance(&mut WakeupInbox::new(receive), &mut rig.terminal)
        .unwrap()
        .0;
    rig.state
        .views
        .registry
        .mirrors
        .dispatch(rig.state.pane.clock.now());
    if !rig.state.views.mirror_offer.load(Ordering::Acquire) {
        return painted;
    }
    rig.state
        .advance(
            &mut super::scroll::queued([Wakeup::Tick]),
            &mut rig.terminal,
        )
        .unwrap()
        .0
        || painted
}

#[test]
fn stamped_birth_topology_waits_for_a_real_viewport() {
    let mut rig = zellij_width_rig(crate::utils::time::unix_now_ms());
    rig.terminal = Terminal::new(PaneBackend::captured(12, 24)).unwrap();
    let observed_at_ms = crate::utils::time::unix_now_ms() + 1;
    write_zellij_width_topology(&rig, 12, 50, observed_at_ms);
    let envelope = width_event(
        &rig,
        SidebarEvent::PaneOpened {
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_2"),
            command: None,
        },
        observed_at_ms,
    );

    rig.state.on_event(&mut rig.terminal, envelope);

    assert_eq!(rig.state.pane.width_control.max_legit_cols(), 72);
    assert!(width_nudge_triggers(&rig).is_empty());
    let pending_baseline = rig.state.pane.width_control.feedback_deadline().unwrap();

    write_zellij_width_topology(&rig, 12, 120, observed_at_ms + 1);
    let envelope = width_event(&rig, SidebarEvent::PanesChanged, observed_at_ms + 1);
    advance_wakeup(&mut rig, Wakeup::Event(envelope));

    assert_eq!(rig.state.pane.width_control.max_legit_cols(), 30);
    assert_eq!(
        width_nudge_triggers(&rig),
        vec![crate::diag::record::SidebarWidthControlTrigger::Structural],
    );
    assert!(rig.state.pane.width_control.feedback_deadline().unwrap() > pending_baseline);
}

#[test]
fn stamped_topology_event_proves_pending_width_before_the_next_wait() {
    let observed_at_ms = crate::utils::time::unix_now_ms();
    let mut rig = zellij_width_rig(observed_at_ms);
    let envelope = width_event(&rig, SidebarEvent::PanesChanged, observed_at_ms);
    let baseline_deadline = rig.state.pane.width_control.feedback_deadline().unwrap();

    advance_wakeup(&mut rig, Wakeup::Event(envelope));

    assert_eq!(rig.state.pane.width_control.max_legit_cols(), 50);
    assert_eq!(
        width_nudge_triggers(&rig),
        vec![crate::diag::record::SidebarWidthControlTrigger::Structural],
    );
    assert!(rig.state.pane.width_control.feedback_deadline().unwrap() > baseline_deadline);
}

#[test]
fn stamped_focus_event_pays_owed_roster_proof_and_ignores_unstamped_or_unowed() {
    let mut rig = zellij_width_rig(crate::utils::time::unix_now_ms());
    let t0 = crate::utils::time::unix_now_ms().saturating_add(10);
    rig.terminal = Terminal::new(PaneBackend::captured(50, 24)).unwrap();
    write_zellij_width_topology(&rig, 50, 200, t0);
    rig.state
        .pane
        .width_control
        .backstop(Some(50), Some(2), Some(t0), &rig.state.pane.diag);
    assert_eq!(rig.state.pane.width_control.max_legit_cols(), 50);
    assert!(width_nudge_triggers(&rig).is_empty());

    // Close publish omits rectangles: PaneClosed fails its proof and owes a
    // roster re-arm without stepping.
    let close_at_ms = t0 + 10;
    let empty_rect_topology = serde_json::from_value(serde_json::json!({
        "session_name": "rimz-test",
        "produced_at_ms": close_at_ms,
        "clients_withheld": true,
        "panes": [
            {"id": 1, "stable_tab_id": 0, "tab_position": 0, "tab_viewed": true,
             "title": "rimz-sidebar"},
            {"id": 2, "stable_tab_id": 0, "tab_position": 0, "tab_viewed": true,
             "title": "work"}
        ]
    }))
    .unwrap();
    crate::mux::zellij::pane_topology::write_pane_topology_cache(
        &rig.runtime,
        &empty_rect_topology,
    )
    .unwrap();
    let close_envelope = width_event(
        &rig,
        SidebarEvent::PaneClosed {
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_3"),
        },
        close_at_ms,
    );
    rig.state.on_event(&mut rig.terminal, close_envelope);
    assert!(width_nudge_triggers(&rig).is_empty());

    // Resize feedback arms drag classification while widened to 83 cols.
    rig.terminal = Terminal::new(PaneBackend::captured(83, 24)).unwrap();
    rig.state.pane.width_control.observe(
        83,
        crate::diag::record::SidebarWidthControlTrigger::ResizeFeedback,
        &rig.state.pane.diag,
    );
    assert!(width_nudge_triggers(&rig).is_empty());

    // Complete rectangles land, but an unstamped FocusChanged (such as tmux)
    // must never pay the owed roster proof.
    let refill_at_ms = close_at_ms + 100;
    write_zellij_width_topology(&rig, 83, 200, refill_at_ms);
    let unstamped_focus = SidebarEventEnvelope::new(
        rig.ws.clone(),
        Some("rimz-test".to_owned()),
        refill_at_ms + 5,
        SidebarEvent::FocusChanged {
            focused: vec![PaneId::from_parts(MuxName::Zellij, "terminal_2")],
            unfocused: Vec::new(),
        },
    );
    assert_eq!(unstamped_focus.panes_observed_at_ms, None);
    rig.state.on_event(&mut rig.terminal, unstamped_focus);
    assert!(
        width_nudge_triggers(&rig).is_empty(),
        "an unstamped FocusChanged must not pay an owed roster proof",
    );

    // A topology-stamped FocusChanged pays the debt and steps immediately.
    let stamped_focus = width_event(
        &rig,
        SidebarEvent::FocusChanged {
            focused: vec![PaneId::from_parts(MuxName::Zellij, "terminal_2")],
            unfocused: Vec::new(),
        },
        refill_at_ms,
    );
    rig.state.on_event(&mut rig.terminal, stamped_focus);
    assert_eq!(
        width_nudge_triggers(&rig),
        vec![crate::diag::record::SidebarWidthControlTrigger::Structural],
        "a topology-stamped FocusChanged must pay the owed roster proof at once",
    );

    // With nothing owed, a stamped FocusChanged leaves width control untouched
    // and preserves a pending drag classification.
    rig.state.pane.width_control.observe(
        50,
        crate::diag::record::SidebarWidthControlTrigger::ResizeFeedback,
        &rig.state.pane.diag,
    );
    rig.terminal = Terminal::new(PaneBackend::captured(83, 24)).unwrap();
    rig.state.pane.width_control.observe(
        83,
        crate::diag::record::SidebarWidthControlTrigger::ResizeFeedback,
        &rig.state.pane.diag,
    );
    let classification_deadline = rig.state.pane.width_control.feedback_deadline();
    assert!(classification_deadline.is_some());
    let later_ms = refill_at_ms + 100;
    write_zellij_width_topology(&rig, 83, 200, later_ms);
    let later_focus = width_event(
        &rig,
        SidebarEvent::FocusChanged {
            focused: vec![PaneId::from_parts(MuxName::Zellij, "terminal_2")],
            unfocused: Vec::new(),
        },
        later_ms,
    );
    rig.state.on_event(&mut rig.terminal, later_focus);
    assert_eq!(
        width_nudge_triggers(&rig).len(),
        1,
        "a stamped FocusChanged with nothing owed must not issue a step",
    );
    assert_eq!(
        rig.state.pane.width_control.feedback_deadline(),
        classification_deadline,
        "a stamped FocusChanged with nothing owed must preserve classification",
    );
}

#[cfg(unix)]
#[test]
fn tmux_unstamped_panes_changed_does_not_block_drag_adoption() {
    let mut rig = Rig::with_own_pane(PaneId::from_parts(MuxName::Tmux, "%1"));
    rig.terminal = Terminal::new(PaneBackend::captured(50, 24)).unwrap();
    rig.runtime.ensure_dirs().unwrap();
    rig.state.pane.diag = crate::diag::DiagSink::under(
        rig._dir.path().to_path_buf(),
        rig.ws.clone(),
        "rimz-test",
        None,
    );
    let (_shim, program) = crate::mux::zellij::tests::support::zellij_shim(
        r#"#!/bin/sh
case "$4" in
  list-panes) printf '%%1 @1 83 200 1\n' ;;
  display-message) printf '200\n' ;;
  *) exit 1 ;;
esac
"#,
    );
    let mut backend = crate::mux::tmux::TmuxBackend::with_socket("/test/socket");
    backend.program = Some(program);
    let mut controller = WidthController::new(
        rig.runtime.clone(),
        "rimz-test".to_owned(),
        Some(rig.state.pane.config.own_pane.clone()),
        MuxName::Tmux,
        crate::mux::SidebarWidth::default(),
    );
    controller.tmux_geometry = Arc::new(std::sync::Mutex::new(crate::mux::tmux::WidthMemo::new(
        backend,
    )));
    rig.state.pane.width_control = controller;

    let before_ms = crate::utils::time::unix_now_ms().saturating_sub(5_000);
    rig.state
        .pane
        .width_control
        .backstop(Some(50), Some(1), Some(before_ms), &rig.state.pane.diag);
    assert_eq!(rig.state.pane.width_control.max_legit_cols(), 50);
    // Ensure the drag timestamp is strictly later than the pre-resize sibling baseline.
    std::thread::sleep(Duration::from_millis(2));

    // Drag to 83 cols, then receive an unstamped tmux PanesChanged (e.g.
    // IncompleteLayout from a floating pane in the window).
    rig.terminal = Terminal::new(PaneBackend::captured(83, 24)).unwrap();
    rig.state.pane.width_control.observe(
        83,
        crate::diag::record::SidebarWidthControlTrigger::ResizeFeedback,
        &rig.state.pane.diag,
    );
    let unstamped_panes_changed = SidebarEventEnvelope::new(
        rig.ws.clone(),
        Some("rimz-test".to_owned()),
        crate::utils::time::unix_now_ms(),
        SidebarEvent::PanesChanged,
    );
    assert_eq!(unstamped_panes_changed.panes_observed_at_ms, None);
    rig.state
        .on_event(&mut rig.terminal, unstamped_panes_changed);

    let resize_at_ms = rig
        .state
        .pane
        .width_control
        .backdate_classification(Duration::from_secs(3))
        .expect("drag classification remains armed");
    rig.state.pane.width_control.backstop(
        Some(83),
        Some(1),
        Some(resize_at_ms.saturating_add(2_000)),
        &rig.state.pane.diag,
    );

    assert_eq!(
        crate::mux::width_target::pinned(&rig.runtime),
        Some(crate::mux::WidthPermille::from_cols(
            std::num::NonZeroU16::new(83).unwrap(),
            std::num::NonZeroU16::new(200).unwrap(),
        )),
    );
    assert_eq!(rig.state.pane.width_control.max_legit_cols(), 83);
    assert!(width_nudge_triggers(&rig).is_empty());
}

#[test]
fn width_backstop_dispatches_topology_verification_pull_once_after_guard() {
    let mut rig = zellij_width_rig(crate::utils::time::unix_now_ms());
    let topo_ms = crate::utils::time::unix_now_ms().saturating_add(10);
    let t0 = topo_ms.saturating_sub(5_000);
    rig.terminal = Terminal::new(PaneBackend::captured(50, 24)).unwrap();
    write_zellij_width_topology(&rig, 50, 200, topo_ms);
    let mut snap = snapshot(&rig.ws);
    snap.own_view = Some(crate::store::snapshot::SidebarOwnView {
        sibling_count: 1,
        working_pane_ids: vec![PaneId::from_parts(MuxName::Zellij, "terminal_2")],
        own_view_is_daemon: false,
    });
    snap.panes_observed_at_ms = Some(t0);
    rig.view().ctx().current = snap;
    rig.state.run_width_control_backstop(&mut rig.terminal);
    assert_eq!(rig.state.pane.width_control.max_legit_cols(), 50);
    std::thread::sleep(Duration::from_millis(2));

    // Drag to 83 cols and backdate past STRUCTURAL_GUARD_MS (2s).
    rig.terminal = Terminal::new(PaneBackend::captured(83, 24)).unwrap();
    rig.state.pane.width_control.observe(
        83,
        crate::diag::record::SidebarWidthControlTrigger::ResizeFeedback,
        &rig.state.pane.diag,
    );
    let resize_at_ms = rig
        .state
        .pane
        .width_control
        .backdate_classification(Duration::from_secs(2))
        .expect("drag classification armed");
    let expected_floor = resize_at_ms.saturating_add(2_000);

    // Mark fetch handle as already awaiting an in-flight cycle so we prove
    // run_width_control_backstop uses `request`, not `request_if_idle`.
    rig.state.pane.fetch.request(FetchRequest::default());
    while rig.requests.try_recv().is_ok() {}

    rig.state.run_width_control_backstop(&mut rig.terminal);
    let sent = rig
        .requests
        .try_recv()
        .expect("backstop must dispatch a topology-floored verification pull");
    assert_eq!(
        sent.mode(),
        crate::sidebar_pane::app::fetch::FetchMode::FreshPanes
    );
    assert!(!sent.floors_panes());
    assert_eq!(sent.topology_floor(), Some(expected_floor));
    assert!(!sent.floors_roots());

    // A second due backstop before the pull answers sends no duplicate pull.
    let _ = rig
        .state
        .pane
        .width_control
        .backdate_classification(Duration::from_secs(1));
    rig.state.run_width_control_backstop(&mut rig.terminal);
    assert!(
        rig.requests.try_recv().is_err(),
        "backstop must not send a second pull for the same resize",
    );
}

#[test]
fn hidden_tab_with_pending_drag_classification_drains_pull_answer_and_pins() {
    let mut rig = zellij_width_rig(crate::utils::time::unix_now_ms());
    let topo_ms = crate::utils::time::unix_now_ms().saturating_add(10);
    let t0 = topo_ms.saturating_sub(5_000);
    rig.terminal = Terminal::new(PaneBackend::captured(50, 24)).unwrap();
    write_zellij_width_topology(&rig, 50, 200, topo_ms);

    let socket_path = rig.runtime.sock_dir.join("host.1.wake.sock");
    let socket = crate::sidebar_pane::host::bind_wake_socket(&socket_path).unwrap();
    socket.set_nonblocking(true).unwrap();

    let own_pane = rig.state.pane.config.own_pane.clone();
    let work_pane = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let own_view = SidebarOwnView {
        sibling_count: 1,
        working_pane_ids: vec![work_pane.clone()],
        own_view_is_daemon: false,
    };

    // Establish watched baseline before the drag.
    let mut initial = snapshot(&rig.ws);
    initial.own_view = Some(own_view.clone());
    initial.viewed_panes = vec![work_pane.clone()];
    initial.panes_observed_at_ms = Some(t0);
    rig.lazy_fold(initial.clone(), SnapshotSource::Produced);
    advance_wakeup(&mut rig, Wakeup::Tick);
    assert!(rig.state.watched());
    assert_eq!(rig.state.pane.width_control.max_legit_cols(), 50);
    assert_eq!(crate::mux::width_target::pinned(&rig.runtime), None);
    let mut payload = [0_u8; 1024];
    while socket.recv(&mut payload).is_ok() {}
    std::thread::sleep(Duration::from_millis(2));

    // User drags this tab's sidebar to 83 cols, then switches to another tab
    // within the structural guard window.
    rig.terminal = Terminal::new(PaneBackend::captured(83, 24)).unwrap();
    rig.state.on_resize(&mut rig.terminal, Some(83)).unwrap();
    let away = SidebarEventEnvelope::new(
        rig.ws.clone(),
        Some("rimz-test".to_owned()),
        crate::utils::time::unix_now_ms(),
        SidebarEvent::FocusChanged {
            focused: vec![PaneId::from_parts(MuxName::Zellij, "terminal_99")],
            unfocused: vec![own_pane.clone()],
        },
    );
    advance_wakeup(&mut rig, Wakeup::Event(away));

    let mut hidden_snap = initial.clone();
    hidden_snap.viewed_panes.clear();
    hidden_snap.focused_pane = None;
    rig.send(rig.lazy_update(hidden_snap.clone(), SnapshotSource::Produced));
    advance_wakeup(&mut rig, Wakeup::Snapshot);
    assert!(
        !rig.state.watched(),
        "tab must be hidden after switching away"
    );
    assert!(
        rig.views.lock().peek(&own_pane).is_none(),
        "hidden tab must unpaint its shared view",
    );

    // Guard elapses while hidden: backstop dispatches the verification pull.
    let resize_at_ms = rig
        .state
        .pane
        .width_control
        .backdate_classification(Duration::from_secs(2))
        .expect("drag classification remains armed while hidden");
    let expected_floor = resize_at_ms.saturating_add(2_000);
    while rig.requests.try_recv().is_ok() {}
    advance_wakeup(&mut rig, Wakeup::Tick);
    let sent = rig
        .requests
        .try_recv()
        .expect("hidden tab must dispatch topology verification pull");
    assert_eq!(sent.topology_floor(), Some(expected_floor));

    // The answering snapshot arrives with the same own_view (only the pane
    // observation stamp moved). The hidden tab must drain it, pin the dragged
    // width, and broadcast WidthTargetChanged so the visible tab follows.
    write_zellij_width_topology(&rig, 83, 200, expected_floor);
    let mut answer = hidden_snap.clone();
    answer.panes_observed_at_ms = Some(expected_floor);
    rig.send(rig.lazy_update(answer, SnapshotSource::Produced));
    advance_wakeup(&mut rig, Wakeup::Snapshot);

    assert_eq!(
        rig.state.views.mirror().panes_observed_at_ms,
        Some(expected_floor),
        "hidden tab must drain the answering snapshot while classification is pending",
    );
    assert_eq!(
        crate::mux::width_target::pinned(&rig.runtime),
        Some(crate::mux::WidthPermille::from_cols(
            std::num::NonZeroU16::new(83).unwrap(),
            std::num::NonZeroU16::new(200).unwrap(),
        )),
        "hidden tab must pin the dragged width once the pull answers",
    );
    let received = socket
        .recv(&mut payload)
        .expect("pin must broadcast WidthTargetChanged to other tabs");
    let envelope: SidebarEventEnvelope = serde_json::from_slice(&payload[..received]).unwrap();
    assert_eq!(envelope.event, SidebarEvent::WidthTargetChanged);

    // Once classification clears, ordinary hidden deferral resumes.
    let projections_after_pin = rig.state.pane.projections;
    let mut later = hidden_snap;
    later.display_name = "deferred after pin".into();
    later.panes_observed_at_ms = Some(expected_floor.saturating_add(1_000));
    rig.send(rig.lazy_update(later, SnapshotSource::Produced));
    advance_wakeup(&mut rig, Wakeup::Snapshot);
    assert_eq!(
        rig.state.pane.projections, projections_after_pin,
        "hidden deferral must resume once drag classification settles",
    );
}

#[test]
fn withheld_structural_event_uses_the_hosts_last_client_sample() {
    use crate::mux::zellij::pane_topology;
    let observed_at_ms = crate::utils::time::unix_now_ms();
    let mut rig = zellij_width_rig(observed_at_ms);
    let mut cache = pane_topology::read_pane_topology_cache(&rig.runtime, "rimz-test").unwrap();
    cache.clients = serde_json::from_value(
        serde_json::json!({"views": [{"client_id": 1, "pane_id": {"kind": "terminal", "id": 2}}]}),
    )
    .unwrap();
    for pane in &mut cache.panes {
        pane.stable_tab_id = Some(10);
    }
    pane_topology::write_pane_topology_cache(&rig.runtime, &cache).unwrap();
    rig.state.pane.width_control.reload_target(
        &crate::config::ThemeConfig::default(),
        None,
        &rig.state.pane.diag,
    );
    cache.clients = None;
    cache.clients_withheld = true;
    cache.produced_at_ms += 1;
    for pane in &mut cache.panes {
        pane.tab_viewed = false;
    }
    pane_topology::write_pane_topology_cache(&rig.runtime, &cache).unwrap();
    let envelope = width_event(
        &rig,
        SidebarEvent::PaneClosed {
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_99"),
        },
        cache.produced_at_ms,
    );
    advance_wakeup(&mut rig, Wakeup::Event(envelope));
    assert_eq!(rig.state.pane.width_control.max_legit_cols(), 50);
    assert_eq!(
        width_nudge_triggers(&rig),
        vec![crate::diag::record::SidebarWidthControlTrigger::Structural]
    );
}

#[test]
fn hidden_equal_width_tab_converges_on_the_room_width_event() {
    use crate::mux::zellij::pane_topology;
    let observed_at_ms = crate::utils::time::unix_now_ms();
    let mut rig = zellij_width_rig(observed_at_ms);
    rig.hide();
    let mut cache = pane_topology::read_pane_topology_cache(&rig.runtime, "rimz-test").unwrap();
    for pane in &mut cache.panes {
        pane.stable_tab_id = Some(10);
        pane.tab_viewed = false;
    }
    let mut visible = cache.panes.clone();
    for pane in &mut visible {
        pane.id += 10;
        pane.stable_tab_id = Some(20);
        pane.tab_position = 1;
    }
    cache.panes.extend(visible);
    cache.clients = serde_json::from_value(
        serde_json::json!({"views": [{"client_id": 1, "pane_id": {"kind": "terminal", "id": 12}}]}),
    )
    .unwrap();
    pane_topology::write_pane_topology_cache(&rig.runtime, &cache).unwrap();
    crate::mux::width_target::pin(
        &rig.runtime,
        crate::mux::SidebarWidth::default(),
        std::num::NonZeroU16::new(60).unwrap(),
        std::num::NonZeroU16::new(200).unwrap(),
    )
    .unwrap();
    let envelope = width_event(&rig, SidebarEvent::WidthTargetChanged, observed_at_ms);
    advance_wakeup(&mut rig, Wakeup::Event(envelope));
    assert!(!rig.state.watched());
    assert_eq!(rig.state.pane.width_control.max_legit_cols(), 60);
    assert_eq!(
        width_nudge_triggers(&rig),
        vec![crate::diag::record::SidebarWidthControlTrigger::Retarget]
    );
}

#[test]
fn settled_hidden_advances_take_no_views_lock_on_both_backends() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        for cause in 0..4 {
            let mut rig = settled_shared_hidden(mux);
            let wakeup = match cause {
                0 => Wakeup::Tick,
                1 => {
                    let mut snapshot = rig.state.views.mirror().clone();
                    snapshot.display_name = "unread publication".into();
                    rig.send(FetchUpdate::Snapshot {
                        snapshot: Box::new(snapshot),
                        phase: FetchPhase::Final,
                        source: SnapshotSource::Produced,
                    });
                    Wakeup::Snapshot
                }
                _ => {
                    let event = if cause == 2 {
                        SidebarEvent::FocusChanged {
                            focused: vec![PaneId::from_parts(
                                mux,
                                if mux == MuxName::Tmux {
                                    "%504"
                                } else {
                                    "unrelated"
                                },
                            )],
                            unfocused: vec![],
                        }
                    } else {
                        SidebarEvent::PanesChanged
                    };
                    let envelope = SidebarEventEnvelope::new(
                        rig.ws.clone(),
                        None,
                        rig.state.pane.clock.now_ms(),
                        event,
                    );
                    rig.record_event(&envelope);
                    Wakeup::Event(envelope)
                }
            };
            let counts = host_pass::thread_counters();
            counts.reset();
            assert!(!advance_wakeup(&mut rig, wakeup));
            assert_eq!(counts.get(Counter::ViewsLock), 0, "{mux:?}, cause {cause}");
            assert!(
                counts.get(Counter::ViewsRecord) <= 1,
                "one load per new generation"
            );
        }
    }
}

#[test]
fn a_record_installed_ahead_of_its_generation_loads_once() {
    let mut rig = settled_shared_hidden(MuxName::Zellij);
    let mut snapshot = rig.state.views.mirror().clone();
    snapshot.display_name = "unread publication".into();
    rig.send(FetchUpdate::Snapshot {
        snapshot: Box::new(snapshot),
        phase: FetchPhase::Final,
        source: SnapshotSource::Produced,
    });
    rig.views.install_ahead_of_generation();
    let counts = host_pass::thread_counters();
    counts.reset();
    assert!(!advance_wakeup(&mut rig, Wakeup::Snapshot));
    assert_eq!(counts.get(Counter::ViewsLock), 0);
    assert_eq!(
        counts.get(Counter::ViewsRecord),
        1,
        "one load per new generation"
    );
}

#[test]
fn settled_hidden_failure_applies_on_scratch_without_a_views_lock() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let mut rig = settled_shared_hidden(mux);
        rig.state.on_snapshot();
        assert_eq!(
            rig.state.pane.fetch.deferred_revision(),
            Some(rig.views.read().revision),
            "{mux:?}"
        );
        rig.send(FetchUpdate::Failed {
            error: "offline".into(),
        });
        let counts = host_pass::thread_counters();
        counts.reset();
        advance_wakeup(&mut rig, Wakeup::Snapshot);
        assert_eq!(
            rig.state.inspect_view(|_, view| view.health.failure_streak),
            1
        );
        assert_eq!(counts.get(Counter::ViewsLock), 0);
        assert_eq!(rig.state.pane.fetch.deferred_revision(), None, "{mux:?}");
    }
}

#[test]
fn settled_hidden_reveals_paint_in_the_deciding_pass_on_both_backends() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        for cause in 0..4 {
            let mut rig = settled_shared_hidden(mux);
            rig.state.on_snapshot();
            assert_eq!(
                rig.state.pane.fetch.deferred_revision(),
                Some(rig.views.read().revision),
                "{mux:?}, cause {cause}"
            );
            let own = rig.state.pane.config.own_pane.clone();
            let record = rig.views.read();
            assert!(!record.mapped(&own) && !record.resolved(&own));
            let working = rig
                .state
                .views
                .mirror()
                .own_view
                .as_ref()
                .unwrap()
                .working_pane_ids[0]
                .clone();
            let wakeup = match cause {
                0 | 1 => {
                    let mut snapshot = rig.state.views.mirror().clone();
                    if cause == 0 {
                        snapshot.viewed_panes = vec![working];
                    }
                    let mut fold =
                        super::super::super::fixtures::fold(snapshot, Some(&own), Vec::new());
                    if cause == 1 {
                        let frame = Arc::make_mut(fold.frame.as_mut().unwrap());
                        frame.client_view_fresh = true;
                        frame.client_views = vec![crate::pane::ClientPaneView {
                            client_id: match mux {
                                MuxName::Zellij => crate::ids::MuxClientId::Zellij(1),
                                MuxName::Tmux => crate::ids::MuxClientId::Tmux("client".into()),
                            },
                            pane_id: own.clone(),
                        }];
                    }
                    rig.send(FetchUpdate::Fold {
                        fold: Arc::new(fold),
                        phase: FetchPhase::Final,
                        source: SnapshotSource::Produced,
                    });
                    Wakeup::Snapshot
                }
                2 => Wakeup::Event(SidebarEventEnvelope::new(
                    rig.ws.clone(),
                    None,
                    rig.state.pane.clock.now_ms(),
                    SidebarEvent::FocusChanged {
                        focused: vec![working],
                        unfocused: vec![],
                    },
                )),
                _ => Wakeup::Key(KeyAction::Help),
            };
            let counts = host_pass::thread_counters();
            counts.reset();
            assert!(advance_wakeup(&mut rig, wakeup), "{mux:?}, cause {cause}");
            assert!(counts.get(Counter::ViewsLock) > 0);
            assert_eq!(
                rig.state.pane.fetch.deferred_revision(),
                None,
                "{mux:?}, cause {cause}"
            );
        }
    }
}

#[test]
fn hidden_optimism_keeps_the_locked_path_on_both_backends() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let mut rig = settled_shared_hidden(mux);
        rig.state.on_snapshot();
        assert_eq!(
            rig.state.pane.fetch.deferred_revision(),
            Some(rig.views.read().revision),
            "{mux:?}"
        );
        rig.state.pane.optimistic_watch_until =
            Some(rig.state.pane.clock.now() + Duration::from_secs(1));
        let counts = host_pass::thread_counters();
        counts.reset();
        rig.state.frame_timing();
        assert!(counts.get(Counter::ViewsLock) > 0);
        rig.state.on_snapshot();
        assert_eq!(rig.state.pane.fetch.deferred_revision(), None, "{mux:?}");
    }
}

#[test]
fn settled_hidden_focus_push_lands_and_paints_on_both_backends() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let mut rig = settled_shared_hidden(mux);
        let target = rig
            .state
            .views
            .mirror()
            .own_view
            .as_ref()
            .unwrap()
            .working_pane_ids[0]
            .clone();
        let source = rig
            .views
            .lock()
            .presentation(
                &PaneId::from_parts(
                    mux,
                    if mux == MuxName::Tmux {
                        "%503"
                    } else {
                        "source"
                    },
                ),
                rig.state.pane.clock.now(),
                false,
            )
            .0;
        let anchor = crate::mux::focus_anchor::FocusAnchor {
            nonce: crate::ids::FocusNonce::new(),
            session_name: "rimz-test".into(),
            pane_id: target,
            origin: crate::mux::focus_anchor::FocusOrigin::User,
            repair_generation: None,
            input_at_ms: None,
            issued_at_ms: rig.state.pane.clock.now_ms(),
            applied_at_ms: None,
            state: crate::mux::focus_anchor::FocusIntentState::Requested,
            pre_action: Vec::new(),
            source_pane: None,
            placement: None,
            order: None,
        };
        let nonce = anchor.nonce;
        let (mut push, _ack) = focus_push(&mut rig, anchor);
        push.source_view = Some(source);
        let paints = rig.state.pane.paints;
        rig.state.on_focus_push(push, &mut rig.terminal).unwrap();
        assert!(rig.state.pane.paints > paints);
        assert!(
            rig.views
                .lock()
                .peek(&rig.state.pane.config.own_pane)
                .is_some()
        );
        assert_eq!(
            rig.state.inspect_view(|_, view| view.live_focus_source),
            Some(nonce)
        );
    }
}

#[test]
fn a_jump_takes_a_slot_inline_and_an_abandoned_jump_returns_it() {
    let mut rig = settled_shared_hidden_with(MuxName::Tmux, amend_for_pixel_meters);
    rig.state.pane.clock = LoopClock::play(rig.state.pane.clock.timestamp());
    rig.state.pane.paint = FramePainter::new(SLOT_CAPS, true, rig.runtime.clone());
    let output = FrameOutput::default();
    rig.terminal.backend_mut().play_output(output.clone());
    let target = rig
        .state
        .views
        .mirror()
        .own_view
        .as_ref()
        .unwrap()
        .working_pane_ids[0]
        .clone();
    let anchor = crate::mux::focus_anchor::FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target,
        origin: crate::mux::focus_anchor::FocusOrigin::User,
        repair_generation: None,
        input_at_ms: None,
        issued_at_ms: rig.state.pane.clock.now_ms(),
        applied_at_ms: None,
        state: crate::mux::focus_anchor::FocusIntentState::Requested,
        pre_action: Vec::new(),
        source_pane: None,
        placement: None,
        order: None,
    };
    let (push, _ack) = focus_push(&mut rig, anchor);
    let paints = rig.state.pane.paints;
    rig.state.on_focus_push(push, &mut rig.terminal).unwrap();
    assert!(rig.state.pane.paints > paints, "the jump paints inline");
    let text =
        String::from_utf8_lossy(&std::mem::take(&mut *output.0.lock().unwrap())).into_owned();
    assert!(
        text.contains("a=d,d=I,i=5373952,") && text.matches("a=d,d=I").count() >= 512,
        "the jump's inline paint sweeps its new slot"
    );
    assert!(text.contains("a=t"), "the jump's inline paint transmits");
    assert_eq!(first_free_slot(&rig), Some(0x520200));

    // The switch never happens: once optimism and the landing lapse, a later tick
    // returns the slot.
    rig.state
        .pane
        .clock
        .advance(crate::sidebar_pane::app::timing::FOCUS_RESUME_WATCH_WINDOW);
    for _ in 0..3 {
        advance_wakeup(&mut rig, Wakeup::Tick);
    }
    assert!(!rig.state.watched());
    assert!(!rig.state.pane.paint.holds_slot());
    assert_eq!(first_free_slot(&rig), Some(0x520000));
    let bytes = output.0.lock().unwrap();
    assert!(!bytes.windows(3).any(|bytes| bytes == b"\x1b_G"));
}

fn jump_anchor(rig: &Rig, target: PaneId) -> crate::mux::focus_anchor::FocusAnchor {
    crate::mux::focus_anchor::FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: target,
        origin: crate::mux::focus_anchor::FocusOrigin::User,
        repair_generation: None,
        input_at_ms: None,
        issued_at_ms: rig.state.pane.clock.now_ms(),
        applied_at_ms: None,
        state: crate::mux::focus_anchor::FocusIntentState::Requested,
        pre_action: Vec::new(),
        source_pane: None,
        placement: None,
        order: None,
    }
}

/// Hidden pixel-capable panes on one host and one slot pool, each settled on
/// the room's mirror and writing into its own output.
fn hidden_pixel_room(hidden: usize) -> (super::scroll::SharedPanes, Vec<FrameOutput>) {
    let mut room = mirror_pair(MuxName::Tmux);
    amend_for_pixel_meters(&mut room.snapshot);
    room.add_hidden(hidden);
    repaint_source(&mut room);
    let pool = room.panes[0].runtime.clone();
    let mut outputs = Vec::new();
    for rig in &mut room.panes[1..] {
        rig.state.pane.paint = FramePainter::new(SLOT_CAPS, true, pool.clone());
        let output = FrameOutput::default();
        rig.terminal.backend_mut().play_output(output.clone());
        outputs.push(output);
    }
    for index in 1..room.panes.len() {
        room.clock.advance(animation_frame(&room.snapshot));
        advance_wakeup(&mut room.panes[index], Wakeup::Snapshot);
    }
    assert_eq!(first_free_slot(&room.panes[0]), Some(0x520000));
    (room, outputs)
}

/// Pushes one jump from an unsubscribed source through `room`'s host and hands each pane
/// whatever the host offered it, returning the indices of the panes that took a push.
fn push_jump(
    room: &mut super::scroll::SharedPanes,
    target: &PaneId,
) -> (FocusPeers, Receiver<PushPeer>, Vec<usize>) {
    let clicked = room.clock.now();
    let anchor = jump_anchor(&room.panes[0], target.clone());
    let source = room
        .plane
        .focus_peers(SidebarInstanceId::new(), crate::diag::DiagSink::disabled())
        .arm(target.clone(), clicked);
    let (_, _, _, ack, _) = source.push(&anchor, clicked, || clicked).unwrap();
    let mut received = Vec::new();
    for (index, rig) in room.panes.iter_mut().enumerate() {
        let peers = room.plane.focus_peers(
            rig.state.pane.config.instance_id.clone(),
            crate::diag::DiagSink::disabled(),
        );
        let push = peers.take_push();
        rig.state.pane.focus_peers = Some(peers);
        if let Some(push) = push {
            rig.state.on_focus_push(push, &mut rig.terminal).unwrap();
            received.push(index);
        }
    }
    (source, ack, received)
}

/// Each listed pane's (watched, holds slot, graphics escapes) where any is set.
fn image_leaks(
    room: &super::scroll::SharedPanes,
    outputs: &[FrameOutput],
    skip: Option<usize>,
) -> Vec<(usize, bool, bool, usize)> {
    room.panes[1..]
        .iter()
        .zip(outputs)
        .enumerate()
        .map(|(index, (rig, output))| {
            (
                index + 1,
                rig.state.watched(),
                rig.state.pane.paint.holds_slot(),
                graphics_escapes(output),
            )
        })
        .filter(|(index, ..)| Some(*index) != skip)
        .filter(|(_, watched, slot, graphics)| (*watched, *slot, *graphics) != (false, false, 0))
        .collect()
}

#[test]
fn a_jump_to_a_new_pane_reaches_only_its_tabs_hidden_peer() {
    const DESTINATION: usize = 5;
    let (mut room, outputs) = hidden_pixel_room(12);
    for output in &outputs {
        output.0.lock().unwrap().clear();
    }
    // An agent created since the hidden peers last projected: the host's fold carries its
    // card and lists its pane in one peer's tab, and every peer's mirror still lacks it.
    let target = PaneId::from_parts(MuxName::Tmux, "%777");
    let rows = Arc::make_mut(&mut Arc::make_mut(&mut room.snapshot.worktree_groups)[0].rows);
    let mut card = rows[0].clone();
    card.id = "agent-new".into();
    card.name = "new-agent".into();
    card.pane.as_mut().unwrap().pane_id = target.clone();
    rows.push(card);
    room.snapshot.pane_session_name = Some("rimz-test".into());
    room.sample_with(&[(1, 0)], |frame| {
        let pane = frame
            .tabs
            .iter_mut()
            .find_map(|tab| {
                let index = tab.panes.iter().position(|pane| pane.pane_id == target)?;
                Some(tab.panes.remove(index))
            })
            .unwrap();
        frame
            .tabs
            .iter_mut()
            .find(|tab| tab.view_id.as_str() == format!("tab_{DESTINATION}"))
            .unwrap()
            .panes
            .push(pane);
    });
    // The click follows the sample.
    room.clock.advance(Duration::from_millis(10));
    for rig in &room.panes {
        let mirror = rig.state.views.mirror();
        assert!(mirror.row_owning_pane(&target).is_none());
        assert!(
            mirror
                .own_view
                .as_ref()
                .is_none_or(|view| !view.working_pane_ids.contains(&target))
        );
    }
    let before: Vec<_> = room
        .panes
        .iter()
        .map(|rig| {
            (
                rig.state.pane.projections,
                rig.state.pane.optimistic_watch_until,
            )
        })
        .collect();
    let counts = host_pass::thread_counters();
    counts.reset();
    let (_source, ack, received) = push_jump(&mut room, &target);
    assert_eq!(
        received,
        [DESTINATION],
        "only the target tab's sidebar is pushed"
    );
    let reports: Vec<_> = ack.try_iter().collect();
    assert_eq!(reports.len(), 1, "the destination paints the jump");
    assert_eq!(
        reports[0].instance_id,
        room.panes[DESTINATION].state.pane.config.instance_id
    );
    assert_eq!(reports[0].verdict, Some(PushVerdict::Painted));
    let destination = &room.panes[DESTINATION];
    assert!(destination.state.pane.projections > before[DESTINATION].0);
    assert!(destination.state.pane.paint.holds_slot());
    let own = &destination.state.pane.config.own_pane;
    assert!(
        destination
            .state
            .pane
            .focus_peers
            .as_ref()
            .unwrap()
            .lands_on(own, room.clock.now())
    );
    assert_eq!(
        counts.get(Counter::PixelSlotTake),
        1,
        "the destination's one slot"
    );
    for (index, rig) in room.panes.iter().enumerate().skip(1) {
        if index == DESTINATION {
            continue;
        }
        assert_eq!(
            (
                rig.state.pane.projections,
                rig.state.pane.optimistic_watch_until
            ),
            before[index],
            "pane {index} projects nothing and keeps its watch mark"
        );
        assert!(
            !room.plane.record_binding(&rig.state.pane.config.own_pane).0,
            "pane {index} is not mapped"
        );
    }
    assert_eq!(
        image_leaks(&room, &outputs, Some(DESTINATION)),
        Vec::new(),
        "(pane, watched, holds slot, graphics escapes) of each non-destination that leaked"
    );
}

#[test]
fn a_jump_to_a_pane_no_tab_lists_gives_no_hidden_peer_a_slot_or_graphics() {
    let (mut room, outputs) = hidden_pixel_room(12);
    for output in &outputs {
        output.0.lock().unwrap().clear();
    }
    let target = PaneId::from_parts(MuxName::Tmux, "%999");
    let counts = host_pass::thread_counters();
    counts.reset();
    let (_source, ack, received) = push_jump(&mut room, &target);
    assert_eq!(
        received,
        Vec::<usize>::new(),
        "nobody owns a target no tab lists"
    );
    assert_eq!(ack.try_iter().count(), 0);
    for _ in 0..6 {
        room.clock.advance(Duration::from_millis(400));
        for rig in &mut room.panes[1..] {
            advance_wakeup(rig, Wakeup::Tick);
        }
    }
    assert_eq!(
        image_leaks(&room, &outputs, None),
        Vec::new(),
        "(pane, watched, holds slot, graphics escapes) of each non-destination that leaked"
    );
    assert_eq!(
        (
            counts.get(Counter::PixelSlotTake),
            counts.get(Counter::GraphicsBytes)
        ),
        (0, 0),
        "(slot takes, graphics bytes) across the room after the push"
    );
    assert_eq!(first_free_slot(&room.panes[0]), Some(0x520000));
}

fn graphics_escapes(output: &FrameOutput) -> usize {
    output
        .0
        .lock()
        .unwrap()
        .windows(3)
        .filter(|bytes| *bytes == b"\x1b_G")
        .count()
}

#[test]
fn optimism_never_earns_a_slot_or_graphics() {
    for path in ["focus overlay", "input", "intent or resize mark"] {
        let (mut room, outputs) = hidden_pixel_room(3);
        for output in &outputs {
            output.0.lock().unwrap().clear();
        }
        for rig in &mut room.panes[1..] {
            let own = rig.state.pane.config.own_pane.clone();
            match path {
                "focus overlay" => rig.event(SidebarEvent::FocusChanged {
                    focused: vec![own],
                    unfocused: Vec::new(),
                }),
                "input" => rig
                    .state
                    .on_input(Wakeup::Scroll { down: true }, &mut rig.terminal)
                    .unwrap(),
                _ => {
                    rig.state.pane.optimistic_watch_until =
                        Some(rig.state.pane.clock.now() + FOCUS_RESUME_WATCH_WINDOW);
                    rig.state.pane.dirty = true;
                }
            }
        }
        let paints: Vec<_> = room.panes[1..]
            .iter()
            .map(|rig| rig.state.pane.paints)
            .collect();
        for _ in 0..3 {
            room.clock.advance(animation_frame(&room.snapshot));
            for rig in &mut room.panes[1..] {
                rig.state.pane.dirty = true;
                advance_wakeup(rig, Wakeup::Tick);
            }
        }
        for ((rig, output), paints) in room.panes[1..].iter().zip(&outputs).zip(paints) {
            let own = &rig.state.pane.config.own_pane;
            assert!(
                rig.state.watched(),
                "{path} {own}: optimism keeps it watched"
            );
            assert!(rig.state.pane.paints > paints, "{path} {own}: it paints");
            assert!(!rig.state.pane.paint.holds_slot(), "{path} {own}: no slot");
            assert_eq!(graphics_escapes(output), 0, "{path} {own}: no graphics");
        }
        assert_eq!(first_free_slot(&room.panes[0]), Some(0x520000), "{path}");
    }
}

#[test]
fn a_pane_sampled_off_screen_paints_its_next_frame_without_images_and_frees_its_slot() {
    let (mut pair, output) = arrived_pixel_pair(SLOT_CAPS);
    assert!(pair.panes[1].state.pane.paint.holds_slot());
    pair.sample(&[(1, 0)]);
    let rig = &mut pair.panes[1];
    let paints = rig.state.pane.paints;
    rig.state
        .on_input(Wakeup::Scroll { down: true }, &mut rig.terminal)
        .unwrap();
    assert!(
        rig.state.watched(),
        "input keeps the departed pane painting"
    );
    assert!(
        rig.state.pane.paints > paints,
        "the input paints a routed frame"
    );
    let bytes = std::mem::take(&mut *output.0.lock().unwrap());
    assert!(!bytes.windows(3).any(|bytes| bytes == b"\x1b_G"));
    assert!(!String::from_utf8_lossy(&bytes).contains('\u{10eeee}'));
    assert!(!rig.state.pane.paint.holds_slot());
    assert_eq!(first_free_slot(&pair.panes[1]), Some(0x520000));
}

#[test]
fn a_pane_no_sample_places_on_screen_paints_cells_until_one_does() {
    let mut pair = mirror_pair(MuxName::Tmux);
    amend_for_pixel_meters(&mut pair.snapshot);
    let rig = &mut pair.panes[1];
    rig.state.pane.paint = FramePainter::new(SLOT_CAPS, true, rig.runtime.clone());
    let output = FrameOutput::default();
    rig.terminal.backend_mut().play_output(output.clone());
    // The frame lists the client on pane 1, but the client read failed: no fresh sample.
    pair.sample_with(&[(1, 1)], |frame| frame.client_view_fresh = false);
    pair.clock.advance(animation_frame(&pair.snapshot));
    let paints = pair.panes[1].state.pane.paints;
    advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot);
    assert!(pair.panes[1].state.watched());
    assert!(pair.panes[1].state.pane.paints > paints, "it paints cells");
    assert!(!pair.panes[1].state.pane.paint.holds_slot());
    assert_eq!(graphics_escapes(&output), 0);
    let counts = host_pass::thread_counters();
    counts.reset();
    pair.sample(&[(1, 1)]);
    pair.clock.advance(animation_frame(&pair.snapshot));
    advance_wakeup(&mut pair.panes[1], Wakeup::Snapshot);
    assert!(pair.panes[1].state.pane.paint.holds_slot());
    let written = output.0.lock().unwrap().len();
    assert!(String::from_utf8_lossy(&output.0.lock().unwrap()).contains("a=t"));
    assert_eq!(counts.get(Counter::PixelSlotTake), 1);
    let graphics = counts.get(Counter::GraphicsBytes);
    assert!(
        graphics > 0 && graphics < written as u64,
        "the permitted take counts its graphics, not its cells: {graphics} of {written}"
    );
}

#[test]
fn teardown_deletes_images_only_for_a_permitted_pane_and_frees_the_slot_either_way() {
    for on_screen in [true, false] {
        let (mut pair, output) = arrived_pixel_pair(SLOT_CAPS);
        if !on_screen {
            pair.sample(&[(1, 0)]);
        }
        let rig = &mut pair.panes[1];
        assert!(rig.state.pane.paint.holds_slot());
        rig.state.clear_pixel(&mut rig.terminal);
        assert_eq!(
            graphics_escapes(&output) > 0,
            on_screen,
            "on screen: {on_screen}"
        );
        assert!(!rig.state.pane.paint.holds_slot());
        assert_eq!(first_free_slot(&pair.panes[1]), Some(0x520000));
    }
}

impl Rig {
    fn lazy_fold(&mut self, snapshot: SidebarSnapshot, source: SnapshotSource) {
        self.deliver(self.lazy_update(snapshot, source));
    }

    pub(super) fn lazy_update(
        &self,
        snapshot: SidebarSnapshot,
        source: SnapshotSource,
    ) -> FetchUpdate {
        let own = self.state.pane.config.own_pane.clone();
        let view = snapshot.own_view.as_ref().unwrap();
        let pane_for = |id: &PaneId| {
            let mut entry = pane(id.raw(), "tab_0");
            entry.pane_id = id.clone();
            entry
        };
        let mut panes = vec![pane_for(&own)];
        panes.extend(view.working_pane_ids.iter().map(pane_for));
        let frame = crate::sidebar::frame::assemble_frame(panes, 1, "rimz-test");
        FetchUpdate::Shared {
            update: Box::new(FetchUpdate::Fold {
                fold: Arc::new(WorkspaceFold {
                    sampled_at: Instant::now(),
                    workspace: crate::sidebar::enrich::WorkspaceSnapshot(snapshot),
                    frame: Some(Arc::new(frame)),
                }),
                phase: FetchPhase::Final,
                source,
            }),
            context: Arc::new(crate::sidebar_pane::app::fetch::FoldShared {
                inputs: Arc::new(crate::sidebar_pane::app::fetch::FoldInputs {
                    sampled_at: self.state.pane.clock.now(),
                    anchor: crate::mux::focus_anchor::load(&self.runtime),
                    filter: crate::sidebar::body_filter::load(&self.runtime),
                    stall: Vec::new(),
                }),
                ..Default::default()
            }),
        }
    }
}

#[test]
fn equal_hidden_ticks_never_project() {
    let mut rig = hidden_rig();
    let before = rig.state.pane.projections;
    let clock = LoopClock::play(Timestamp::now());
    rig.state.pane.clock = clock.clone();
    for _ in 0..3 {
        clock.advance(Duration::from_secs(60));
        rig.lazy_fold(rig.state.views.mirror().clone(), SnapshotSource::Produced);
        assert_eq!(
            rig.state.pane.projections, before,
            "hidden ticks never project"
        );
        assert!(
            rig.state.frame_timing().1
                >= SELF_CLOSE_WATCHDOG.min(tick_for(rig.state.pane.config.tick_seconds))
        );
    }
}

#[test]
fn hidden_projection_waits_for_reveal_and_completes_skipped_final() {
    let mut rig = hidden_rig();
    assert_eq!(
        rig.state.pane.projections, 1,
        "the initial fold projects on take"
    );
    rig.request_if_idle(FetchRequest::default());
    assert!(rig.next_request().is_some());
    rig.request_if_idle(FetchRequest::fresh_panes());
    assert!(rig.next_request().is_none());
    for name in ["first", "latest"] {
        defer_name(&mut rig, name);
    }
    assert_eq!(
        rig.state.pane.projections, 1,
        "deferred folds never project"
    );
    rig.request_if_idle(FetchRequest::fresh_panes());
    assert!(
        rig.next_request().unwrap().is_fresh_panes(),
        "deferred final clears the latch"
    );
    rig.event(SidebarEvent::FocusChanged {
        focused: rig
            .state
            .views
            .mirror()
            .own_view
            .as_ref()
            .unwrap()
            .working_pane_ids
            .clone(),
        unfocused: vec![],
    });
    assert_eq!(
        rig.state.pane.projections, 2,
        "reveal projects only the latest"
    );
    assert_eq!(rig.view().ctx().current.display_name, "latest");
}

fn hidden_rig() -> Rig {
    let mut rig = Rig::with_own_pane(pane("terminal_1", "tab_0").pane_id);
    let mut snapshot = agent_snapshot(&rig.ws);
    snapshot.own_view = Some(own_view());
    snapshot.viewed_panes.clear();
    snapshot.focused_pane = None;
    rig.lazy_fold(snapshot, SnapshotSource::Produced);
    settle_width(&mut rig);
    assert!(!rig.state.watched());
    assert!(rig.state.admits_clock_only(false));
    rig
}

#[test]
fn hidden_drain_counters_measure_retained_outcomes_and_preview_work() {
    let mut rig = hidden_rig();
    let counts = host_pass::thread_counters();
    let revision = rig.state.views.registry.lock().revision;
    rig.state.pane.own.revision = revision;
    counts.reset();
    rig.state.on_snapshot();
    assert_eq!(counts.get(Counter::DrainClone), 0);
    assert_eq!(counts.get(Counter::DrainPreview), 0);
    assert_eq!(rig.state.pane.fetch.deferred_revision(), Some(revision));
    rig.lazy_fold(rig.state.views.mirror().clone(), SnapshotSource::Produced);
    assert_eq!(counts.get(Counter::DrainClone), 0);
    assert_eq!(counts.get(Counter::DrainPreview), 1);
    assert_eq!(rig.state.pane.fetch.deferred_revision(), Some(revision + 1));
    rig.state.on_snapshot();
    assert_eq!(counts.get(Counter::DrainClone), 0);
    assert_eq!(counts.get(Counter::DrainPreview), 1);
    assert_eq!(rig.state.pane.fetch.deferred_revision(), Some(revision + 1));
    rig.state.drain_snapshot(false);
    assert_eq!(counts.get(Counter::DrainClone), 1);
    assert_eq!(counts.get(Counter::DrainPreview), 1);
    assert_eq!(rig.state.pane.fetch.deferred_revision(), None);
}

#[test]
fn hidden_retained_revision_clones_and_previews_nothing() {
    let mut rig = hidden_rig();
    defer_name(&mut rig, "pending");
    let counts = host_pass::thread_counters();
    counts.reset();
    for _ in 0..3 {
        rig.state.on_snapshot();
    }
    assert_eq!(counts.get(Counter::DrainClone), 0);
    assert_eq!(counts.get(Counter::DrainPreview), 0);
    assert_ne!(rig.view().ctx().current.display_name, "pending");
}

#[test]
fn hidden_new_revision_reuses_only_the_same_frame_preview() {
    let mut rig = hidden_rig();
    let update = rig.lazy_update(rig.state.views.mirror().clone(), SnapshotSource::Produced);
    rig.deliver(update.clone());
    let counts = host_pass::thread_counters();
    counts.reset();
    rig.deliver(update);
    assert_eq!(counts.get(Counter::DrainPreview), 0);
    rig.lazy_fold(rig.state.views.mirror().clone(), SnapshotSource::Produced);
    assert_eq!(counts.get(Counter::DrainPreview), 1);
    assert_eq!(rig.state.pane.projections, 1);
}

#[test]
fn hidden_memo_rechecks_obligations_without_a_new_revision() {
    let mut rig = hidden_rig();
    defer_name(&mut rig, "pending");
    rig.view().ctx().health.failure_streak = 1;
    rig.state.on_snapshot();
    assert_eq!(rig.view().ctx().current.display_name, "pending");
}

#[test]
fn timeout_source_tracks_the_winning_deadline_without_counting_a_wake() {
    let mut rig = hidden_rig();
    let clock = LoopClock::play(rig.state.views.mirror().now);
    rig.state.pane.clock = clock.clone();
    rig.state.pane.last_self_close_check = clock.now();
    rig.state.pane.config.tick_seconds = 1;
    rig.state.pane.caps_refresh_deadline = None;
    rig.state.frame_timing();
    assert_eq!(host_pass::timeout_source(), Counter::TimeoutIdle);
    rig.state.pane.config.tick_seconds = 60;
    clock.advance(Duration::from_secs(3));
    rig.state.frame_timing();
    assert_eq!(host_pass::timeout_source(), Counter::TimeoutWatchdog);
    rig.state.pane.caps_refresh_deadline = Some(clock.now() + Duration::from_millis(300));
    rig.state.frame_timing();
    assert_eq!(host_pass::timeout_source(), Counter::TimeoutCaps);
    rig.state.pane.caps_refresh_deadline = Some(clock.now() + Duration::from_secs(90));
    rig.state.frame_timing();
    assert_eq!(host_pass::timeout_source(), Counter::TimeoutWatchdog);
}

#[test]
fn first_focus_reveal_reads_siblings_after_dwell() {
    let mut rig = hidden_rig();
    let clock = LoopClock::play(rig.state.views.mirror().now);
    rig.state.pane.clock = clock.clone();
    let mut snapshot = rig.state.views.mirror().clone();
    let rows = Arc::make_mut(&mut Arc::make_mut(&mut snapshot.worktree_groups)[0].rows);
    rows[0].unread = true;
    let mut sibling = rows[0].clone();
    sibling.id = "sibling".into();
    sibling.pane = Some(pane("terminal_10", "tab_0"));
    rows.push(sibling);
    snapshot
        .own_view
        .as_mut()
        .unwrap()
        .working_pane_ids
        .push(pane("terminal_10", "tab_0").pane_id);
    snapshot.own_view.as_mut().unwrap().sibling_count = 2;
    rig.lazy_fold(snapshot, SnapshotSource::Produced);
    defer_name(&mut rig, "reveal");
    rig.event(SidebarEvent::FocusChanged {
        focused: vec![own_view().working_pane_ids[0].clone()],
        unfocused: vec![],
    });
    assert!(
        rig.state
            .inspect_view(|_, view| view.tab_read_dwell_until.is_some())
    );
    assert!(rig.state.inspect_view(|ui, _| ui.freeze.is_some()));
    assert!(
        rig.state
            .views
            .mirror()
            .rows()
            .find(|row| row.id == "sibling")
            .unwrap()
            .unread
    );

    clock.advance(TAB_READ_DWELL + Duration::from_millis(1));
    let mut viewed = rig.state.views.mirror().clone();
    viewed.viewed_panes = viewed.own_view.as_ref().unwrap().working_pane_ids.clone();
    rig.lazy_fold(viewed, SnapshotSource::Produced);
    assert!(rig.state.views.mirror().rows().all(|row| !row.unread));
    assert!(
        ReadMarks::load(&rig.runtime)
            .cleared_at_ms("sibling")
            .is_some()
    );
}

#[test]
fn first_input_reveal_arms_dwell_only_once() {
    let mut rig = hidden_rig();
    let clock = LoopClock::play(rig.state.views.mirror().now);
    rig.state.pane.clock = clock.clone();
    rig.state
        .on_input(Wakeup::Key(KeyAction::Cancel), &mut rig.terminal)
        .unwrap();
    let until = rig.state.inspect_view(|_, view| view.tab_read_dwell_until);
    assert_eq!(until, Some(clock.now() + TAB_READ_DWELL));
    assert!(rig.state.inspect_view(|ui, _| ui.freeze.is_some()));

    clock.advance(Duration::from_millis(100));
    let mut viewed = rig.state.views.mirror().clone();
    viewed.viewed_panes = viewed.own_view.as_ref().unwrap().working_pane_ids.clone();
    rig.lazy_fold(viewed, SnapshotSource::Produced);
    assert_eq!(
        rig.state.inspect_view(|_, view| view.tab_read_dwell_until),
        until
    );
}

fn defer_name(rig: &mut Rig, name: &str) {
    let mut snapshot = rig.state.views.mirror().clone();
    snapshot.display_name = name.into();
    let before = rig.state.pane.content_applications;
    rig.lazy_fold(snapshot, SnapshotSource::Produced);
    assert_eq!(
        rig.state.pane.content_applications, before,
        "hidden content stays unread in the views"
    );
}

#[test]
fn one_watched_of_fifty_seven_folds_across_data_ticks() {
    let mut rigs: Vec<_> = (0..57)
        .map(|index| {
            let own = pane(&format!("sidebar_{index}"), &format!("tab_{index}")).pane_id;
            let mut rig = Rig::with_own_pane(own.clone());
            let mut snapshot = agent_snapshot(&rig.ws);
            snapshot.own_view = Some(crate::store::snapshot::SidebarOwnView {
                sibling_count: 1,
                working_pane_ids: vec![
                    pane(&format!("working_{index}"), &format!("tab_{index}")).pane_id,
                ],
                own_view_is_daemon: false,
            });
            snapshot.viewed_panes = vec![pane("sidebar_0", "tab_0").pane_id];
            snapshot.focused_pane = None;
            rig.lazy_fold(snapshot, SnapshotSource::Produced);
            settle_width(&mut rig);
            // A viewed tab's read dwell is a deliberate blocker, not hidden work.
            assert_eq!(rig.state.watched(), index == 0);
            rig
        })
        .collect();
    for cycle in 1..=3 {
        for (index, rig) in rigs.iter_mut().enumerate() {
            let clock = LoopClock::play(Timestamp::now());
            rig.state.pane.clock = clock.clone();
            clock.advance(Duration::from_secs(60 * cycle));
            let mut snapshot = rig.state.views.mirror().clone();
            snapshot.display_name = format!("cycle-{cycle}");
            rig.lazy_fold(snapshot, SnapshotSource::Produced);
            assert_eq!(
                rig.state.pane.content_applications,
                if index == 0 { 1 + cycle } else { 1 }
            );
            if index != 0 {
                assert_eq!(rig.state.pane.projections, 1);
                assert!(
                    rig.state.frame_timing().1
                        >= SELF_CLOSE_WATCHDOG.min(tick_for(rig.state.pane.config.tick_seconds))
                );
            }
        }
    }
}

#[test]
fn skipped_final_completes_requests_and_refreshes_backstops() {
    let mut rig = hidden_rig();
    rig.request_if_idle(FetchRequest::default());
    assert!(rig.next_request().is_some());
    rig.request_if_idle(FetchRequest::fresh_panes());
    assert!(rig.next_request().is_none());
    let before = Instant::now();
    defer_name(&mut rig, "deferred");
    assert!(rig.state.pane.last_self_close_check >= before);
    rig.request_if_idle(FetchRequest::fresh_panes());
    assert!(
        rig.next_request().unwrap().is_fresh_panes(),
        "deferred final clears the latch"
    );
    assert!(rig.state.frame_timing().1 > FRAME_MIN_TIMEOUT);
    rig.event(SidebarEvent::FocusChanged {
        focused: rig
            .state
            .views
            .mirror()
            .own_view
            .as_ref()
            .unwrap()
            .working_pane_ids
            .clone(),
        unfocused: vec![],
    });
    assert_eq!(rig.view().ctx().current.display_name, "deferred");
}

#[test]
fn retained_hidden_content_does_not_postpone_the_watchdog() {
    let mut rig = hidden_rig();
    let clock = LoopClock::play(Timestamp::now());
    rig.state.pane.clock = clock.clone();
    rig.state.pane.config.tick_seconds = 60;
    defer_name(&mut rig, "pending");
    let projections = rig.state.pane.projections;
    clock.advance(Duration::from_secs(31));
    rig.maintenance();
    assert!(rig.next_request().is_none(), "watchdog is not due yet");
    clock.advance(Duration::from_secs(31));
    rig.maintenance();
    assert!(
        rig.next_request().is_some(),
        "retained content must not suppress the watchdog"
    );
    assert_eq!(
        rig.state.pane.projections, projections,
        "content stays deferred"
    );
}

#[test]
fn settled_hidden_watchdog_waits_seven_seconds_on_both_backends() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let mut rig = settled_shared_hidden(mux);
        rig.state.pane.config.tick_seconds = 1;
        let clock = LoopClock::play(Timestamp::now());
        rig.state.pane.clock = clock.clone();
        rig.maintenance();
        assert!(rig.next_request().is_none(), "the fixture is settled");
        rig.state.pane.last_self_close_check = clock.now();
        clock.advance(Duration::from_millis(6_999));
        rig.maintenance();
        assert!(
            rig.next_request().is_none(),
            "{mux}: not due before seven seconds"
        );
        clock.advance(Duration::from_millis(1));
        rig.maintenance();
        assert!(
            rig.next_request().is_some(),
            "{mux}: a missing completion needs a fold"
        );
        assert!(rig.next_request().is_none(), "one latched request");
    }
}

#[test]
fn another_watched_pane_keeps_the_hidden_watchdog_at_two_seconds_on_both_backends() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let mut rig = settled_shared_hidden(mux);
        let clock = LoopClock::play(Timestamp::now());
        rig.state.pane.clock = clock.clone();
        rig.maintenance();
        assert!(rig.next_request().is_none(), "the fixture is settled");
        rig.state.pane.last_self_close_check = clock.now();
        rig.views.lock().presentation(
            &PaneId::from_parts(
                mux,
                if mux == MuxName::Tmux {
                    "%999"
                } else {
                    "other"
                },
            ),
            clock.now(),
            true,
        );
        assert!(rig.views.read().watched());
        assert!(!rig.state.watched());
        clock.advance(SELF_CLOSE_WATCHDOG - Duration::from_millis(1));
        rig.maintenance();
        assert!(rig.next_request().is_none());
        clock.advance(Duration::from_millis(1));
        rig.maintenance();
        assert!(rig.next_request().is_some(), "{mux}: the room is watched");
    }
}

#[test]
fn reveal_never_skips() {
    assert_reveal_or_changed_own_view(true);
}

#[test]
fn changed_own_view_never_skips() {
    assert_reveal_or_changed_own_view(false);
}

fn assert_reveal_or_changed_own_view(reveal: bool) {
    let mut rig = hidden_rig();
    rig.state.on_snapshot();
    assert_eq!(
        rig.state.pane.fetch.deferred_revision(),
        Some(rig.views.read().revision)
    );
    let mut snapshot = rig.state.views.mirror().clone();
    snapshot.display_name = "immediate".into();
    if reveal {
        snapshot.viewed_panes = snapshot.own_view.as_ref().unwrap().working_pane_ids.clone();
    } else {
        snapshot.own_view = Some(empty_own_view());
    }
    rig.lazy_fold(snapshot, SnapshotSource::Produced);
    assert_eq!(rig.view().ctx().current.display_name, "immediate");
    assert_eq!(
        rig.state.pane.should_exit, !reveal,
        "an observed sibling disappearing closes immediately"
    );
    assert_eq!(rig.state.pane.fetch.deferred_revision(), None);
}

#[test]
fn hidden_failure_always_applies() {
    let mut rig = hidden_rig();
    defer_name(&mut rig, "before failure");
    assert_eq!(
        rig.state.pane.fetch.deferred_revision(),
        Some(rig.views.read().revision)
    );
    rig.deliver(FetchUpdate::Failed {
        error: "offline".into(),
    });
    assert_eq!(rig.view().ctx().current.display_name, "before failure");
    assert_eq!(rig.view().ctx().health.failure_streak, 1);
    assert_eq!(rig.state.pane.fetch.deferred_revision(), None);
}

#[test]
fn hidden_health_obligation_applies() {
    let mut rig = hidden_rig();
    rig.state.on_snapshot();
    assert_eq!(
        rig.state.pane.fetch.deferred_revision(),
        Some(rig.views.read().revision)
    );
    rig.view().ctx().health.failure_streak = 1;
    assert_hidden_obligation(rig);
}

#[test]
fn hidden_gate_obligation_applies() {
    let mut rig = hidden_rig();
    rig.state.on_snapshot();
    assert_eq!(
        rig.state.pane.fetch.deferred_revision(),
        Some(rig.views.read().revision)
    );
    rig.view().ctx().gate.reject_streak = 1;
    assert_hidden_obligation(rig);
}

#[test]
fn hidden_empty_confirmation_applies() {
    let mut rig = hidden_rig();
    rig.state.on_snapshot();
    assert_eq!(
        rig.state.pane.fetch.deferred_revision(),
        Some(rig.views.read().revision)
    );
    rig.state.pane.self_close.seen_sibling = false;
    rig.state
        .pane
        .self_close
        .should_close(Some(0), Instant::now());
    assert_hidden_obligation(rig);
}

#[test]
fn input_flushes_hidden_content() {
    for input in [
        Wakeup::Key(KeyAction::Cancel),
        Wakeup::Scroll { down: true },
        Wakeup::MouseClick { column: 0, row: 0 },
    ] {
        let mut rig = hidden_rig();
        defer_name(&mut rig, "before input");
        rig.state.on_input(input, &mut rig.terminal).unwrap();
        assert_eq!(rig.view().ctx().current.display_name, "before input");
    }
}

#[test]
fn hidden_resize_keeps_deferred_content_unprojected() {
    let mut rig = hidden_rig();
    defer_name(&mut rig, "before resize");
    let projections = rig.state.pane.projections;
    let reductions = rig.state.pane.content_applications;
    rig.state.on_resize(&mut rig.terminal, None).unwrap();
    assert_ne!(rig.view().ctx().current.display_name, "before resize");
    assert_eq!(rig.state.pane.projections, projections);
    assert_eq!(rig.state.pane.content_applications, reductions);
}

#[test]
fn hidden_filter_and_width_events_keep_content_pending() {
    for event in [
        SidebarEvent::BodyFilterChanged,
        SidebarEvent::WidthTargetChanged,
    ] {
        let mut rig = hidden_rig();
        defer_name(&mut rig, "pending");
        rig.event(event);
        assert_ne!(rig.view().ctx().current.display_name, "pending");
        assert_eq!(rig.state.pane.projections, 1);
    }
}

#[test]
fn hidden_overlay_only_folds_for_its_reveal() {
    let mut rig = hidden_rig();
    defer_name(&mut rig, "pending");
    assert!(!rig.state.observed_watched());
    rig.event(SidebarEvent::FocusChanged {
        focused: vec![PaneId::from_parts(MuxName::Zellij, "terminal_500")],
        unfocused: vec![],
    });
    assert_ne!(rig.view().ctx().current.display_name, "pending");
    assert_eq!(rig.state.pane.projections, 1);
    rig.event(SidebarEvent::FocusChanged {
        focused: rig
            .state
            .views
            .mirror()
            .own_view
            .as_ref()
            .unwrap()
            .working_pane_ids
            .clone(),
        unfocused: vec![],
    });
    assert_eq!(rig.view().ctx().current.display_name, "pending");
    assert!(rig.state.watched());
    assert!(
        rig.next_request()
            .expect("reveal verifies panes")
            .is_fresh_panes()
    );
}

#[test]
fn hidden_foreign_notifications_do_not_fold() {
    let mut rig = hidden_rig();
    defer_name(&mut rig, "pending");
    rig.event(SidebarEvent::Notify {
        title: "other tab".into(),
        body: "waiting".into(),
        panes: vec![PaneId::from_parts(MuxName::Zellij, "terminal_500")],
        recheck_unread: true,
        notification_kind: None,
    });
    assert_eq!(rig.state.pane.projections, 1);
    assert_ne!(rig.view().ctx().current.display_name, "pending");
}

#[test]
fn hidden_expired_freeze_neither_folds_nor_spins() {
    let mut rig = hidden_rig();
    let clock = LoopClock::play(Timestamp::now());
    rig.state.pane.clock = clock.clone();
    layout_freeze::arm_freeze(rig.view().ui(), clock.now_ms() as i64);
    {
        let mut guard = rig.view();
        let (_, context) = guard.pair();
        context.overlay_baseline = Some(context.current.clone());
    }
    clock.advance(Duration::from_secs(60));
    defer_name(&mut rig, "pending");
    assert_eq!(rig.state.pane.projections, 1);
    assert!(rig.state.frame_timing().1 > FRAME_MIN_TIMEOUT);
    rig.maintenance();
    assert!(
        rig.next_request().is_none(),
        "expired hidden freeze requests no fold"
    );
}

#[test]
fn hidden_strand_only_drains_its_owner() {
    for own in [false, true] {
        let mut rig = hidden_rig();
        defer_name(&mut rig, "pending");
        rig.event(SidebarEvent::FocusStranded {
            pane_id: if own {
                rig.state.pane.config.own_pane.clone()
            } else {
                PaneId::from_parts(MuxName::Zellij, "terminal_500")
            },
            generation: 1,
            clients: vec![],
        });
        assert_eq!(rig.view().ctx().current.display_name == "pending", own);
    }
}

#[test]
fn hidden_intent_only_drains_its_owner() {
    for own in [false, true] {
        let mut rig = hidden_rig();
        // The pending fold observes the target's session, so the jump stays in flight.
        rig.view().ctx().current.pane_session_name = Some("rimz-test".to_owned());
        defer_name(&mut rig, "pending");
        let target = if own {
            own_view().working_pane_ids[0].clone()
        } else {
            PaneId::from_parts(MuxName::Zellij, "terminal_500")
        };
        let now_ms = crate::utils::time::unix_now_ms();
        let anchor = crate::mux::focus_anchor::FocusAnchor {
            nonce: crate::ids::FocusNonce::new(),
            session_name: "rimz-test".to_owned(),
            placement: None,
            pane_id: target.clone(),
            origin: crate::mux::focus_anchor::FocusOrigin::User,
            repair_generation: None,
            input_at_ms: None,
            issued_at_ms: now_ms,
            applied_at_ms: None,
            state: crate::mux::focus_anchor::FocusIntentState::Requested,
            pre_action: Vec::new(),
            source_pane: None,
            order: None,
        };
        crate::mux::focus_anchor::store(&rig.runtime, &anchor).unwrap();
        rig.event(SidebarEvent::FocusIntent {
            pane_id: target.clone(),
            nonce: anchor.nonce,
        });
        assert_eq!(rig.view().ctx().current.display_name == "pending", own);
        assert_eq!(
            rig.view().ctx().last_folded_focus_intent == Some(anchor.nonce),
            own
        );
        assert_eq!(rig.view().ui().selected_pane.as_ref() == Some(&target), own);
    }
}

#[test]
fn hidden_command_overlay_is_retained_until_reveal() {
    let mut rig = hidden_rig();
    defer_name(&mut rig, "pending");
    let target = rig
        .view()
        .ctx()
        .current
        .own_view
        .as_ref()
        .unwrap()
        .working_pane_ids[0]
        .clone();
    rig.event(SidebarEvent::CommandChanged {
        pane_id: target.clone(),
        command: "changed-command".into(),
    });
    assert_eq!(rig.state.pane.projections, 1);
    assert_ne!(*rig.state.events(), EventStore::default());
    rig.event(SidebarEvent::FocusChanged {
        focused: vec![rig.state.pane.config.own_pane.clone()],
        unfocused: vec![],
    });
    assert_eq!(rig.view().ctx().current.display_name, "pending");
    assert_eq!(
        rig.view()
            .ctx()
            .current
            .row_owning_pane(&target)
            .unwrap()
            .pane
            .as_ref()
            .unwrap()
            .command
            .as_deref(),
        Some("changed-command")
    );
}

#[test]
fn hidden_peer_does_not_clear_a_watched_manual_unread_guard() {
    let mut hidden = hidden_rig();
    let mut watched = hidden_rig();
    hidden.state.pane.runtime = watched.runtime.clone();
    hidden.runtime = watched.runtime.clone();
    let mut snapshot = unread_snapshot(&watched, true);
    let focused = snapshot
        .rows()
        .next()
        .unwrap()
        .pane
        .as_ref()
        .unwrap()
        .pane_id
        .clone();
    snapshot.focused_pane = Some(focused.clone());
    snapshot.viewed_panes = vec![focused];
    // A guard lives in a painted view, so the watched view folds once before arming it.
    let mut unfocused = snapshot.clone();
    unfocused.focused_pane = None;
    watched.fold(unfocused, SnapshotSource::Produced);
    watched.view().ui().unread_guard = Some("agent-1".into());
    watched.fold(snapshot.clone(), SnapshotSource::Produced);
    snapshot.own_view.as_mut().unwrap().working_pane_ids =
        vec![PaneId::from_parts(MuxName::Zellij, "terminal_500")];
    // Establish the other tab before introducing the focus receipt.
    let mut initial = snapshot.clone();
    initial.focused_pane = None;
    initial.viewed_panes.clear();
    hidden.fold(initial, SnapshotSource::Produced);
    let clock = LoopClock::play(Timestamp::now());
    hidden.state.pane.clock = clock.clone();
    for _ in 0..3 {
        clock.advance(Duration::from_secs(60));
        hidden.lazy_fold(snapshot.clone(), SnapshotSource::Produced);
        assert_eq!(
            ReadMarks::load(&watched.runtime).cleared_at_ms("agent-1"),
            None
        );
    }
}

fn assert_hidden_obligation(mut rig: Rig) {
    let mut snapshot = rig.state.views.mirror().clone();
    snapshot.display_name = "obligation".into();
    rig.lazy_fold(snapshot, SnapshotSource::Produced);
    assert_eq!(rig.view().ctx().current.display_name, "obligation");
    assert_eq!(rig.state.pane.fetch.deferred_revision(), None);
}

#[test]
fn hidden_exit_obligation_applies() {
    let mut rig = hidden_rig();
    rig.state.on_snapshot();
    assert_eq!(
        rig.state.pane.fetch.deferred_revision(),
        Some(rig.views.read().revision)
    );
    rig.state.pane.should_exit = true;
    assert_hidden_obligation(rig);
}

#[test]
fn hidden_dwell_obligation_applies() {
    let mut rig = hidden_rig();
    rig.state.on_snapshot();
    assert_eq!(
        rig.state.pane.fetch.deferred_revision(),
        Some(rig.views.read().revision)
    );
    rig.view().ctx().tab_read_dwell_until = Some(rig.state.pane.clock.now());
    assert_hidden_obligation(rig);
}

#[test]
fn hidden_input_focus_obligation_applies() {
    let mut rig = hidden_rig();
    rig.state.on_snapshot();
    assert_eq!(
        rig.state.pane.fetch.deferred_revision(),
        Some(rig.views.read().revision)
    );
    rig.view().ctx().pending_input_focus = Some(rig.state.pane.config.own_pane.clone());
    assert_hidden_obligation(rig);
}

#[test]
fn hidden_repair_obligation_applies() {
    let mut rig = hidden_rig();
    rig.state.on_snapshot();
    assert_eq!(
        rig.state.pane.fetch.deferred_revision(),
        Some(rig.views.read().revision)
    );
    rig.state.pane.pending_focus_repair = Some(PendingFocusRepair {
        pane_id: rig.state.pane.config.own_pane.clone(),
        generation: 1,
        clients: vec![],
        sent_at_ms: rig.state.pane.clock.now_ms(),
    });
    assert_hidden_obligation(rig);
}

#[test]
fn deferring_pane_drains_unwoken_publication_on_idle_pass_on_both_backends() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let mut rig = settled_shared_hidden(mux);
        let clock = LoopClock::play(Timestamp::now());
        rig.state.pane.clock = clock.clone();
        advance_wakeup(&mut rig, Wakeup::Tick);
        let initial_revision = rig.views.read().revision;
        assert_eq!(
            rig.state.pane.fetch.deferred_revision(),
            Some(initial_revision),
            "{mux:?}"
        );

        let before_check = rig.state.pane.last_self_close_check;
        clock.advance(Duration::from_millis(50));
        let mut deferred = rig.state.views.mirror().clone();
        deferred.display_name = "unwoken-deferred".into();
        rig.send(rig.lazy_update(deferred, SnapshotSource::Produced));
        rig.completion.store(true, Ordering::Release);
        advance_wakeup(&mut rig, Wakeup::Tick);
        assert_eq!(
            rig.state.pane.fetch.deferred_revision(),
            Some(initial_revision + 1),
            "{mux:?}"
        );
        assert!(
            rig.state.pane.last_self_close_check > before_check,
            "{mux:?}"
        );
        assert_ne!(
            rig.state.views.mirror().display_name,
            "unwoken-deferred",
            "{mux:?}"
        );

        let mut revealed = rig.state.views.mirror().clone();
        revealed.display_name = "unwoken-applied".into();
        revealed.viewed_panes = revealed.own_view.as_ref().unwrap().working_pane_ids.clone();
        rig.send(rig.lazy_update(revealed, SnapshotSource::Produced));
        advance_wakeup(&mut rig, Wakeup::Tick);
        assert_eq!(rig.state.pane.fetch.deferred_revision(), None, "{mux:?}");
        assert_eq!(
            rig.state.views.mirror().display_name,
            "unwoken-applied",
            "{mux:?}"
        );
    }
}

fn unread_snapshot(rig: &Rig, unread: bool) -> SidebarSnapshot {
    let mut snapshot = rig.state.views.mirror().clone();
    let row = &mut Arc::make_mut(&mut Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)[0];
    row.unread = unread;
    if let crate::store::snapshot::RowCard::Agent(card) = &mut row.card {
        Arc::make_mut(card).status = crate::agents::AgentStatus::Waiting;
    }
    snapshot
}

fn capture_bells(rig: &mut Rig) -> FrameOutput {
    rig.state.pane.config.room.notification_prefs.desktop =
        crate::config::DesktopNotificationMode::Off;
    let output = FrameOutput::default();
    rig.terminal = Terminal::with_options(
        PaneBackend::headless(output.clone()),
        ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 54, 24)),
        },
    )
    .unwrap();
    output
}

#[test]
fn notification_rings_against_the_deferred_unread_fold() {
    for drain in [false, true] {
        let mut rig = hidden_rig();
        let output = capture_bells(&mut rig);
        let snapshot = unread_snapshot(&rig, true);
        let panes = snapshot.own_view.as_ref().unwrap().working_pane_ids.clone();
        rig.send(rig.lazy_update(snapshot, SnapshotSource::Produced));
        if drain {
            rig.state.on_snapshot();
        }
        assert!(
            !rig.view().ctx().current.rows().next().unwrap().unread,
            "unread fold deferred"
        );
        rig.event(SidebarEvent::Notify {
            title: "waiting".into(),
            body: "waiting".into(),
            panes,
            recheck_unread: true,
            notification_kind: Some("waiting".into()),
        });
        assert_eq!(*output.0.lock().unwrap(), b"\x07");
    }
}

#[test]
fn zellij_room_reminder_banner_comes_from_the_watched_pane_only() {
    let notify = |kind: &str, recheck_unread| SidebarEvent::Notify {
        title: "RimZ: 1 unread row needs you".into(),
        body: "reminder".into(),
        panes: own_view().working_pane_ids,
        recheck_unread,
        notification_kind: Some(kind.into()),
    };
    let mut outputs = Vec::new();
    for watched in [true, false] {
        let mut rig = hidden_rig();
        rig.state.pane.config.room.mux = MuxName::Zellij;
        let output = capture_bells(&mut rig);
        rig.state.pane.config.room.notification_prefs.desktop =
            crate::config::DesktopNotificationMode::Osc;
        if watched {
            let mut snapshot = rig.state.views.mirror().clone();
            snapshot.viewed_panes = own_view().working_pane_ids;
            rig.lazy_fold(snapshot, SnapshotSource::Produced);
            output.0.lock().unwrap().clear();
        }
        rig.event(notify("reminder", false));
        let reminder = std::mem::take(&mut *output.0.lock().unwrap());
        rig.event(notify("waiting", false));
        let agent = std::mem::take(&mut *output.0.lock().unwrap());
        outputs.push((watched, reminder, agent));
    }
    let banner = |bytes: &[u8]| bytes.windows(4).any(|window| window == b"]777");
    for (watched, reminder, agent) in outputs {
        assert_eq!(
            banner(&reminder),
            watched,
            "reminder banner, watched={watched}"
        );
        assert!(
            reminder.ends_with(b"\x07"),
            "every owning pane rings its tab bell"
        );
        assert!(
            banner(&agent),
            "an agent notification keeps its Zellij emitters"
        );
    }
}

#[test]
fn reveal_paints_when_the_fork_source_already_reduced_the_publication() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        pair.clock.advance(Duration::from_secs(35));
        set_cost(&mut pair.snapshot, 0.5);
        pair.sample_with(&[(1, 0), (2, 1)], |frame| {
            frame.client_view_fresh = false;
        });
        repaint_source(&mut pair);
        let hidden = &mut pair.panes[1];
        hidden.state.pane.dirty = false;
        hidden.state.pane.next_frame = pair.clock.now() + animation_frame(&pair.snapshot);
        let before = hidden.state.pane.paints;
        hidden.state.on_snapshot();
        assert_eq!(
            hidden.state.views.mirror().worktree_groups[0].rows[0]
                .as_agent()
                .unwrap()
                .delegated_cost_usd,
            Some(0.5),
            "the revealed view has current content"
        );
        pair.clock.advance(animation_frame(&pair.snapshot));
        assert!(
            advance_wakeup(hidden, Wakeup::Tick),
            "{mux:?}: a caught-up fork must still paint its revealing pane"
        );
        assert_eq!(hidden.state.pane.paints, before + 1);
    }
}

#[test]
fn arrival_settles_spend_accrued_while_hidden() {
    let mut pair = super::scroll::SharedPanes::new(MuxName::Zellij);
    set_cost(&mut pair.snapshot, 1.0);
    pair.sample(&[(1, 0)]);
    pair.paint(0);
    pair.sample(&[]);
    assert!(!pair.panes[0].state.observed_watched());
    let applications = pair.panes[0].state.pane.content_applications;
    pair.clock.advance(Duration::from_secs(1));
    set_cost(&mut pair.snapshot, 5.0);
    pair.sample(&[]);
    assert_eq!(pair.panes[0].state.pane.content_applications, applications);
    pair.sample(&[(1, 1)]);
    pair.paint(1);
    let arrived = pair.view(1);
    assert_eq!(arrived.viewing_own_tab, Some(true));
    let now = arrived.frame_ms;
    let refresh_ms = pair.snapshot.theme.display.resolved_refresh_ms();
    assert!(
        !arrived.cost_rolls.any_rolling(now, refresh_ms),
        "arrival snaps card cost"
    );
    assert!(
        !arrived.tally.any_rolling(now, refresh_ms),
        "arrival snaps the headline"
    );
    set_cost(&mut pair.snapshot, 9.0);
    pair.sample(&[(1, 1)]);
    pair.paint(1);
    let watched = pair.view(1);
    assert!(
        watched.cost_rolls.any_rolling(watched.frame_ms, refresh_ms),
        "a climb seen while watched still rolls"
    );
}

fn set_cost(snapshot: &mut SidebarSnapshot, usd: f64) {
    let row = &mut Arc::make_mut(&mut Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)[0];
    row.as_agent_mut().unwrap().delegated_cost_usd = Some(usd);
}

#[test]
fn continuously_painted_view_keeps_its_spend_roll_when_moving_tabs() {
    let mut pair = super::scroll::SharedPanes::new(MuxName::Zellij);
    set_cost(&mut pair.snapshot, 1.0);
    pair.sample(&[(1, 0)]);
    pair.paint(0);
    set_cost(&mut pair.snapshot, 5.0);
    pair.sample(&[(1, 0)]);
    pair.paint(0);
    let before = pair.view(0);
    let refresh_ms = pair.snapshot.theme.display.resolved_refresh_ms();
    let now = render::FrameTime::from_millis((before.animation_phase + 1) * u64::from(refresh_ms));
    let row = pair.snapshot.worktree_groups[0].rows[0].id.clone();
    let display = before.cost_rolls.display(&row, 5.0, now, refresh_ms);
    assert!(before.cost_rolls.any_rolling(now, refresh_ms));
    pair.sample(&[(1, 1)]);
    pair.paint(1);
    let after = pair.view(1);
    assert!(after.cost_rolls.any_rolling(now, refresh_ms));
    assert_eq!(
        after.cost_rolls.display(&row, 5.0, now, refresh_ms),
        display,
        "moving neither settles nor restarts an ongoing roll"
    );
}

/// The source's pending viewport request: each fact a mirror must not draw.
#[derive(Clone, Copy, Debug)]
enum PendingFact {
    None,
    Authority,
    InactiveReveal,
    RowReveal,
    Placement,
    OwnInput,
    Glide,
}

fn arm_pending_fact(v: &mut ViewBorrow<'_>, fact: PendingFact) {
    let rows = &v.context.current.worktree_groups[0].rows;
    let (selected, below) = (rows[0].id.clone(), rows[18].id.clone());
    let view = &mut *v.state;
    match fact {
        PendingFact::None => {}
        PendingFact::Authority => view.request(ViewportIntent::Hold),
        PendingFact::InactiveReveal => view.request(ViewportIntent::RevealInactive),
        PendingFact::RowReveal => view.request(ViewportIntent::RevealRow(Some(below))),
        PendingFact::Placement => view.request(ViewportIntent::Jump(
            serde_json::from_value(serde_json::json!({
                "row_id": selected, "viewport_row": 5, "held": [],
            }))
            .unwrap(),
        )),
        PendingFact::OwnInput => view.request(ViewportIntent::OwnInput),
        PendingFact::Glide => {
            view.scroll_ease.arm();
            view.scroll_ease.observe(
                view.scroll_offset,
                render::FrameTime::from_millis(u64::MAX / 4),
            );
            assert!(view.scroll_ease.in_flight());
        }
    }
}

#[test]
fn hidden_mirrors_draw_none_of_the_sources_pending_viewport_request() {
    let facts = [
        PendingFact::None,
        PendingFact::Authority,
        PendingFact::InactiveReveal,
        PendingFact::RowReveal,
        PendingFact::Placement,
        PendingFact::OwnInput,
        PendingFact::Glide,
    ];
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut mirrors = Vec::new();
        for fact in facts {
            let mut pair = mirror_pair(mux);
            pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
                let mut inactive = v.context.current.worktree_groups[0].clone();
                inactive.key = "inactive-work".into();
                inactive.label = inactive.key.clone();
                inactive.inactive = Some(crate::store::snapshot::SidebarInactive::Unlanded);
                let rows = Arc::make_mut(&mut inactive.rows);
                rows.truncate(1);
                rows[0].id = "old-agent".into();
                rows[0].pane = None;
                Arc::make_mut(&mut v.context.current.worktree_groups).push(inactive);
                v.state.scroll_offset = 9;
                v.state.request(ViewportIntent::Hold);
                v.context.focus_marker = Some(FocusMarker::Ready);
            });
            repaint_source(&mut pair);
            assert!(
                pair.view(0).focus_marker_ready,
                "{mux:?}: the marker is ready"
            );
            pair.clock.advance(animation_frame(&pair.snapshot));
            assert!(advance_wakeup(&mut pair.panes[1], Wakeup::Tick));
            pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
                let child = PaneId::from_parts(mux, "mirror_child");
                let card = Arc::make_mut(
                    &mut Arc::make_mut(&mut v.context.current.worktree_groups)[0].rows,
                )[0]
                .as_agent_mut()
                .unwrap();
                card.prompt = Some("delegate".to_owned());
                card.sub_agents[0].pane = Some(child.clone());
                v.state.selected_index = Some(0);
                v.state.entry_cursor = Some(render::EntryCursor::SubAgent(child));
                v.state.scroll_offset = 12;
                arm_pending_fact(v, fact);
            });
            let source = format!("{:?}", pair.view(0));
            let output = FrameOutput::default();
            pair.panes[1].terminal = Terminal::with_options(
                PaneBackend::headless(output.clone()),
                ratatui::TerminalOptions {
                    viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 39, 24)),
                },
            )
            .unwrap();
            pair.clock.advance(animation_frame(&pair.snapshot));
            assert!(
                advance_wakeup(&mut pair.panes[1], Wakeup::Resize),
                "{mux:?} {fact:?}: a real resize re-mirrors"
            );
            assert_eq!(format!("{:?}", pair.view(0)), source, "{mux:?} {fact:?}");
            let mut screen = vt100::Parser::new(24.try_into().unwrap(), 39.try_into().unwrap(), 0);
            screen.process(&output.0.lock().unwrap());
            let hidden = &pair.panes[1].state.pane.ui;
            mirrors.push((
                fact,
                screen.screen().contents(),
                hidden.painted_rows.clone(),
                format!("{:?}", hidden.interactions),
            ));
        }
        let (_, control, rows, hits) = &mirrors[0];
        for (fact, screen, painted, interactions) in &mirrors[1..] {
            assert_eq!(screen, control, "{mux:?} {fact:?}");
            assert_eq!(painted, rows, "{mux:?} {fact:?}");
            assert_eq!(interactions, hits, "{mux:?} {fact:?}");
        }
    }
}

/// The pane and row id of the mirror pair's card at `index`.
fn departing_card(pair: &super::scroll::SharedPanes, index: usize) -> (PaneId, String) {
    let row = &pair.snapshot.worktree_groups[0].rows[index];
    (row.pane.as_ref().unwrap().pane_id.clone(), row.id.clone())
}

fn painted_ids(rig: &Rig) -> Vec<String> {
    rig.state
        .pane
        .ui
        .painted_rows
        .iter()
        .map(|(id, _)| id.clone())
        .collect()
}

fn depart(pair: &mut super::scroll::SharedPanes, pane: &PaneId) {
    let departed = pair
        .plane
        .views
        .lock()
        .depart(std::slice::from_ref(pane), pair.clock.now());
    assert!(departed, "a drawn pane departs");
}

/// Repaint the source, then let the hidden pane take its mirror offer.
fn mirror_hidden(pair: &mut super::scroll::SharedPanes) -> bool {
    repaint_source(pair);
    pair.clock
        .advance(animation_frame(&pair.snapshot).max(super::super::super::timing::MIRROR_QUIET));
    advance_wakeup(&mut pair.panes[1], Wakeup::Tick)
}

#[test]
fn a_departed_card_leaves_the_hidden_mirror_and_the_arrival_while_folds_list_it() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        let (card, id) = departing_card(&pair, 2);
        assert!(
            painted_ids(&pair.panes[1]).contains(&id),
            "{mux:?}: the hidden pane mirrors the card before the depart"
        );

        depart(&mut pair, &card);
        assert!(mirror_hidden(&mut pair), "{mux:?}: the depart re-mirrors");
        assert!(!painted_ids(&pair.panes[0]).contains(&id), "{mux:?}");
        let hidden = painted_ids(&pair.panes[1]);
        assert!(
            !hidden.contains(&id) && !hidden.is_empty(),
            "{mux:?}: the hidden frame drops only the departed card: {hidden:?}"
        );

        // The fold still lists the pane, as it does until the mux removes it.
        pair.sample(&[(1, 1)]);
        pair.paint(1);
        let arrived = painted_ids(&pair.panes[1]);
        assert!(
            !arrived.contains(&id) && !arrived.is_empty(),
            "{mux:?}: the arrival paint omits the departed card: {arrived:?}"
        );
    }
}

#[test]
fn a_departed_card_returns_on_its_clear_and_on_the_first_publication_past_its_bound() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        for restore in ["clear", "bound"] {
            let mut pair = mirror_pair(mux);
            let (card, id) = departing_card(&pair, 2);
            depart(&mut pair, &card);
            repaint_source(&mut pair);
            assert!(
                !painted_ids(&pair.panes[0]).contains(&id),
                "{mux:?} {restore}"
            );
            if restore == "clear" {
                let source = &pair.panes[0];
                super::super::super::plane::RoomEvents::new(
                    &source.runtime,
                    pair.plane.views.clone(),
                    Arc::default(),
                    super::super::super::fetch::Subscribers::default(),
                    std::sync::mpsc::channel().0,
                )
                .record(
                    &SidebarEventEnvelope::new(
                        source.ws.clone(),
                        Some("rimz-test".to_owned()),
                        crate::utils::time::unix_now_ms(),
                        SidebarEvent::CardClosingCleared { pane_id: card },
                    ),
                    pair.clock.now_ms(),
                );
            } else {
                pair.clock.advance(Duration::from_millis(
                    super::super::super::plane::CLOSING_MARK_BOUND_MS,
                ));
                pair.sample(&[(1, 0)]);
            }
            repaint_source(&mut pair);
            assert!(
                painted_ids(&pair.panes[0]).contains(&id),
                "{mux:?} {restore}: the card is back"
            );
        }
    }
}

#[test]
fn a_departed_child_entry_leaves_and_its_parent_card_stays() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        let child = PaneId::from_parts(
            mux,
            match mux {
                MuxName::Tmux => "%77",
                MuxName::Zellij => "terminal_77",
            },
        );
        let parent = {
            let row =
                &mut Arc::make_mut(&mut Arc::make_mut(&mut pair.snapshot.worktree_groups)[0].rows)
                    [0];
            row.as_agent_mut().unwrap().sub_agents[0].pane = Some(child.clone());
            row.id.clone()
        };
        pair.sample(&[(1, 0)]);
        let pin =
            crate::sidebar_pane::render::DelegationPin::current(&pair.snapshot, "agent-0", true);
        pair.panes[0].state.with_view_for_test(Route::READ, |_, v| {
            v.state.toggles.delegation_overrides.extend([pin]);
        });
        repaint_source(&mut pair);
        let entry = render::HitTarget::SubAgentPane(child.clone());
        let source = &pair.panes[0].state.pane.ui;
        assert!(
            source.interactions.line_for_target(&entry).is_some(),
            "{mux:?}: the child's pane entry is drawn before the depart"
        );

        depart(&mut pair, &child);
        repaint_source(&mut pair);
        let source = &pair.panes[0].state.pane.ui;
        assert!(
            source.interactions.line_for_target(&entry).is_none(),
            "{mux:?}: the departed child's pane entry leaves"
        );
        assert!(
            painted_ids(&pair.panes[0]).contains(&parent),
            "{mux:?}: the parent card stays"
        );
    }
}

#[test]
fn a_depart_composes_the_source_without_waiting_for_its_frame_clock() {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let mut pair = mirror_pair(mux);
        let (card, id) = departing_card(&pair, 2);
        // The source just painted, so its next frame boundary is still a full frame ahead.
        assert!(
            pair.panes[0].state.pane.next_frame > pair.clock.now(),
            "{mux:?}: next frame must still be ahead on the fake clock"
        );
        depart(&mut pair, &card);
        assert!(
            advance_wakeup(&mut pair.panes[0], Wakeup::Snapshot),
            "{mux:?}: the source composes the depart immediately without waiting for its frame clock"
        );
        assert!(
            !painted_ids(&pair.panes[0]).contains(&id),
            "{mux:?}: the composed frame omits the departed card"
        );
    }
}
