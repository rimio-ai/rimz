use super::*;
use crate::ids::{MuxName, PaneId, WorkspaceId};
use crate::pane::PaneRef;

fn ws() -> WorkspaceId {
    WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-fuse"))
}

fn pane(raw: &str, command: &str) -> PaneRef {
    PaneRef {
        pane_id: PaneId::from_parts(MuxName::Zellij, raw),
        session_name: "rimz-test".to_owned(),
        view_id: Some("tab_1".to_owned()),
        view_kind: Some(crate::ids::ViewKind::Tab),
        view_name: None,
        title: None,
        is_floating: false,
        command: Some(command.to_owned()),
        foreground_cmdline: None,
        spawn_command: None,
        cwd: Some("/repo/main".to_owned()),
        pane_pid: None,
        pane_process_start: None,
        hosted_agent_kind: None,
        hosted_agent_process_start: None,
        resumed_session_id: None,
        elevated_agent: None,
        first_seen_at_ms: None,
    }
}

fn pane_in_view(raw: &str, command: &str, view: &str) -> PaneRef {
    let mut pane = pane(raw, command);
    pane.view_id = Some(view.to_owned());
    pane
}

/// An own view whose working set is `working`, mirroring what
/// `SidebarOwnView::from_frame` derives from the live pane frame.
fn own_view(working: &[&PaneId]) -> crate::store::snapshot::SidebarOwnView {
    crate::store::snapshot::SidebarOwnView {
        sibling_count: working.len(),
        working_pane_ids: working.iter().map(|&pane_id| pane_id.clone()).collect(),
        own_view_is_daemon: false,
    }
}

fn pulled(panes: Vec<PaneRef>, produced_at_ms: u64) -> SidebarSnapshot {
    let mut snapshot = SidebarSnapshot::build_with_agents(ws(), Vec::new(), jiff::Timestamp::now())
        .with_project_root(Some(std::path::PathBuf::from("/repo/main")))
        .with_live_panes(panes, None);
    snapshot.panes_produced_at_ms = Some(produced_at_ms);
    snapshot
}

fn append(store: &mut EventStore, sent_at_ms: u64, event: SidebarEvent) {
    store.append(event, sent_at_ms, sent_at_ms);
}

fn anchor(pane_id: PaneId, stamp_ms: u64) -> FocusAnchor {
    FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".to_owned(),
        pane_id,
        origin: crate::mux::focus_anchor::FocusOrigin::User,
        repair_generation: None,
        input_at_ms: None,
        issued_at_ms: stamp_ms,
        applied_at_ms: Some(stamp_ms),
        state: crate::mux::focus_anchor::FocusIntentState::Applied,
        pre_action: Vec::new(),
        source_pane: None,
        placement: None,
        order: None,
    }
}

fn intent(pane_id: PaneId, stamp_ms: u64) -> FocusPresentation {
    FocusPresentation::Target(Box::new(anchor(pane_id, stamp_ms)))
}

fn row_ids(snapshot: &SidebarSnapshot) -> Vec<String> {
    snapshot
        .worktree_groups
        .iter()
        .flat_map(|group| group.rows.iter().map(|row| row.id.clone()))
        .collect()
}

#[test]
fn owned_pull_retains_a_baseline_only_while_fusion_is_active() {
    let snapshot = pulled(vec![pane("terminal_1", "zsh")], 10);
    let empty = EventStore::default();
    let (moved, baseline, focus_event_sent_at_ms) = fuse_owned(snapshot, empty, None, 11);
    assert!(baseline.is_none());
    assert_eq!(focus_event_sent_at_ms, None);
    assert_eq!(row_ids(&moved).len(), 1);

    let mut events = EventStore::default();
    append(
        &mut events,
        12,
        SidebarEvent::CommandChanged {
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_1"),
            command: "claude".to_owned(),
        },
    );
    let (fused, baseline, focus_event_sent_at_ms) = fuse_owned(moved, events, None, 12);
    assert_eq!(
        fused.worktree_groups[0].rows[0]
            .pane
            .as_ref()
            .and_then(|pane| pane.command.as_deref()),
        Some("claude")
    );
    assert!(baseline.is_some());
    assert_eq!(focus_event_sent_at_ms, None);
}

