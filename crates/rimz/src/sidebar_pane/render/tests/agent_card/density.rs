use super::*;

use crate::config::CardDensityMode;
use crate::sidebar_pane::render::sections::SelectionReach;
use crate::sidebar_pane::render::theme::Component;
use crate::store::snapshot::CacheClock;

#[test]
fn fresh_team_stays_thin_for_live_and_held_selection() {
    let snapshot = snapshot_with(
        ["first", "second", "third"]
            .into_iter()
            .map(|name| {
                let mut member = density_agent(name, name, AgentStatus::Idle, None, 0);
                member.team = Some("crew".into());
                member
            })
            .collect(),
    );
    for width in [32, 46] {
        let mut ui = selected_ui();
        let pane_ui = UiState::default();
        let screen =
            snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, width, 24);
        assert_eq!(screen.matches("0%").count(), 0, "{screen}");
        assert_snapshot(&format!("fresh_team_{width}"), screen);
        ui.freeze = Some(LayoutFreeze {
            frozen: Default::default(),
            armed_ms: fixed_now().as_millisecond(),
        });
        ui.held_expansions
            .insert(snapshot.rows().next().unwrap().id.clone());
        ui.selected_index = Some(1);
        let screen =
            snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, width, 24);
        assert_eq!(screen.matches("0%").count(), 0, "{screen}");
        assert_snapshot(&format!("fresh_team_held_{width}"), screen);
    }
}

#[test]
fn held_reach_is_distinct_and_live_selection_wins() {
    let snapshot = snapshot_with(vec![density_agent(
        "fresh",
        "claude",
        AgentStatus::Idle,
        None,
        0,
    )]);
    let ui = selected_ui();
    let roster = ui.visible_roster(&snapshot);
    let group = &roster.groups()[0];
    let held = [roster.row(0).unwrap().id.clone()].into();
    for (selected, expected) in [
        (Some(0), SelectionReach::Selected),
        (None, SelectionReach::Held),
    ] {
        let reach = sections::row_selection_reach(&roster, group, 0, selected, &held);
        assert_eq!(reach, expected);
    }
}

#[test]
fn held_reach_opens_delegation_by_default() {
    let mut snapshot = snapshot_with(vec![density_agent(
        "fresh",
        "claude",
        AgentStatus::Idle,
        None,
        0,
    )]);
    let resolve = |snapshot: &SidebarSnapshot| {
        sections::CardExpansion::resolve(
            &Default::default(),
            &Default::default(),
            CardDensityMode::Auto,
            snapshot.rows().next().unwrap(),
            SelectionReach::Held,
            snapshot.now,
        )
        .delegation
    };
    // Nothing to count leaves the section closed whatever opens the card.
    assert!(!resolve(&snapshot));
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)
        [0]
    .as_agent_mut()
    .unwrap()
    .background_shells
    .push(crate::agents::BackgroundShell {
        id: "b1".to_owned(),
        command: Some("cargo test".to_owned()),
        description: None,
        started_at: snapshot.now,
    });
    assert!(resolve(&snapshot));
}

#[test]
fn stale_cards_shrink_only_unread_free_resting_history() {
    let mut snapshot = snapshot_with(vec![density_agent(
        "old",
        "claude",
        AgentStatus::Success,
        Some("try the arena cap idea"),
        40,
    )]);
    let theme = Theme::fixed(false);
    let mut row = snapshot.worktree_groups[0].rows[0].clone();
    row.last_activity = fixed_now() - Duration::from_secs(172800);
    row.unread = false;
    row.as_agent_mut().unwrap().delegated_cost_usd = Some(3.10);
    *snapshot.rows_mut().next().unwrap() = row.clone();
    for width in [36, 70] {
        let lines = group_lines_at_width(&snapshot, &theme, usize::MAX, width);
        assert!(
            !lines.iter().any(|line| line.to_string().contains('▣')),
            "old history has no meter at {width}"
        );
        let text = lines
            .iter()
            .find(|line| line.to_string().contains("claude"))
            .unwrap()
            .to_string();
        assert!(text.contains("try the"), "{text}");
        assert!(text.contains(" 2d  ") && text.ends_with("$3.10 "), "{text}");
        assert_snapshot(
            if width == 36 {
                "stale_card_narrow"
            } else {
                "stale_card_wide"
            },
            line_texts(&lines).join("\n"),
        );
    }
    for status in [
        AgentStatus::Running,
        AgentStatus::Waiting,
        AgentStatus::Failed,
        AgentStatus::Paused,
        AgentStatus::Sleeping,
        AgentStatus::Idle,
        AgentStatus::Success,
    ] {
        row.as_agent_mut().unwrap().status = status;
        for unread in [false, true] {
            row.unread = unread;
            for density in [
                CardDensityMode::Auto,
                CardDensityMode::Compact,
                CardDensityMode::Expanded,
            ] {
                snapshot.theme.display.card_density = density;
                for reach in [
                    SelectionReach::Unreached,
                    SelectionReach::Selected,
                    SelectionReach::Held,
                ] {
                    *snapshot.rows_mut().next().unwrap() = row.clone();
                    let rolls = CostRolls::default();
                    let mut ctx = test_row_ctx(&snapshot, &theme, 70, usize::MAX, 0, &rolls);
                    let held = [row.id.clone()].into();
                    if reach == SelectionReach::Selected {
                        ctx.selected_index = Some(0);
                    }
                    if reach == SelectionReach::Held {
                        ctx.held_expansions = &held;
                    }
                    let lines =
                        worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None).lines;
                    let stale = !unread
                        && matches!(status, AgentStatus::Idle | AgentStatus::Success)
                        && density != CardDensityMode::Expanded
                        && reach == SelectionReach::Unreached;
                    let identity = lines
                        .iter()
                        .find(|line| line.to_string().contains("claude"))
                        .unwrap();
                    assert_eq!(
                        identity.to_string().contains("try the arena"),
                        stale,
                        "{status:?} {unread} {density:?} {reach:?}"
                    );
                }
            }
        }
    }
    row.unread = false;
    *snapshot.rows_mut().next().unwrap() = row;
    snapshot.theme.display.card_density = CardDensityMode::Auto;
    snapshot.theme.display.stale_after_secs = 0;
    let lines = group_lines(&snapshot, &theme, usize::MAX);
    let identity = lines
        .iter()
        .find(|line| line.to_string().contains("claude"))
        .unwrap();
    assert!(
        !identity.to_string().contains("try the arena"),
        "zero disables shrinking"
    );
}

#[test]
fn stale_age_keeps_its_column_across_costs_and_widths() {
    let theme = Theme::fixed(false);
    for (days, label) in [(2, "2d"), (12, "12d")] {
        for (cost, cost_label, age_inset) in [
            (Some(0.89), Some("$0.89"), 8),
            (Some(10.41), Some("$10.41"), 8),
            (Some(128.40), Some("$128.40"), 9),
            (Some(1234.56), Some("$1,234.56"), 11),
            (None, None, 8),
            (Some(0.004), None, 8),
        ] {
            let mut snapshot = snapshot_with(vec![density_agent(
                "old",
                "claude",
                AgentStatus::Success,
                Some(
                    "a long description that must clip even on the widest stale card in this test",
                ),
                40,
            )]);
            let row = snapshot.rows_mut().next().unwrap();
            row.last_activity = fixed_now() - Duration::from_secs(days * 86400);
            row.unread = false;
            row.as_agent_mut().unwrap().delegated_cost_usd = cost;
            row.as_agent_mut().unwrap().due_messages = 3;
            let pane = row.pane.as_ref().unwrap().pane_id.clone();
            snapshot
                .typing_until
                .insert(pane, snapshot.now + Duration::from_secs(30));
            for width in [26, 36, 70] {
                let lines = group_lines_at_width(&snapshot, &theme, usize::MAX, width);
                assert_eq!(lines.len(), 2, "one header and one stale line");
                let line = &lines[1];
                if width >= 36 {
                    assert!(
                        line.to_string().contains("✎ ↧ 3"),
                        "marks before the age: {line}"
                    );
                }
                let spans = &line.spans[1..line.spans.len() - 1];
                let age_index = spans
                    .iter()
                    .position(|span| span.content.trim() == label)
                    .expect("stale card keeps its age at every width");
                let age_end: usize = spans[..=age_index].iter().map(|span| span.width()).sum();
                assert_eq!(
                    age_end,
                    content_width(width) - age_inset,
                    "age column at width {width}, cost {cost:?}: {line}"
                );
                assert_eq!(spans[age_index].content, label, "bare age span: {line}");
                let left: String = spans[..age_index]
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect();
                let gap = left.chars().rev().take_while(|ch| *ch == ' ').count();
                assert!(gap >= 2, "two cells before the age: {line}");
                if let Some(cost_label) = cost_label {
                    let cost_index = spans
                        .iter()
                        .position(|span| span.content == cost_label)
                        .expect("visible cost keeps its own span");
                    let cost_end: usize =
                        spans[..=cost_index].iter().map(|span| span.width()).sum();
                    assert_eq!(cost_end, content_width(width), "cost pins right: {line}");
                } else {
                    let tail: String = spans[age_index + 1..]
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect();
                    assert_eq!(tail, "        ", "empty cost slot stays reserved: {line}");
                }
                let used: usize = spans.iter().map(|span| span.width()).sum();
                assert!(used <= content_width(width), "stale line fits: {line}");
            }
            if days == 2 && cost_label == Some("$0.89") {
                assert_snapshot(
                    "message_marks_stale",
                    snapshot_to_screen_with_alert_and_ui(
                        &snapshot,
                        None,
                        &ViewState::default(),
                        &UiState::default(),
                        46,
                        22,
                    ),
                );
            }
        }
    }
}