#[test]
fn pane_closed_newer_than_pull_removes_row_and_clears_focus() {
    let focused = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let mut snapshot = pulled(vec![pane("terminal_1", "zsh")], 10);
    snapshot.focused_pane = Some(focused.clone());
    let mut store = EventStore::default();
    append(
        &mut store,
        11,
        SidebarEvent::PaneClosed { pane_id: focused },
    );

    let (fused, _, _) = fuse_owned(snapshot, store, None, 11);
    assert!(row_ids(&fused).is_empty());
    assert_eq!(fused.focused_pane, None);
}

#[test]
fn pull_newer_than_event_supersedes_it() {
    let snapshot = pulled(vec![pane("terminal_1", "zsh")], 20);
    let mut store = EventStore::default();
    append(
        &mut store,
        19,
        SidebarEvent::PaneClosed {
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_1"),
        },
    );

    assert_eq!(
        row_ids(&fuse_owned(snapshot, store, None, 20).0),
        vec!["zellij:terminal_1"]
    );
}

#[test]
fn observed_at_not_publish_time_supersedes_focus_events() {
    let first = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let active = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let mut snapshot = pulled(
        vec![pane("terminal_1", "zsh"), pane("terminal_2", "zsh")],
        20,
    );
    snapshot.panes_observed_at_ms = Some(10);
    snapshot.focused_pane = Some(first.clone());
    let mut store = EventStore::default();
    append(
        &mut store,
        15,
        SidebarEvent::FocusChanged {
            focused: vec![active.clone()],
            unfocused: vec![first],
        },
    );

    let (fused, _, _) = fuse_owned(snapshot, store, None, 21);
    assert_eq!(fused.focused_pane, Some(active));
}

#[test]
fn carried_pane_close_older_than_pull_deletes_the_card() {
    let carried = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let mut snapshot = pulled(vec![pane("terminal_1", "zsh")], 20);
    snapshot.truth_degraded = Some(crate::store::snapshot::TruthNotice {
        carried: 1,
        since_ms: 10,
        pane_ids: vec![carried.clone()],
    });
    let mut store = EventStore::default();
    append(
        &mut store,
        19,
        SidebarEvent::PaneClosed {
            pane_id: carried.clone(),
        },
    );

    let (fused, _, _) = fuse_owned(snapshot, store, None, 20);
    assert!(row_ids(&fused).is_empty());
    assert_eq!(fused.truth_degraded, None);
}

#[test]
fn command_events_repeating_the_pane_command_leave_the_row_as_pulled() {
    use crate::store::snapshot::{AgentCard, RowCard};
    let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    for (command, wired) in [("claude", true), ("zsh", false)] {
        let mut live = pane("terminal_1", command);
        live.pane_process_start = Some(jiff::Timestamp::UNIX_EPOCH);
        let mut snapshot = pulled(vec![live], 10);
        if wired {
            snapshot.wired_kinds = vec!["claude".to_owned()];
            snapshot.rows_mut().next().unwrap().card =
                RowCard::Agent(std::sync::Arc::new(AgentCard {
                    due_messages: 3,
                    ..Default::default()
                }));
        }
        let before = snapshot.rows().next().unwrap().clone();
        let mut events = EventStore::default();
        append(
            &mut events,
            11,
            SidebarEvent::CommandChanged {
                pane_id: pane_id.clone(),
                command: command.to_owned(),
            },
        );
        let (fused, _, _) = fuse_owned(snapshot, events, None, 11);
        assert_eq!(fused.rows().next().unwrap(), &before, "{command}");
    }
}