#[test]
fn stale_age_wears_the_cache_clock_tone() {
    let theme = Theme::fixed(false);
    let clock = CacheClock {
        ceiling_secs: 1800,
        last_request_at: None,
        warm_until: None,
        rewarm_cost_usd: None,
        recorded: false,
        assumed: false,
    };
    for (cache, label, expected) in [
        (
            Some(clock),
            "2d",
            theme.style(theme.component(Component::CacheExpired), Modifier::empty()),
        ),
        (
            Some(CacheClock {
                warm_until: Some(fixed_now() + Duration::from_secs(600)),
                last_request_at: Some(fixed_now() - Duration::from_secs(120)),
                ..clock
            }),
            "2m",
            theme.good(Modifier::empty()),
        ),
        (None, "2d", theme.muted()),
        (
            Some(CacheClock {
                last_request_at: Some(fixed_now() - Duration::from_secs(120)),
                ..clock
            }),
            "2m",
            theme.muted(),
        ),
        (
            Some(CacheClock {
                last_request_at: Some(fixed_now() - Duration::from_secs(1500)),
                ..clock
            }),
            "25m",
            theme.style(theme.warm_heat_tone(600.0 / 900.0), Modifier::empty()),
        ),
    ] {
        let mut parent = density_agent("old", "claude", AgentStatus::Success, Some("old task"), 40);
        parent.last_activity = fixed_now() - Duration::from_secs(172800);
        let mut snapshot = snapshot_with(vec![parent]);
        let row = snapshot.rows_mut().next().unwrap();
        row.unread = false;
        row.as_agent_mut().unwrap().cache = cache;
        for width in [36, 70] {
            let lines = group_lines_at_width(&snapshot, &theme, usize::MAX, width);
            assert!(
                !lines.iter().any(|line| line.to_string().contains('▣')),
                "a ping does not reopen stale history"
            );
            let age = lines
                .iter()
                .find(|line| line.to_string().contains("claude"))
                .unwrap()
                .spans
                .iter()
                .find(|span| span.content == label)
                .expect("the collapsed card shows its own cache age, even after a ping or hold");
            assert_eq!(age.style, expected, "{cache:?} at width {width}");
        }
    }
}