#[test]
fn command_events_keep_an_idle_agent_row_whole_within_its_kind() {
    use crate::store::snapshot::RowCard;
    let mut live = pane("terminal_1", "claude");
    live.pane_process_start = Some(jiff::Timestamp::UNIX_EPOCH);
    let mut snapshot = pulled(vec![live], 10);
    snapshot.wired_kinds = vec!["claude".to_owned()];
    let row = snapshot.rows_mut().next().unwrap();
    assert_eq!(row.name, "claude");
    row.inactive = true;
    row.archived = true;
    row.attention_score = 1_234;
    row.last_activity = jiff::Timestamp::UNIX_EPOCH;
    row.card = RowCard::Agent(std::sync::Arc::new(crate::store::snapshot::AgentCard {
        context_severity: Some(crate::agents::ContextSeverity::Amber),
        ..Default::default()
    }));
    let before = row.clone();
    let command = "claude --resume abc";
    let mut events = EventStore::default();
    append(
        &mut events,
        11,
        SidebarEvent::CommandChanged {
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_1"),
            command: command.to_owned(),
        },
    );
    let (fused, _, _) = fuse_owned(snapshot, events, None, 11);
    let row = fused.rows().next().unwrap();
    let mut expected = before.clone();
    let pane = expected.pane.as_mut().unwrap();
    pane.command = Some(command.to_owned());
    pane.pane_process_start = None;
    assert_eq!(row, &expected);
    let (RowCard::Agent(card), RowCard::Agent(prior)) = (&row.card, &before.card) else {
        panic!("both rows are agent rows");
    };
    assert!(std::sync::Arc::ptr_eq(card, prior));
}

#[test]
fn command_events_start_another_kinds_agent_without_the_due_count() {
    use crate::store::snapshot::{AgentCard, RowCard};
    let mut snapshot = pulled(vec![pane("terminal_1", "claude")], 10);
    snapshot.wired_kinds = vec!["claude".to_owned(), "codex".to_owned()];
    let row = snapshot.rows_mut().next().unwrap();
    row.id = "session-plain".to_owned();
    row.card = RowCard::Agent(std::sync::Arc::new(AgentCard {
        handle: Some("plain".to_owned()),
        due_messages: 3,
        ..Default::default()
    }));
    let mut events = EventStore::default();
    append(
        &mut events,
        11,
        SidebarEvent::CommandChanged {
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_1"),
            command: "codex --quiet".to_owned(),
        },
    );
    let (fused, _, _) = fuse_owned(snapshot, events, None, 11);
    let row = fused.rows().next().unwrap();
    assert_eq!(
        (
            row.name.as_str(),
            row.as_agent().map(|card| card.due_messages)
        ),
        ("codex", Some(0))
    );
}

#[test]
fn command_events_keep_a_manual_unread_mark_only_on_the_same_agent_row() {
    let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    // (bound card, new command, unread after): a sessionless idle row keyed by
    // pane id keeps its mark across a wired command, a shell rebuild drops it,
    // and a bound card rebuilt into the pane's idle row is a new tenant.
    for (bound, command, unread) in [
        (false, "claude", true),
        (false, "codex --quiet", true),
        (false, "zsh", false),
        (true, "codex --quiet", false),
    ] {
        let mut snapshot = pulled(vec![pane("terminal_1", "claude")], 10);
        snapshot.wired_kinds = vec!["claude".to_owned(), "codex".to_owned()];
        let row = snapshot.rows_mut().next().unwrap();
        assert_eq!(row.id, pane_id.as_str());
        row.name = "claude".to_owned();
        row.card = crate::store::snapshot::RowCard::Agent(Default::default());
        row.unread = true;
        if bound {
            row.id = "session-plain".to_owned();
        }
        let mut events = EventStore::default();
        append(
            &mut events,
            11,
            SidebarEvent::CommandChanged {
                pane_id: pane_id.clone(),
                command: command.to_owned(),
            },
        );
        let (fused, _, _) = fuse_owned(snapshot, events, None, 11);
        let row = fused.rows().next().unwrap();
        assert_eq!(row.pane.as_ref().unwrap().command.as_deref(), Some(command));
        assert_eq!(row.unread, unread, "bound={bound} command={command}");
    }
}