#[test]
fn stale_parent_age_excludes_fresh_child_activity() {
    let theme = Theme::fixed(false);
    let mut parent = density_agent(
        "parent",
        "claude",
        AgentStatus::Success,
        Some("old task"),
        40,
    );
    parent.last_activity = fixed_now() - Duration::from_secs(1200);
    let mut snapshot = snapshot_with(vec![parent]);
    snapshot.theme.display.stale_after_secs = 5;
    let row = snapshot.rows_mut().next().unwrap();
    row.unread = false;
    row.as_agent_mut().unwrap().own_last_activity = Some(row.last_activity);
    row.last_activity = fixed_now() - Duration::from_secs(10);
    for width in [36, 70] {
        let lines = group_lines_at_width(&snapshot, &theme, usize::MAX, width);
        let identity = lines
            .iter()
            .find(|line| line.to_string().contains("claude"))
            .unwrap();
        assert!(
            identity.spans.iter().any(|span| span.content == "20m"),
            "{identity}"
        );
        assert!(
            !lines.iter().any(|line| line.to_string().contains('▣')),
            "the card stays stale: {identity}"
        );
    }
}

#[test]
fn no_selection_preserves_expanded_density_and_sticky_delegation_overrides() {
    let mut agents = Vec::new();
    for handle in ["first", "second"] {
        let mut parent = density_agent(handle, "claude", AgentStatus::Idle, None, 0);
        parent.prompt = Some("delegated sweep".to_owned());
        parent.pending_waits.push(crate::agents::PendingWait {
            class: crate::agents::PendingWaitClass::Sleeping,
            name: format!("{handle} timer"),
            trigger: crate::agents::PendingWaitTrigger::Timer {
                due: fixed_now() + Duration::from_secs(720),
                delay: Some("30m".to_owned()),
            },
            armed_at: Some(fixed_now()),
        });
        agents.push(parent);
        let mut child = density_agent(
            &format!("{handle}-child"),
            "claude",
            AgentStatus::Running,
            None,
            12,
        );
        child.parent_agent_id = Some(handle.into());
        child.subagent_description = Some(format!("{handle} delegation"));
        agents.push(child);
    }
    let mut snapshot = snapshot_with(agents);
    snapshot.theme.display.card_density = CardDensityMode::Expanded;
    let mut ui = ViewState::default();
    let pane_ui = UiState::default();
    let expanded = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 54, 32);
    for handle in ["first", "second"] {
        assert!(
            expanded.contains(&format!("{handle} delegation")),
            "{expanded}"
        );
    }
    assert_eq!(expanded.matches("◷ timer").count(), 2, "{expanded}");
    let first = snapshot.worktree_groups[0]
        .rows
        .iter()
        .find(|row| row.id == "first")
        .unwrap()
        .id
        .clone();
    ui.toggles
        .delegation_overrides
        .extend([DelegationPin::current(&snapshot, &first, false)]);
    let closed = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 54, 32);
    assert!(!closed.contains("first delegation"), "{closed}");
    assert!(closed.contains("second delegation"), "{closed}");

    snapshot.theme.display.card_density = CardDensityMode::Auto;
    ui.toggles
        .delegation_overrides
        .extend([DelegationPin::current(&snapshot, &first, true)]);
    let opened = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 54, 32);
    assert!(opened.contains("first delegation"), "{opened}");
    assert!(!opened.contains("second delegation"), "{opened}");
}

#[test]
fn compact_density_trims_resting_cards_by_status() {
    let mut selected = density_agent(
        "selected-1",
        "selector",
        AgentStatus::Idle,
        Some("selected other"),
        0,
    );
    selected.worktree_path = Some("/repo/other".to_owned());
    selected.worktree_branch = Some("other".to_owned());

    let mut snapshot = snapshot_with(vec![
        density_agent("idle-1", "idlebot", AgentStatus::Idle, Some("idle task"), 0),
        density_agent(
            "run-1",
            "runner",
            AgentStatus::Running,
            Some("running task"),
            38,
        ),
        density_agent(
            "wait-1",
            "waiter",
            AgentStatus::Waiting,
            Some("waiting task"),
            42,
        ),
        density_agent(
            "paused-1",
            "paused",
            AgentStatus::Paused,
            Some("paused task"),
            44,
        ),
        density_agent(
            "done-1",
            "done",
            AgentStatus::Success,
            Some("done task"),
            46,
        ),
        density_agent(
            "fail-1",
            "failed",
            AgentStatus::Failed,
            Some("failed task"),
            48,
        ),
        selected,
    ]);
    snapshot.theme.display.card_density = CardDensityMode::Compact;

    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState {
            selected_index: Some(6),
            ..Default::default()
        },
        &UiState::default(),
        54,
        31,
    );

    assert!(
        !rendered.contains("idle task"),
        "idle resting cards collapse to identity only:\n{rendered}"
    );
    for task in [
        "running task",
        "waiting task",
        "paused task",
        "done task",
        "failed task",
    ] {
        assert!(rendered.contains(task), "{task} stays visible:\n{rendered}");
    }
    assert_eq!(
        rendered.matches('▣').count(),
        2,
        "only running and waiting resting cards keep the context bar:\n{rendered}"
    );
    assert!(
        !rendered.contains('▤'),
        "compact resting cards drop token-stat rows:\n{rendered}"
    );
    assert_snapshot("card_density_compact_resting_statuses", rendered);
}