#[test]
fn bare_rimz_command_events_wait_for_pulled_argv_without_deferring_other_commands() {
    let actual = [false, true].map(|agent_before| {
        let mut live = pane("%1", "bash");
        live.pane_id = PaneId::from_parts(MuxName::Tmux, "%1");
        let mut snapshot = pulled(vec![live], 10);
        if agent_before {
            let row = snapshot.rows_mut().next().unwrap();
            row.id = "session-plain".to_owned();
            row.name = "claude".to_owned();
            row.card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::new(
                crate::store::snapshot::AgentCard {
                    handle: Some("plain".to_owned()),
                    ..Default::default()
                },
            ));
        }
        let before = snapshot.rows().next().unwrap().clone();
        let mut events = EventStore::default();
        append(
            &mut events,
            11,
            SidebarEvent::CommandChanged {
                pane_id: PaneId::from_parts(MuxName::Tmux, "%1"),
                command: "rimz".to_owned(),
            },
        );
        let (fused, _, _) = fuse_owned(snapshot, events, None, 11);
        let after = fused.rows().next().unwrap().clone();
        (after, before)
    });
    assert_eq!(
        actual.clone().map(|(after, _)| after),
        actual.map(|(_, before)| before)
    );

    for (mux, raw) in [(MuxName::Tmux, "%1"), (MuxName::Zellij, "terminal_1")] {
        let mut live = pane(raw, "bash");
        live.pane_id = PaneId::from_parts(mux, raw);
        let pane_id = live.pane_id.clone();
        let snapshot = pulled(vec![live], 10);
        let mut events = EventStore::default();
        append(
            &mut events,
            11,
            SidebarEvent::CommandChanged {
                pane_id,
                command: "vim".to_owned(),
            },
        );
        let (fused, _, _) = fuse_owned(snapshot, events, None, 11);
        assert_eq!(fused.rows().next().unwrap().name, "vim", "{mux:?}");
    }
}

#[test]
fn command_events_keep_bound_same_kind_agent_card() {
    let mut snapshot = pulled(vec![pane("terminal_1", "claude")], 10);
    snapshot.wired_kinds = vec!["claude".to_owned(), "codex".to_owned()];
    let now = snapshot.now;
    let row = snapshot.rows_mut().next().unwrap();
    row.id = "session-plain".to_owned();
    row.name = "claude".to_owned();
    row.attention_at_ms = Some(2_000);
    row.card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::new(
        crate::store::snapshot::AgentCard {
            handle: Some("plain".to_owned()),
            registered_at: Some(now),
            ..Default::default()
        },
    ));
    let before = snapshot.rows().next().unwrap().clone();
    let command = "rimz agents exec claude --worktree-path /repo/main";
    let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let mut events = EventStore::default();
    append(
        &mut events,
        11,
        SidebarEvent::CommandChanged {
            pane_id: pane_id.clone(),
            command: command.to_owned(),
        },
    );
    let (fused, _, _) = fuse_owned(snapshot, events, None, 11);
    let row = fused.rows().next().unwrap();
    assert_eq!(
        row.as_agent()
            .unwrap()
            .handle
            .as_deref()
            .unwrap_or(&row.name),
        "plain"
    );
    assert_eq!(
        (&row.id, &row.name, &row.card),
        (&before.id, &before.name, &before.card)
    );
    assert_eq!(row.attention_at_ms, before.attention_at_ms);
    assert_eq!(row.pane.as_ref().unwrap().command.as_deref(), Some(command));

    for (command, name, is_agent) in [("codex --quiet", "codex", true), ("zsh", "zsh", false)] {
        let mut events = EventStore::default();
        append(
            &mut events,
            12,
            SidebarEvent::CommandChanged {
                pane_id: pane_id.clone(),
                command: command.to_owned(),
            },
        );
        let (changed, _, _) = fuse_owned(fused.clone(), events, None, 12);
        let row = changed.rows().next().unwrap();
        assert_eq!(row.id, pane_id.as_str());
        assert_eq!(
            (row.name.as_str(), row.is_agent(), row.attention_at_ms),
            (name, is_agent, Some(2_000)),
            "{command}"
        );
    }
}