#[test]
fn compact_density_running_waiting_render_placeholder_meter() {
    let mut running = density_agent(
        "run-1",
        "runner",
        AgentStatus::Running,
        Some("running task"),
        0,
    );
    running.usage.clear_reading();

    let mut waiting = density_agent(
        "wait-1",
        "waiter",
        AgentStatus::Waiting,
        Some("waiting task"),
        0,
    );
    waiting.usage.clear_reading();

    let mut selected = density_agent(
        "selected-1",
        "selector",
        AgentStatus::Idle,
        Some("selected other"),
        1,
    );
    selected.worktree_path = Some("/repo/other".to_owned());
    selected.worktree_branch = Some("other".to_owned());

    let mut snapshot = snapshot_with(vec![running, waiting, selected]);
    snapshot.theme.display.card_density = CardDensityMode::Compact;

    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState {
            selected_index: Some(2),
            ..Default::default()
        },
        &UiState::default(),
        54,
        25,
    );

    assert!(
        rendered.contains("running task"),
        "running task visible:\n{rendered}"
    );
    assert!(
        rendered.contains("waiting task"),
        "waiting task visible:\n{rendered}"
    );
    assert_eq!(
        rendered.matches('▢').count(),
        2,
        "running and waiting cards hold their meter line before context arrives:\n{rendered}"
    );
    assert_eq!(
        rendered.matches('▤').count(),
        1,
        "compact resting cards still drop token-stat rows while the selection opens fully:\n{rendered}"
    );
}

#[test]
fn compact_density_selected_card_opens_to_full_form() {
    let mut parent = density_agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("db migrate"),
        38,
    );
    parent.context = Some(claude_context(fixed_now()));

    let mut child = density_agent(
        "child-1",
        "claude",
        AgentStatus::Running,
        Some("Explore"),
        12,
    );
    child.parent_agent_id = Some("claude-1".into());
    child.subagent_description = Some("trace compaction".to_owned());
    child.subagent_started_at = Some(fixed_now() - Duration::from_secs(120));

    let mut snapshot = snapshot_with(vec![parent, child]);
    snapshot.theme.display.card_density = CardDensityMode::Compact;

    let resting = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState {
            selected_index: Some(usize::MAX),
            ..Default::default()
        },
        &UiState::default(),
        54,
        21,
    );
    assert!(
        !resting.contains("⧉ subagents"),
        "compact resting cards trim the stats line:\n{resting}"
    );

    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState {
            selected_index: Some(0),
            ..Default::default()
        },
        &UiState::default(),
        54,
        21,
    );

    assert!(
        rendered.contains("▤ 76k · ◌ 68k ◍ 6k ↘ 1k ↗ 2k"),
        "the selected compact card restores the token line:\n{rendered}"
    );
    assert!(
        rendered.contains("⧉ subagents (1)"),
        "the selected compact card restores subagents:\n{rendered}"
    );
    assert_snapshot("card_density_compact_selected_full", rendered);
}