#[test]
fn command_events_keep_pane_slots_and_preserve_process_sinks() {
    for agent_before in [false, true] {
        let mut pane = pane("terminal_1", "zsh");
        pane.first_seen_at_ms = Some(1_000);
        let mut snapshot = pulled(vec![pane], 10);
        let row = &mut std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )[0];
        row.attention_at_ms = Some(9_000);
        row.inactive = true;
        row.archived = true;
        if agent_before {
            row.card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::new(
                crate::store::snapshot::AgentCard::default(),
            ));
        } else {
            let card = row.as_process_mut().unwrap();
            (card.rss_kb, card.cpu_pct, card.io_bps) = (Some(4_096), Some(55), Some(1_024));
        }
        let mut events = EventStore::default();
        append(
            &mut events,
            11,
            SidebarEvent::CommandChanged {
                pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_1"),
                command: "cargo build".to_owned(),
            },
        );
        let (fused, _, _) = fuse_owned(snapshot, events, None, 11);
        let row = fused.rows().next().unwrap();
        assert_eq!(row.id, "zellij:terminal_1");
        assert_eq!(row.name, "cargo");
        assert!(row.process_is_busy());
        let card = row.as_process().unwrap();
        assert_eq!((card.rss_kb, card.cpu_pct, card.io_bps), (None, None, None));
        assert_eq!(
            (row.attention_at_ms, row.inactive, row.archived),
            (Some(9_000), true, true),
            "agent exit={agent_before}"
        );
    }

    let actual = [false, true].map(|cooled| {
        let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_1");
        let mut snapshot = pulled(
            vec![pane("terminal_1", "zsh"), pane("terminal_2", "zsh")],
            10,
        );
        snapshot.wired_kinds = vec!["claude".to_owned()];
        for row in snapshot.rows_mut() {
            row.attention_at_ms = Some(if row.id == pane_id.as_str() {
                2_000
            } else {
                1_000
            });
            row.inactive = cooled;
            row.archived = cooled;
        }
        snapshot.sort_groups_for_presentation();
        let position = |snapshot: &SidebarSnapshot| {
            snapshot.rows().position(|row| {
                row.pane
                    .as_ref()
                    .is_some_and(|pane| pane.pane_id == pane_id)
            })
        };
        let before = position(&snapshot);
        let mut events = EventStore::default();
        append(
            &mut events,
            11,
            SidebarEvent::CommandChanged {
                pane_id: pane_id.clone(),
                command: "claude".to_owned(),
            },
        );
        let (mut fused, _, _) = fuse_owned(snapshot, events, None, 11);
        fused.sort_groups_for_presentation();
        let row = fused.row_owning_pane(&pane_id).unwrap();
        (
            before,
            position(&fused),
            row.is_agent(),
            row.attention_at_ms,
            row.inactive,
            row.archived,
        )
    });
    assert_eq!(
        actual,
        [(Some(0), Some(0), true, Some(2_000), false, false); 2]
    );
}

#[test]
fn command_overlay_keeps_tracking_note_only_for_an_agent_and_process_sinks_for_both() {
    let note = crate::agents::NotTracked {
        reason: crate::agents::NotTrackedReason::HooksBlocked,
        fix: "enable hooks, then restart".to_owned(),
    };
    let actual: Vec<_> = ["codex --quiet", "zsh"]
        .into_iter()
        .map(|command| {
            let live = pane("terminal_1", "codex");
            let pane_id = live.pane_id.clone();
            let mut snapshot = pulled(vec![live], 10);
            snapshot.wired_kinds = vec!["codex".to_owned()];
            snapshot
                .untracked_kinds
                .insert("codex".to_owned(), note.clone());
            let row = &mut std::sync::Arc::make_mut(
                &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
            )[0];
            row.inactive = true;
            row.archived = true;
            row.as_process_mut().unwrap().not_tracked = Some(note.clone());
            let mut events = EventStore::default();
            append(
                &mut events,
                11,
                SidebarEvent::CommandChanged {
                    pane_id: pane_id.clone(),
                    command: command.to_owned(),
                },
            );
            let (fused, _, _) = fuse_owned(snapshot, events, None, 11);
            let row = fused.row_owning_pane(&pane_id).unwrap();
            (
                row.is_process(),
                row.as_process().and_then(|card| card.not_tracked.clone()),
                row.inactive,
                row.archived,
            )
        })
        .collect();
    assert_eq!(
        actual,
        [(true, Some(note), true, true), (true, None, true, true)]
    );
}

#[test]
fn command_events_start_an_agent_on_a_process_pane_awake_with_the_pane_unread_mark() {
    let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let mut snapshot = pulled(vec![pane("terminal_1", "zsh")], 10);
    snapshot.wired_kinds = vec!["claude".to_owned()];
    let row = snapshot.rows_mut().next().unwrap();
    assert!(row.is_process());
    row.unread = true;
    row.inactive = true;
    row.archived = true;
    row.attention_at_ms = Some(9_000);
    let mut events = EventStore::default();
    append(
        &mut events,
        11,
        SidebarEvent::CommandChanged {
            pane_id: pane_id.clone(),
            command: "claude".to_owned(),
        },
    );
    let (fused, _, _) = fuse_owned(snapshot, events, None, 11);
    let row = fused.rows().next().unwrap();
    assert_eq!(
        (
            row.id.as_str(),
            row.name.as_str(),
            row.is_agent(),
            row.unread,
            row.inactive,
            row.archived,
            row.attention_at_ms,
        ),
        (
            pane_id.as_str(),
            "claude",
            true,
            true,
            false,
            false,
            Some(9_000)
        )
    );
}