#[test]
fn expanded_density_shows_subagents_on_non_selected_cards() {
    let selected = density_agent(
        "question-1",
        "asker",
        AgentStatus::Waiting,
        Some("needs review"),
        30,
    );
    let mut parent = density_agent(
        "claude-1",
        "claude",
        AgentStatus::Idle,
        Some("delegated sweep"),
        0,
    );
    parent.prompt = Some("delegated sweep".to_owned());
    parent.pending_waits.push(crate::agents::PendingWait {
        class: crate::agents::PendingWaitClass::Sleeping,
        name: "timer".to_owned(),
        trigger: crate::agents::PendingWaitTrigger::Timer {
            due: fixed_now() + Duration::from_secs(720),
            delay: Some("30m".to_owned()),
        },
        armed_at: Some(fixed_now() - Duration::from_secs(240)),
    });
    let mut child = density_agent(
        "child-1",
        "claude",
        AgentStatus::Success,
        Some("Explore"),
        10,
    );
    child.parent_agent_id = Some("claude-1".into());
    child.subagent_description = Some("map the render path".to_owned());
    child.subagent_cost_usd = Some(0.42);
    child.subagent_started_at = Some(fixed_now() - Duration::from_secs(180));
    child.last_activity = fixed_now() - Duration::from_secs(60);

    let mut snapshot = snapshot_with(vec![parent, selected, child]);
    let resting = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &selected_ui(),
        &UiState::default(),
        54,
        25,
    );
    let stats_count = |screen: &str| {
        screen
            .lines()
            .filter(|line| line.contains("▌  ▤") || line.contains("▎  ▤"))
            .count()
    };
    assert_eq!(
        stats_count(&resting),
        1,
        "only the selected card keeps stats: {resting}"
    );
    snapshot.theme.display.card_density = CardDensityMode::Expanded;

    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &paged_view(&snapshot, 0),
        &UiState::default(),
        54,
        25,
    );

    assert_eq!(
        stats_count(&rendered),
        2,
        "expanded keeps every card's stats: {rendered}"
    );
    let subagent_line = rendered
        .lines()
        .find(|line| line.contains("⧖ waits (1)"))
        .expect("expanded mode should render the parent's delegation section");
    assert!(
        subagent_line.contains("▎  ⧉ subagents (1) · ⧖ waits (1)"),
        "expanded mode opens the non-selected parent's subagents:\n{rendered}"
    );
    let child_entry = rendered
        .lines()
        .position(|line| line.contains("map the render path"))
        .unwrap();
    let wait_entry = rendered
        .lines()
        .position(|line| line.contains("◷ timer · in 12m"))
        .unwrap();
    assert!(
        child_entry > wait_entry,
        "a finished child lists below the waits"
    );
    assert_snapshot("card_density_expanded_non_selected_subagents", rendered);

    let row = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )
    .iter_mut()
    .find(|row| {
        row.as_agent()
            .is_some_and(|agent| !agent.sub_agents.is_empty())
    })
    .unwrap();
    let parent = row.as_agent_mut().unwrap();
    let mut prior = parent.sub_agents[0].clone();
    prior.id = "prior-child".to_owned();
    prior.last_activity = fixed_now() - Duration::from_secs(3_600);
    prior.description = Some("previous render audit".to_owned());
    prior.prior_turn = true;
    parent.sub_agents.push(prior);
    let ui = ViewState {
        selected_index: Some(0),
        ..Default::default()
    };
    let opened =
        snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &UiState::default(), 54, 31);
    // Unpaged, the current round's finished child lists unasked and the earlier round's
    // child waits behind the done line, while the title totals both.
    assert!(
        opened.contains("  ⧉ subagents (2) · ⧖ waits (1)"),
        "{opened}"
    );
    assert!(opened.contains("✓ done (2)"), "{opened}");
    assert!(opened.contains("map the render path"), "{opened}");
    assert!(opened.contains("▸ +1 done"), "{opened}");
    assert!(!opened.contains("previous render audit"), "{opened}");
}

fn density_agent(
    id: &str,
    kind: &str,
    status: AgentStatus,
    task: Option<&str>,
    context_pct: u8,
) -> crate::agents::AgentState {
    let mut agent = agent(id, kind, status, Some("/repo/main"), Some("main"), task);
    agent.model = Some("opus".to_owned());
    agent.effort = Some("high".to_owned());
    agent.usage.context_window = Some(200_000);
    if context_pct > 0 {
        agent.usage.write_reading(
            crate::agents::context::reading::ContextReading::from_call(
                crate::agents::context::reading::CallSplit::new(
                    Some(6_000),
                    None,
                    Some(24_000),
                    Some(1_000),
                )
                .unwrap(),
                fixed_now(),
            )
            .with_companion_percent(f64::from(context_pct)),
        );
    }
    agent
}