#[test]
fn command_events_projecting_nothing_keep_the_row_and_set_the_pane_command() {
    let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    // Prior rows: a shell, launch plumbing, and Zellij's unbound agent row.
    for prior in [
        "zsh",
        "rimz agents exec claude --worktree-path /repo/main",
        "claude",
    ] {
        let mut live = pane("terminal_1", prior);
        live.pane_process_start = Some(jiff::Timestamp::UNIX_EPOCH);
        let mut snapshot = pulled(vec![live], 10);
        snapshot.wired_kinds = vec!["claude".to_owned()];
        let row = snapshot.rows_mut().next().unwrap();
        if prior == "claude" {
            row.card = crate::store::snapshot::RowCard::Agent(Default::default());
        }
        row.unread = true;
        row.attention_score = 7;
        let before = row.clone();
        let mut events = EventStore::default();
        append(
            &mut events,
            11,
            SidebarEvent::CommandChanged {
                pane_id: pane_id.clone(),
                command: String::new(),
            },
        );
        let (fused, _, _) = fuse_owned(snapshot, events, None, 11);
        let mut expected = before;
        let pane = expected.pane.as_mut().unwrap();
        pane.command = Some(String::new());
        pane.pane_process_start = None;
        assert_eq!(fused.rows().next().unwrap(), &expected, "{prior}");
    }
}

#[test]
fn command_events_keep_the_plumbing_worktree_when_the_new_tenant_has_none() {
    let mut live = pane(
        "terminal_1",
        "rimz agents exec claude --worktree-path /repo/feature",
    );
    live.cwd = None;
    let snapshot = pulled(vec![live], 10);
    assert_eq!(
        snapshot.rows().next().unwrap().worktree_path.as_deref(),
        Some("/repo/feature")
    );
    let mut events = EventStore::default();
    append(
        &mut events,
        11,
        SidebarEvent::CommandChanged {
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_1"),
            command: "cargo build".to_owned(),
        },
    );
    let (fused, _, _) = fuse_owned(snapshot, events, None, 11);
    let row = fused.rows().next().unwrap();
    assert_eq!(
        (row.name.as_str(), row.worktree_path.as_deref()),
        ("cargo", Some("/repo/feature"))
    );
}

#[test]
fn pane_opened_event_without_frame_does_not_create_a_card() {
    let snapshot = pulled(Vec::new(), 10);
    let mut store = EventStore::default();
    append(
        &mut store,
        11,
        SidebarEvent::PaneOpened {
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_7"),
            command: Some("zsh".to_owned()),
        },
    );

    let (fused, _, _) = fuse_owned(snapshot, store, None, 11);
    assert!(row_ids(&fused).is_empty());
}

#[test]
fn latest_single_focus_event_sets_register_and_viewed_pane() {
    let first = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let active = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let mut snapshot = pulled(
        vec![pane("terminal_1", "zsh"), pane("terminal_2", "zsh")],
        10,
    );
    snapshot.own_view = Some(own_view(&[&first, &active]));
    let mut store = EventStore::default();
    append(
        &mut store,
        11,
        SidebarEvent::FocusChanged {
            focused: vec![first.clone()],
            unfocused: Vec::new(),
        },
    );
    append(
        &mut store,
        12,
        SidebarEvent::FocusChanged {
            focused: vec![active.clone()],
            unfocused: vec![first],
        },
    );

    let (fused, _, focus_event_sent_at_ms) = fuse_owned(snapshot, store, None, 12);
    assert_eq!(fused.focused_pane, Some(active.clone()));
    assert!(fused.viewed_panes.contains(&active));
    assert_eq!(focus_event_sent_at_ms, Some(12));
}

#[test]
fn ambiguous_focus_event_does_not_change_session_register() {
    let first = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let second = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let foreign = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    let mut snapshot = pulled(
        vec![
            pane("terminal_1", "zsh"),
            pane("terminal_2", "zsh"),
            pane_in_view("terminal_9", "zsh", "tab_2"),
        ],
        10,
    );
    snapshot.focused_pane = Some(first.clone());
    let mut store = EventStore::default();
    append(
        &mut store,
        11,
        SidebarEvent::FocusChanged {
            focused: vec![second.clone(), foreign.clone()],
            unfocused: Vec::new(),
        },
    );

    let (fused, _, _) = fuse_owned(snapshot, store, None, 11);
    assert_eq!(fused.focused_pane, Some(first));
    assert!(!fused.viewed_panes.contains(&second));
    assert!(!fused.viewed_panes.contains(&foreign));
}

#[test]
fn pending_intent_overrides_newer_pulled_focus() {
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let observed = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let mut snapshot = pulled(
        vec![pane("terminal_1", "zsh"), pane("terminal_2", "zsh")],
        12,
    );
    snapshot.panes_observed_at_ms = Some(12);
    snapshot.focused_pane = Some(observed.clone());
    snapshot.viewed_panes = vec![observed.clone()];

    let (fused, _, _) = fuse_owned(
        snapshot,
        EventStore::default(),
        Some(&intent(target.clone(), 11)),
        12,
    );

    assert_eq!(fused.focused_pane, Some(target.clone()));
    assert_eq!(fused.viewed_panes, vec![observed, target]);
}

#[test]
fn pending_intent_overrides_newer_focus_event() {
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let observed = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let snapshot = pulled(
        vec![pane("terminal_1", "zsh"), pane("terminal_2", "zsh")],
        10,
    );
    let mut store = EventStore::default();
    append(
        &mut store,
        12,
        SidebarEvent::FocusChanged {
            focused: vec![observed],
            unfocused: Vec::new(),
        },
    );

    let (fused, _, _) = fuse_owned(snapshot, store, Some(&intent(target.clone(), 11)), 12);

    assert_eq!(fused.focused_pane, Some(target));
}

#[test]
fn pending_intent_without_a_row_does_not_override() {
    let observed = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let missing = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    let mut snapshot = pulled(vec![pane("terminal_1", "zsh")], 10);
    snapshot.focused_pane = Some(observed.clone());

    let (fused, _, _) = fuse_owned(
        snapshot,
        EventStore::default(),
        Some(&intent(missing, 11)),
        11,
    );

    assert_eq!(fused.focused_pane, Some(observed));
}

#[test]
fn pending_child_intent_overrides_parent_focus() {
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let mut snapshot = pulled(vec![pane("terminal_1", "zsh")], 10);
    snapshot.focused_pane = Some(PaneId::from_parts(MuxName::Zellij, "terminal_1"));
    let row = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0];
    row.card = crate::store::snapshot::RowCard::Agent(std::sync::Arc::default());
    row.as_agent_mut().unwrap().sub_agents.push(
        serde_json::from_value(serde_json::json!({
            "id": "child", "kind": "claude", "name": "explorer", "status": "running",
            "last_activity": snapshot.now, "pane": target,
        }))
        .unwrap(),
    );
    let (fused, _, _) = fuse_owned(
        snapshot,
        EventStore::default(),
        Some(&intent(target.clone(), 11)),
        11,
    );
    assert_eq!(fused.focused_pane, Some(target));
}

#[test]
fn observed_pulled_focus_confirms_intent() {
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let mut snapshot = pulled(vec![pane("terminal_1", "zsh")], 12);
    snapshot.panes_observed_at_ms = Some(12);
    snapshot.focused_pane = Some(target.clone());
    snapshot.client_views = vec![crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(1),
        pane_id: target.clone(),
    }];

    assert!(focus_intent_confirmed(
        &snapshot,
        &EventStore::default(),
        &anchor(target, 11),
        12,
    ));
}

#[test]
fn held_session_register_does_not_confirm_intent_without_a_client_observation() {
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let mut snapshot = pulled(vec![pane("terminal_1", "zsh")], 12);
    snapshot.panes_observed_at_ms = Some(12);
    snapshot.focused_pane = Some(target.clone());

    assert!(!focus_intent_confirmed(
        &snapshot,
        &EventStore::default(),
        &anchor(target, 11),
        12,
    ));
}

#[test]
fn observed_single_focus_event_confirms_intent() {
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let snapshot = pulled(vec![pane("terminal_1", "zsh")], 10);
    let mut store = EventStore::default();
    append(
        &mut store,
        12,
        SidebarEvent::FocusChanged {
            focused: vec![target.clone()],
            unfocused: Vec::new(),
        },
    );

    assert!(focus_intent_confirmed(
        &snapshot,
        &store,
        &anchor(target, 11),
        12,
    ));
}

#[test]
fn different_or_older_focus_evidence_does_not_confirm_intent() {
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let other = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let mut snapshot = pulled(
        vec![pane("terminal_1", "zsh"), pane("terminal_2", "zsh")],
        10,
    );
    snapshot.panes_observed_at_ms = Some(12);
    snapshot.focused_pane = Some(other);
    let mut store = EventStore::default();
    append(
        &mut store,
        10,
        SidebarEvent::FocusChanged {
            focused: vec![target.clone()],
            unfocused: Vec::new(),
        },
    );

    assert!(!focus_intent_confirmed(
        &snapshot,
        &store,
        &anchor(target, 11),
        12,
    ));
}

#[test]
fn multi_pane_focus_dump_does_not_confirm_intent() {
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let other = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let snapshot = pulled(
        vec![pane("terminal_1", "zsh"), pane("terminal_2", "zsh")],
        10,
    );
    let mut store = EventStore::default();
    append(
        &mut store,
        12,
        SidebarEvent::FocusChanged {
            focused: vec![target.clone(), other],
            unfocused: Vec::new(),
        },
    );

    assert!(!focus_intent_confirmed(
        &snapshot,
        &store,
        &anchor(target, 11),
        12,
    ));
}

#[test]
fn source_routed_focus_intent_confirms_without_clientless_events() {
    let sidebar = PaneId::from_parts(MuxName::Zellij, "terminal_0");
    let target = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let other = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let third = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let view = |id: u32, pane: &PaneId| crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Zellij(id),
        pane_id: pane.clone(),
    };

    let mut source_routed = anchor(target.clone(), 11);
    source_routed.source_pane = Some(sidebar.clone());
    source_routed.pre_action = vec![view(1, &other), view(2, &third)];

    // Two-client room with lagged work-pane cache: clicker moves to target while unrelated
    // client stays elsewhere (and a third joins). Source-routed confirms, unrouted does not.
    let mut moved = pulled(
        vec![
            pane("terminal_1", "zsh"),
            pane("terminal_2", "zsh"),
            pane("terminal_3", "zsh"),
        ],
        12,
    );
    moved.pane_session_name = Some("rimz-test".to_owned());
    moved.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    moved.panes_observed_at_ms = Some(12);
    moved.client_views = vec![view(1, &target), view(2, &third), view(3, &other)];
    assert!(focus_intent_confirmed(
        &moved,
        &EventStore::default(),
        &source_routed,
        12,
    ));
    assert!(!focus_intent_confirmed(
        &moved,
        &EventStore::default(),
        &anchor(target.clone(), 11),
        12,
    ));

    // Bystander already on target while clicker remains on source sidebar must NOT confirm.
    let mut bystander_on_target = source_routed.clone();
    bystander_on_target.pre_action = vec![view(1, &sidebar), view(2, &target)];
    let mut missed = moved.clone();
    missed.client_views = vec![view(1, &sidebar), view(2, &target)];
    assert!(!focus_intent_confirmed(
        &missed,
        &EventStore::default(),
        &bystander_on_target,
        12,
    ));

    // Client-less singleton FocusChanged confirms unrouted anchors, NOT source-routed ones.
    let mut stale = pulled(vec![pane("terminal_1", "zsh")], 10);
    stale.presence = Some(crate::store::snapshot::SidebarPresence::Active);
    let mut store = EventStore::default();
    append(
        &mut store,
        12,
        SidebarEvent::FocusChanged {
            focused: vec![target.clone()],
            unfocused: Vec::new(),
        },
    );
    assert!(!focus_intent_confirmed(&stale, &store, &source_routed, 12));
    assert!(focus_intent_confirmed(
        &stale,
        &store,
        &anchor(target, 11),
        12,
    ));
}
