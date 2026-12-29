use super::*;
use crate::agents::{
    ATTENTION_AGE_CEILING_SECS, BackgroundScript, BackgroundShell, PendingWait, PendingWaitTrigger,
    TurnPhase,
};
use crate::config::AnimationRole;
use crate::sidebar_pane::render::labels::{elapsed_glyph, role_glyph};
use crate::sidebar_pane::render::theme::Component;

#[test]
fn resting_command_wait_uses_the_delegating_head() {
    for phase in [TurnPhase::Idle, TurnPhase::Parked] {
        let mut parent = agent(
            "parent",
            "claude",
            AgentStatus::Success,
            Some("/repo/main"),
            Some("main"),
            Some("finished work"),
        );
        parent.phase = phase;
        parent.pending_waits.push(PendingWait {
            class: crate::agents::PendingWaitClass::Working,
            name: "command".into(),
            trigger: PendingWaitTrigger::Command {
                command: "cargo test".into(),
                label: None,
            },
            armed_at: Some(fixed_now()),
        });
        let snapshot = snapshot_with(vec![parent]);
        let theme = Theme::fixed(false);
        let screen = line_texts(&group_lines(&snapshot, &theme, 0)).join("\n");
        assert!(screen.contains("wakes after cargo test"), "{screen}");
        assert!(
            screen.contains(&format!(
                "{} claude",
                role_glyph(&theme, AnimationRole::Delegating, 0)
            )),
            "{phase:?}: {screen}"
        );
    }
}

fn command_wait_snapshot(unread: bool) -> SidebarSnapshot {
    let mut parent = agent(
        "parent",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("finished work"),
    );
    parent.prompt = Some("finish the work".into());
    parent.pending_waits.push(PendingWait {
        class: crate::agents::PendingWaitClass::Working,
        name: "command".into(),
        trigger: PendingWaitTrigger::Command {
            command: "cargo test".into(),
            label: None,
        },
        armed_at: Some(fixed_now()),
    });
    let mut snapshot = snapshot_with(vec![parent]);
    snapshot.rows_mut().next().expect("the parent row").unread = unread;
    snapshot
}

fn command_wait_identity(
    snapshot: &SidebarSnapshot,
    theme: &Theme,
    selected_index: usize,
    phase: u64,
    lead: bool,
) -> Line<'static> {
    let cost_rolls = CostRolls::default();
    let mut ctx = test_row_ctx(snapshot, theme, 54, selected_index, phase, &cost_rolls);
    ctx.lead_unread = lead.then_some("parent");
    worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None)
        .lines
        .into_iter()
        .find(|line| line.to_string().contains("claude"))
        .expect("the command-wait card has an identity line")
}

#[test]
fn unread_waiting_head_shares_the_non_lead_card_crest() {
    let theme = truecolor_sidebar_theme();
    let unread = command_wait_identity(&command_wait_snapshot(true), &theme, usize::MAX, 0, false);
    assert_eq!(
        unread.spans[1].content,
        role_glyph(&theme, AnimationRole::Delegating, 0)
    );
    assert_eq!(unread.spans[3].content, "claude");
    assert_eq!(unread.spans[1].style, unread.spans[3].style);

    let selected = command_wait_identity(&command_wait_snapshot(false), &theme, 0, 0, false);
    assert_ne!(unread.spans[1].style.fg, selected.spans[1].style.fg);
    assert_eq!(
        selected.spans[1].style.fg,
        theme.animations.natural_color(AnimationRole::Delegating)
    );
}

#[test]
fn lead_unread_waiting_head_shimmers_with_the_name() {
    let theme = truecolor_sidebar_theme();
    let snapshot = command_wait_snapshot(true);
    let start = command_wait_identity(&snapshot, &theme, usize::MAX, 0, true);
    let later = command_wait_identity(&snapshot, &theme, usize::MAX, 12, true);
    assert_eq!(
        start.spans[1].content,
        role_glyph(&theme, AnimationRole::Delegating, 0)
    );
    assert_eq!(
        later.spans[1].content,
        role_glyph(&theme, AnimationRole::Delegating, 12)
    );
    assert_ne!(
        start.spans[1].style.fg,
        theme.animations.natural_color(AnimationRole::Delegating)
    );
    assert_ne!(start.spans[1].style, later.spans[1].style);
    assert_eq!(start.spans[3].content, "c");
    assert_ne!(start.spans[3].style, later.spans[3].style);
}

#[test]
fn calm_waiting_head_shares_the_name_and_working_head_soft_tone() {
    let theme = truecolor_sidebar_theme();
    let snapshot = command_wait_snapshot(false);
    let calm = command_wait_identity(&snapshot, &theme, usize::MAX, 0, false);
    assert_eq!(
        calm.spans[1].content,
        role_glyph(&theme, AnimationRole::Delegating, 0)
    );
    assert_eq!(calm.spans[1].style, calm.spans[3].style);
    assert_eq!(
        calm.spans[1].style,
        theme.body_brand(theme.provider_brand_tone("claude"))
    );
    let selected = command_wait_identity(&snapshot, &theme, 0, 0, false);
    assert_ne!(calm.spans[1].style.fg, selected.spans[1].style.fg);

    let acting = snapshot_with(vec![agent(
        "parent",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("working"),
    )]);
    let working = command_wait_identity(&acting, &theme, usize::MAX, 0, false);
    assert_eq!(
        working.spans[1].content,
        role_glyph(&theme, AnimationRole::Working, 0)
    );
    assert_eq!(calm.spans[1].style, working.spans[1].style);
}

#[test]
fn compacting_head_takes_the_card_soft_tone_and_unread_crest() {
    let theme = truecolor_sidebar_theme();
    let mut snapshot = command_wait_snapshot(false);
    let row = snapshot.rows_mut().next().expect("the parent row");
    row.as_agent_mut().expect("an agent row").compacting = true;
    let calm = command_wait_identity(&snapshot, &theme, usize::MAX, 0, false);
    assert_eq!(
        calm.spans[1].content,
        role_glyph(&theme, AnimationRole::Compacting, 0)
    );
    let meta = theme
        .animations
        .natural_color(AnimationRole::Compacting)
        .expect("the compacting head has a meta tone");
    assert_eq!(calm.spans[1].style, theme.body_brand(meta));
    let selected = command_wait_identity(&snapshot, &theme, 0, 0, false);
    assert_eq!(selected.spans[1].style.fg, Some(meta));

    snapshot.rows_mut().next().expect("the parent row").unread = true;
    let unread = command_wait_identity(&snapshot, &theme, usize::MAX, 0, false);
    assert_eq!(
        unread.spans[1].content,
        role_glyph(&theme, AnimationRole::Compacting, 0)
    );
    assert!(unread.spans[1].style.add_modifier.contains(Modifier::BOLD));
    assert_ne!(unread.spans[1].style.fg, Some(meta));
    assert_ne!(unread.spans[1].style.fg, calm.spans[1].style.fg);
}

#[test]
fn resting_background_shell_uses_the_delegating_head() {
    for phase in [TurnPhase::Idle, TurnPhase::Parked] {
        let mut parent = agent(
            "parent",
            "claude",
            AgentStatus::Success,
            Some("/repo/main"),
            Some("main"),
            Some("finished work"),
        );
        parent.phase = phase;
        parent.background_shells.push(BackgroundShell {
            id: "shell".into(),
            command: Some("cargo test".into()),
            description: None,
            started_at: fixed_now(),
        });
        let snapshot = snapshot_with(vec![parent]);
        let theme = Theme::fixed(false);
        let screen = line_texts(&group_lines(&snapshot, &theme, 0)).join("\n");
        assert!(
            screen.contains(&format!(
                "{} claude",
                role_glyph(&theme, AnimationRole::Delegating, 0)
            )),
            "{phase:?}: {screen}"
        );
    }
}

#[test]
fn resting_timer_wait_keeps_the_sleeping_head() {
    let mut parent = agent(
        "parent",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("finished work"),
    );
    parent.pending_waits.push(PendingWait {
        class: crate::agents::PendingWaitClass::Sleeping,
        name: "timer".into(),
        trigger: PendingWaitTrigger::Timer {
            due: fixed_now() + Duration::from_secs(300),
            delay: None,
        },
        armed_at: Some(fixed_now()),
    });
    let screen = snapshot_to_screen(&snapshot_with(vec![parent]), 54, 24);
    assert!(screen.contains("☾ claude"), "{screen}");
}

#[test]
fn live_turn_with_background_shell_keeps_its_active_head() {
    for (phase, role) in [
        (TurnPhase::Acting, AnimationRole::Working),
        (TurnPhase::Reasoning, AnimationRole::Thinking),
    ] {
        let mut parent = agent(
            "parent",
            "claude",
            AgentStatus::Running,
            Some("/repo/main"),
            Some("main"),
            Some("working"),
        );
        parent.phase = phase;
        parent.background_shells.push(BackgroundShell {
            id: "shell".into(),
            command: Some("cargo test".into()),
            description: None,
            started_at: fixed_now(),
        });
        let snapshot = snapshot_with(vec![parent]);
        let theme = Theme::fixed(false);
        let screen = line_texts(&group_lines(&snapshot, &theme, 0)).join("\n");
        assert!(
            screen.contains(&format!("{} claude", role_glyph(&theme, role, 0))),
            "{phase:?}: {screen}"
        );
    }
}

#[test]
fn subagent_wait_uses_the_child_row_without_a_wait_count_or_entry() {
    let mut parent = agent(
        "parent",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        None,
    );
    parent.pending_waits.push(PendingWait {
        class: crate::agents::PendingWaitClass::Inert,
        name: "calm-fox".into(),
        trigger: PendingWaitTrigger::Subagent {
            active_at: fixed_now(),
            target: None,
            deadline_at: None,
            settled: Some("done".into()),
        },
        armed_at: Some(fixed_now()),
    });
    let mut child = agent(
        "child",
        "claude",
        AgentStatus::Success,
        None,
        None,
        Some("child-result"),
    );
    child.parent_agent_id = Some("parent".into());
    let snapshot = snapshot_with(vec![parent, child]);
    let screen = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &paged_view(&snapshot, 0),
        &UiState::default(),
        64,
        30,
    );
    assert!(!screen.contains("wakes when calm-fox reports"), "{screen}");
    assert_eq!(screen.matches("child-result").count(), 1, "{screen}");
    assert!(!screen.contains('⧖'), "{screen}");
    assert!(!screen.contains("report pending"), "{screen}");
}

/// The lead of an awaited entry: the span two before its profile word `who`.
fn lead_of(block: &RenderedBlock, line: usize, who: &str) -> ratatui::text::Span<'static> {
    let spans = &block.lines[line].spans;
    let kind = spans.iter().position(|span| span.content == who).unwrap();
    spans[kind - 2].clone()
}

/// A card resting on waits for agents it does not list as children names each one in
/// its waits, before its other waits, by profile, named lane and activity text, never by
/// handle: a live agent behind its own lead, a click target and cursor stop for its pane;
/// one with no row, the bare word `agent`, static, with neither; a settled run whose
/// report is pending, its status in the description's place, static, with its pane; a profile
/// with no description, alone.
#[test]
fn awaited_agents_draw_counted_agent_entries_before_other_waits() {
    use crate::sidebar_pane::render::labels::agent_glyph;
    use crate::store::snapshot::SidebarAwaitedAgent;
    let mut parent = agent(
        "parent",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        None,
    );
    parent.phase = TurnPhase::Idle;
    parent.prompt = Some("hand the design off".into());
    let subagent_wait = |name: &str| PendingWait {
        class: crate::agents::PendingWaitClass::Working,
        name: name.into(),
        trigger: PendingWaitTrigger::Subagent {
            active_at: fixed_now(),
            target: None,
            deadline_at: None,
            settled: None,
        },
        armed_at: Some(fixed_now()),
    };
    parent.pending_waits = vec![
        subagent_wait("@tidy-iris"),
        PendingWait {
            class: crate::agents::PendingWaitClass::Working,
            name: "nap".into(),
            trigger: PendingWaitTrigger::Timer {
                due: fixed_now() + Duration::from_secs(600),
                delay: None,
            },
            armed_at: Some(fixed_now()),
        },
    ];
    let peer = PaneId::from_parts(MuxName::Tmux, "%peer");
    let earlier = PaneId::from_parts(MuxName::Tmux, "%earlier");
    let mut snapshot = snapshot_with(vec![parent]);
    snapshot
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .awaited = vec![
        SidebarAwaitedAgent {
            status: Some(AgentStatus::Running),
            phase: TurnPhase::Acting,
            compacting: false,
            pane: Some(peer.clone()),
            since: Some(fixed_now()),
            settled: None,
            profile: Some("coder".into()),
            lane: Some("feat-x".into()),
            description: Some("store refactor".into()),
        },
        SidebarAwaitedAgent {
            status: None,
            phase: TurnPhase::Idle,
            compacting: false,
            pane: None,
            since: Some(fixed_now()),
            settled: None,
            profile: None,
            lane: None,
            description: None,
        },
        SidebarAwaitedAgent {
            status: Some(AgentStatus::Success),
            phase: TurnPhase::Idle,
            compacting: false,
            pane: Some(earlier.clone()),
            since: Some(fixed_now()),
            settled: Some("completed".into()),
            profile: Some("reviewer".into()),
            lane: None,
            description: Some("read the diff".into()),
        },
        SidebarAwaitedAgent {
            status: Some(AgentStatus::Idle),
            phase: TurnPhase::Idle,
            compacting: false,
            pane: None,
            since: Some(fixed_now()),
            settled: None,
            profile: Some("writer".into()),
            lane: None,
            description: None,
        },
    ];
    let theme = Theme::fixed(false);
    let cost_rolls = CostRolls::default();
    let ctx = test_row_ctx(&snapshot, &theme, 54, 0, 0, &cost_rolls);
    let block = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None);
    let texts = line_texts(&block.lines);
    let screen = texts.join("\n");
    assert!(screen.contains("wakes when @tidy-iris reports"), "{screen}");
    assert!(screen.contains("waits (5)"), "{screen}");
    let at = |needle: &str| {
        texts
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?}:\n{screen}"))
    };
    let (live, ghost, settled, bare, timer) = (
        at("coder#feat-x · store refactor"),
        at(&format!(
            "{} agent ",
            theme.glyph(GlyphRole::CardWaitSignal)
        )),
        at("reviewer · completed, report pending"),
        at(" writer "),
        at("timer · in 10m"),
    );
    assert!(
        live < ghost && ghost < settled && settled < bare && bare < timer,
        "{screen}"
    );
    for line in [ghost, bare] {
        assert!(!texts[line].contains(" · "), "{}", texts[line]);
    }
    let entries = texts[live..timer].join("\n");
    for handle in [
        "tidy-iris",
        "ghost",
        "earlier",
        "quiet-owl",
        "read the diff",
    ] {
        assert!(!entries.contains(handle), "{handle}: {entries}");
    }
    let lead = |line: usize, who: &str| lead_of(&block, line, who);
    assert_eq!(
        lead(live, "coder").content,
        agent_glyph(&theme, AgentStatus::Running, TurnPhase::Acting, 0)
    );
    let signal = theme.glyph(GlyphRole::CardWaitSignal);
    for (line, who) in [(ghost, "agent"), (settled, "reviewer")] {
        assert_eq!(lead(line, who).content, signal, "{}", texts[line]);
        assert_eq!(
            lead(line, who).style.fg,
            Some(theme.component(Component::WaitHeader))
        );
    }
    let spans = &block.lines[live].spans;
    let who = spans
        .iter()
        .position(|span| span.content == "coder")
        .unwrap();
    assert_eq!(spans[who + 1].content, "#feat-x");
    assert_eq!(
        (spans[who].style.fg, spans[who + 1].style.fg),
        (
            Some(theme.component(Component::EntryAgentName)),
            Some(theme.component(Component::EntryLane))
        )
    );
    let target = |line: usize| {
        block
            .interactions
            .target_at(8, u16::try_from(line).unwrap())
    };
    assert_eq!(target(live), Some(HitTarget::SubAgentPane(peer.clone())));
    assert_eq!(
        target(settled),
        Some(HitTarget::SubAgentPane(earlier.clone()))
    );
    assert!(
        !matches!(target(ghost), Some(HitTarget::SubAgentPane(_))),
        "{:?}",
        target(ghost)
    );
    let view = ViewState {
        selected_index: Some(0),
        ..Default::default()
    };
    assert_eq!(
        view.entry_stops(&snapshot, 0),
        [EntryCursor::SubAgent(peer), EntryCursor::SubAgent(earlier)]
    );
    // A compacting awaited agent wears the compacting head, as a compacting child does.
    snapshot
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .awaited[0]
        .compacting = true;
    let ctx = test_row_ctx(&snapshot, &theme, 54, 0, 0, &cost_rolls);
    let block = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None);
    assert_eq!(
        lead_of(&block, live, "coder").content,
        role_glyph(&theme, AnimationRole::Compacting, 0)
    );
}

/// A card waiting on a team draws one static entry: the muted `team` tag, the team and its
/// lane as the CLI writes the cohort, and the board's stage behind its current mark. Trunk's
/// lane and `#external` are no lane; a name that does not parse draws the tag alone; an
/// unread board reads `stage unknown`.
#[test]
fn team_wait_draws_a_static_counted_stage_entry_and_working_description() {
    let mut parent = agent(
        "parent",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        None,
    );
    parent.pending_waits.push(PendingWait {
        class: crate::agents::PendingWaitClass::Working,
        name: "forge#feat-x".into(),
        trigger: PendingWaitTrigger::Team {
            stage: Some("Review".into()),
        },
        armed_at: Some(fixed_now()),
    });
    let snapshot = snapshot_with(vec![parent]);
    let screen = snapshot_to_screen(&snapshot, 64, 30);
    assert!(
        screen.contains("wakes when forge#feat-x reaches Done"),
        "{screen}"
    );
    assert!(screen.contains("waits (1)"), "{screen}");
    let theme = Theme::fixed(false);
    let lead = theme.glyph(GlyphRole::CardWaitSignal);
    let current = theme.glyph(GlyphRole::PipelineCurrent);
    assert!(
        screen.contains(&format!("{lead} team forge#feat-x · {current} Review")),
        "{screen}"
    );
    let line = |name: &str, stage: Option<&str>| {
        let mut snapshot = snapshot.clone();
        let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
        card.pending_waits[0].name = name.to_owned();
        card.pending_waits[0].trigger = PendingWaitTrigger::Team {
            stage: stage.map(str::to_owned),
        };
        let lines = group_lines_at_width(&snapshot, &theme, 0, 64);
        lines
            .into_iter()
            .find(|line| line.to_string().contains(&format!("{lead} team")))
            .unwrap_or_else(|| panic!("{name}: no team entry"))
    };
    for (name, stage, who) in [
        (
            "forge#root",
            Some("Review"),
            format!("team forge · {current} Review"),
        ),
        (
            "forge#main",
            Some("Review"),
            format!("team forge#main · {current} Review"),
        ),
        (
            "forge#external",
            Some("Review"),
            format!("team forge · {current} Review"),
        ),
        (
            "not a team",
            Some("Review"),
            format!("team · {current} Review"),
        ),
        (
            "forge#feat-x",
            None,
            "team forge#feat-x · stage unknown".to_owned(),
        ),
    ] {
        let text = line(name, stage).to_string();
        assert!(text.contains(&format!("{lead} {who} ")), "{name}: {text}");
    }
    let spans = line("forge#feat-x", Some("Review")).spans;
    let tag = spans
        .iter()
        .position(|span| span.content == "team")
        .unwrap();
    let styles: Vec<_> = spans[tag..tag + 4]
        .iter()
        .map(|span| (span.content.to_string(), span.style.fg))
        .collect();
    assert_eq!(
        styles,
        [
            (
                "team".to_owned(),
                Some(theme.component(Component::EntryTeamTag))
            ),
            (" ".to_owned(), None),
            (
                "forge".to_owned(),
                Some(theme.component(Component::EntryTeamName))
            ),
            (
                "#feat-x".to_owned(),
                Some(theme.component(Component::EntryLane))
            ),
        ]
    );
    let stage = spans
        .iter()
        .find(|span| span.content == current)
        .expect("the current-stage mark");
    assert_eq!(stage.style.fg, Some(theme.component(Component::EntryStage)));
}

/// A team entry's lane clips from its tail before its name does, and its stage and age never
/// clip: each step at its exact width and one column either side.
#[test]
fn a_team_wait_clips_its_lane_then_its_name_and_never_its_stage() {
    let mut parent = agent(
        "parent",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        None,
    );
    parent.pending_waits.push(PendingWait {
        class: crate::agents::PendingWaitClass::Working,
        name: "forge#feat-x".into(),
        trigger: PendingWaitTrigger::Team {
            stage: Some("Build".into()),
        },
        armed_at: Some(fixed_now()),
    });
    let snapshot = snapshot_with(vec![parent]);
    let theme = Theme::fixed(false);
    let lead = theme.glyph(GlyphRole::CardWaitSignal);
    let current = theme.glyph(GlyphRole::PipelineCurrent);
    let entry = |width: usize| {
        line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))
            .into_iter()
            .find(|line| line.contains(&format!("{current} Build")))
            .unwrap_or_else(|| panic!("{width}: no entry"))
    };
    let who = |width: usize| {
        let line = entry(width);
        let start = line.find(lead).unwrap() + lead.len() + 1;
        let end = line.find(&format!(" · {current} Build")).unwrap();
        line[start..end].to_owned()
    };
    // The width where `team forge#feat-x` just fits.
    let whole = (28..80)
        .find(|width| who(*width) == "team forge#feat-x")
        .unwrap();
    assert_eq!(who(whole + 1), "team forge#feat-x");
    assert_eq!(who(whole - 1), "team forge#feat…");
    // `team forge…`: the lane is gone; one column less clips the name.
    assert_eq!(who(whole - 6), "team forge…");
    assert_eq!(who(whole - 5), "team forge#…");
    assert_eq!(who(whole - 7), "team forg…");
    for width in 28..whole {
        entry(width);
    }
}

/// An entry with a right cluster draws its seam only with the headline's first cell, so
/// the separator never dangles before the clock.
#[test]
fn an_awaited_entry_drops_its_seam_until_a_headline_cell_fits() {
    let mut parent = agent(
        "parent",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        None,
    );
    parent.phase = TurnPhase::Idle;
    parent.pending_waits = vec![PendingWait {
        class: crate::agents::PendingWaitClass::Working,
        name: "@tidy-iris".into(),
        trigger: PendingWaitTrigger::Subagent {
            active_at: fixed_now(),
            target: None,
            deadline_at: None,
            settled: None,
        },
        armed_at: Some(fixed_now()),
    }];
    let mut snapshot = snapshot_with(vec![parent]);
    snapshot
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .awaited = vec![crate::store::snapshot::SidebarAwaitedAgent {
        status: Some(AgentStatus::Running),
        phase: TurnPhase::Acting,
        compacting: false,
        pane: None,
        since: Some(fixed_now()),
        settled: None,
        profile: Some("coder".into()),
        lane: Some("store".into()),
        description: Some("store refactor".into()),
    }];
    let theme = Theme::fixed(false);
    let entry = |width: usize| {
        line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))
            .into_iter()
            .find(|line| line.contains("coder#store"))
            .unwrap_or_else(|| panic!("{width}: no entry"))
    };
    let headed = (28..80)
        .find(|width| entry(*width).contains("coder#store · s "))
        .unwrap();
    assert!(
        entry(headed + 1).contains("coder#store · st "),
        "{}",
        entry(headed + 1)
    );
    let bare = entry(headed - 1);
    assert!(
        bare.contains("coder#store ") && !bare.contains('·'),
        "{bare}"
    );
    for width in 28..headed {
        let line = entry(width);
        assert!(!line.contains('·'), "{width}: {line}");
    }
}

/// An awaited agent and a team wait on one card, at a wide and a narrow pane.
#[test]
fn awaited_agent_and_team_wait_entries_render_at_46_and_32_columns() {
    let mut parent = agent(
        "parent",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        None,
    );
    parent.phase = TurnPhase::Idle;
    parent.prompt = Some("hand the design off".into());
    parent.pending_waits = vec![
        PendingWait {
            class: crate::agents::PendingWaitClass::Working,
            name: "@tidy-iris".into(),
            trigger: PendingWaitTrigger::Subagent {
                active_at: fixed_now(),
                target: None,
                deadline_at: None,
                settled: None,
            },
            armed_at: Some(fixed_now()),
        },
        PendingWait {
            class: crate::agents::PendingWaitClass::Working,
            name: "forge#feat-x".into(),
            trigger: PendingWaitTrigger::Team {
                stage: Some("Build".into()),
            },
            armed_at: Some(fixed_now()),
        },
    ];
    let mut snapshot = snapshot_with(vec![parent]);
    snapshot
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .awaited = vec![crate::store::snapshot::SidebarAwaitedAgent {
        status: Some(AgentStatus::Running),
        phase: TurnPhase::Acting,
        compacting: false,
        pane: None,
        since: Some(fixed_now()),
        settled: None,
        profile: Some("coder".into()),
        lane: Some("store".into()),
        description: Some("store refactor".into()),
    }];
    for width in [46, 32] {
        let screen = snapshot_to_screen_with_alert_and_ui(
            &snapshot,
            None,
            &ViewState {
                selected_index: Some(0),
                ..Default::default()
            },
            &UiState::default(),
            width,
            20,
        );
        assert_snapshot(&format!("awaited_and_team_wait_{width}"), screen);
    }
}

#[test]
fn running_card_shows_queued_question_without_changing_status() {
    let parent = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("working"),
    );
    let mut value = serde_json::to_value(parent).unwrap();
    value["queued_asks"] = serde_json::json!([
        {"id":crate::ids::AskId::new(),"native_key":"first","detail":"Which format?","since":fixed_now()},
        {"id":crate::ids::AskId::new(),"native_key":"second","detail":"How much detail?","since":fixed_now()}
    ]);
    let parent = serde_json::from_value(value).unwrap();
    let snapshot = snapshot_with(vec![parent]);
    let theme = Theme::fixed(false);
    let lines = group_lines(&snapshot, &theme, usize::MAX);
    assert!(
        line_texts(&lines)
            .iter()
            .any(|line| line.contains("Which format?") && line.contains("+1"))
    );
    assert_eq!(snapshot.agents[0].status, AgentStatus::Running);
    assert_snapshot(
        "running_async_question",
        snapshot_to_screen(&snapshot, 54, 24),
    );
}

/// A running shell job's lead: the working animation at the test phase.
fn shell_lead(theme: &Theme, text: &str) -> String {
    format!("{} {text}", role_glyph(theme, AnimationRole::Working, 0))
}

#[test]
fn background_scripts_join_the_shells_and_the_count_past_the_threshold() {
    let script = |id: &str, description: Option<&str>, age: u64| BackgroundScript {
        id: id.to_owned(),
        description: description.map(ToOwned::to_owned),
        started_at: fixed_now() - Duration::from_secs(age),
        held_by: None,
    };
    let mut parent = agent(
        "claude-1",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("finished work"),
    );
    parent.background_scripts = vec![script("young", Some("quick look"), 29)];
    let theme = Theme::fixed(false);
    let rows = line_texts(&group_lines(
        &snapshot_with(vec![parent.clone()]),
        &theme,
        0,
    ));
    assert!(!rows.iter().any(|line| line.contains("waits")), "{rows:#?}");
    assert!(
        !rows.iter().any(|line| line.contains("quick look")),
        "{rows:#?}"
    );

    parent.pending_waits = vec![PendingWait {
        class: crate::agents::PendingWaitClass::Working,
        name: "command".to_owned(),
        trigger: PendingWaitTrigger::Command {
            command: "make check".to_owned(),
            label: None,
        },
        armed_at: Some(fixed_now()),
    }];
    parent.background_shells = vec![BackgroundShell {
        id: "b1".to_owned(),
        command: Some("cargo test".to_owned()),
        description: Some("Run the test suite".to_owned()),
        started_at: fixed_now() - Duration::from_secs(300),
    }];
    parent.background_scripts = vec![
        script("long", Some("long sleep"), 30),
        script("bare", None, 45),
        script("young", Some("quick look"), 29),
    ];
    let snapshot = snapshot_with(vec![parent]);
    let lines = group_lines(&snapshot, &theme, 0);
    let rows = line_texts(&lines);
    let stats = rows
        .iter()
        .position(|line| line.contains("⧖ waits (4)"))
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert!(rows[stats + 1].contains(&shell_lead(&theme, "shell · make")));
    assert!(rows[stats + 3].contains(&shell_lead(&theme, "shell · Run the test suite")));
    assert!(rows[stats + 5].contains(&shell_lead(&theme, "shell · long sleep")));
    assert!(rows[stats + 5].ends_with(&format!(
        "{} <1m▐",
        elapsed_glyph(&theme, 30, ATTENTION_AGE_CEILING_SECS)
    )));
    assert!(rows[stats + 6].contains(&shell_lead(&theme, "shell · script")));
    assert!(
        !rows.iter().any(|line| line.contains("quick look")),
        "{rows:#?}"
    );
    let lead = &lines[stats + 5].spans[2];
    assert_eq!(lead.content, role_glyph(&theme, AnimationRole::Working, 0));
    assert_eq!(lead.style.fg, Some(theme.component(Component::WaitHeader)));
    assert_snapshot(
        "background_script_entries",
        snapshot_to_screen(&snapshot, 54, 28),
    );

    let mut asking = agent(
        "claude-1",
        "claude",
        AgentStatus::Waiting,
        Some("/repo/main"),
        Some("main"),
        None,
    );
    asking.open_ask = Some(crate::agents::OpenAsk {
        id: crate::ids::AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: crate::agents::AskKind::Question,
        detail: Some("Ship it?".to_owned()),
        extra_questions: 0,
        native_key: Some("repl_e3d5".to_owned()),
        since: fixed_now(),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    asking.background_scripts = vec![BackgroundScript {
        held_by: Some("repl_e3d5".to_owned()),
        ..script("held", Some("ask the user"), 45)
    }];
    let rows = line_texts(&group_lines(
        &snapshot_with(vec![asking.clone()]),
        &theme,
        0,
    ));
    assert!(
        rows.iter().any(|line| line.contains("Ship it?")),
        "{rows:#?}"
    );
    assert!(
        !rows
            .iter()
            .any(|line| line.contains("waits") || line.contains("ask the user")),
        "a script blocked on its own ask is no running work: {rows:#?}"
    );

    asking.status = AgentStatus::Success;
    asking.open_ask = None;
    let rows = line_texts(&group_lines(&snapshot_with(vec![asking]), &theme, 0));
    assert!(
        rows.iter().any(|line| line.contains("waits (1)")),
        "{rows:#?}"
    );
    assert!(
        rows.iter()
            .any(|line| line.contains(&shell_lead(&theme, "shell · ask the user"))),
        "once the ask closes, the script runs on: {rows:#?}"
    );
}

#[test]
fn a_pending_idle_stop_is_one_wait_entry() {
    let mut resting = agent(
        "claude-1",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("finished work"),
    );
    let pending = |due_at| crate::agents::PendingIdleStop {
        stop: crate::agents::IdleStop {
            after_secs: 180,
            requested_at: fixed_now(),
            requested_by: None,
        },
        due_at,
    };
    for (due_at, entry) in [
        (None, "stop · after 3m idle "),
        (
            Some(fixed_now() + jiff::SignedDuration::from_secs(120)),
            "stop · after 3m idle, in 2m",
        ),
        (Some(fixed_now()), "stop · after 3m idle, due"),
    ] {
        let mut clocked = resting.clone();
        clocked.idle_stop = Some(pending(due_at));
        let lines = line_texts(&group_lines(
            &snapshot_with(vec![clocked]),
            &Theme::fixed(false),
            0,
        ));
        assert!(lines.iter().any(|line| line.contains(entry)), "{lines:?}");
    }
    resting.idle_stop = Some(pending(None));
    let snapshot = snapshot_with(vec![resting]);
    let theme = Theme::fixed(false);
    let collapsed = line_texts(&group_lines(&snapshot, &theme, usize::MAX));
    assert!(
        collapsed.iter().any(|line| line.contains("⧖ waits (1)")),
        "{collapsed:?}"
    );
    assert!(!collapsed.iter().any(|line| line.contains("after 3m idle")));
    let expanded = line_texts(&group_lines(&snapshot, &theme, 0));
    assert_eq!(
        expanded
            .iter()
            .filter(|line| line.contains("stop · after 3m idle"))
            .count(),
        1,
        "{expanded:?}"
    );
}

#[test]
fn pending_waits_line_counts_armed_waits() {
    let mut parent = agent(
        "claude-1",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("finished work"),
    );
    parent.pending_waits = vec![
        PendingWait {
            class: crate::agents::PendingWaitClass::Sleeping,
            name: "timer".to_owned(),
            trigger: PendingWaitTrigger::Timer {
                due: fixed_now() + Duration::from_secs(720),
                delay: None,
            },
            armed_at: Some(fixed_now()),
        },
        PendingWait {
            class: crate::agents::PendingWaitClass::Working,
            name: "command".to_owned(),
            trigger: PendingWaitTrigger::Command {
                command: "make check".to_owned(),
                label: None,
            },
            armed_at: Some(fixed_now()),
        },
    ];
    let mut child = agent(
        "child-1",
        "claude",
        AgentStatus::Success,
        None,
        None,
        Some("Explore"),
    );
    child.parent_agent_id = Some("claude-1".into());
    child.subagent_description = Some("inspect the renderer".to_owned());
    child.subagent_cost_usd = Some(0.42);
    child.usage.set_call_split(Some(12_400), None, None, None);
    let mut snapshot = snapshot_with(vec![parent, child]);
    let theme = Theme::fixed(false);
    let collapsed = group_lines(&snapshot, &theme, usize::MAX);
    let collapsed_text = line_texts(&collapsed);
    // The current round's finished child stays counted alongside the armed waits.
    let stats = collapsed_text
        .iter()
        .position(|line| line.contains("  ⧉ subagents (1) · ⧖ waits (2)"))
        .unwrap();
    let summary = &collapsed[stats];
    let mark = summary
        .spans
        .iter()
        .find(|span| span.content == theme.glyph(GlyphRole::CardWaits))
        .unwrap();
    assert_eq!(mark.style.fg, Some(theme.component(Component::WaitHeader)));
    let label = summary
        .spans
        .iter()
        .find(|span| span.content == " waits (2)")
        .unwrap();
    assert_eq!(label.style.fg, theme.body().fg);
    assert!(
        collapsed_text[stats]
            .trim_end_matches(['▐', '🮇', ' '])
            .ends_with(" $0.42"),
        "{}",
        collapsed_text[stats]
    );
    assert!(
        !collapsed_text
            .iter()
            .any(|line| line.contains("inspect the renderer"))
    );
    assert!(
        !collapsed_text
            .iter()
            .any(|line| line.contains("◷ timer · in") || line.contains("shell · make"))
    );
    assert_snapshot(
        "pending_waits_line",
        snapshot_to_screen_with_alert_and_ui(
            &snapshot,
            None,
            &ViewState {
                selected_index: Some(usize::MAX),
                ..Default::default()
            },
            &UiState::default(),
            54,
            23,
        ),
    );

    let expanded = line_texts(&group_lines_paged(&snapshot, &theme, 0));
    for (resting, selected) in collapsed_text[2..stats].iter().zip(&expanded[2..stats]) {
        assert_eq!(
            resting.chars().skip(1).take(52).collect::<String>(),
            selected.chars().skip(1).take(52).collect::<String>(),
            "selection leaves identity, description, and meter in place"
        );
    }
    assert!(expanded[stats].contains("▤ 0"));
    let selected_stats = stats + 1;
    assert!(
        expanded[selected_stats].contains("  ⧉ subagents (1) · ⧖ waits (2)")
            && expanded[selected_stats].contains("$0.42")
    );
    assert!(expanded[selected_stats + 1].contains("◷ timer · in 12m"));
    assert!(expanded[selected_stats + 2].contains(&shell_lead(&theme, "shell · make")));
    assert!(expanded[selected_stats + 3].contains("      make check"));
    // The current-round finished child lists unasked on one line below the waits.
    assert!(expanded[selected_stats + 4].contains("inspect the renderer"));
    assert_eq!(
        expanded.len(),
        selected_stats + 5,
        "a command wait carries its command on line 2 and the finished child stays one line"
    );

    for (width, expected_left, expected_right) in [
        (23, "▌  ⧉ 1 · ⧖ 2", ""),
        (24, "▌  ⧉ 1 · ⧖ 2", "✓ done (1)"),
        (30, "▌  ⧉ 1 · ⧖ 2", "✓ done (1)"),
        (31, "▌  ⧉ 1 · ⧖ 2", "✓ done (1)  $0.42"),
        (46, "▌  ⧉ 1 · ⧖ 2", "✓ done (1)  $0.42"),
        (50, "▌  ⧉ 1 · ⧖ 2", "✓ done (1)  $0.42"),
        (51, "▌  ⧉ subagents (1) · ⧖ waits (2)", "✓ done (1)  $0.42"),
    ] {
        let narrow = group_lines_at_width(&snapshot, &theme, 0, width);
        let narrow_text = line_texts(&narrow);
        let line = narrow_text[selected_stats].strip_suffix('▐').unwrap();
        let trimmed = line.trim_end();
        if expected_right.is_empty() {
            assert_eq!(trimmed, expected_left, "pane width {width}: {line:?}");
        } else {
            let left = trimmed
                .strip_suffix(expected_right)
                .unwrap_or_else(|| {
                    panic!("pane width {width}: missing {expected_right:?} in {line:?}")
                })
                .trim_end();
            assert_eq!(left, expected_left, "pane width {width}: {line:?}");
        }
        assert_eq!(narrow[selected_stats].width(), width);
        let collapsed = line_texts(&group_lines_at_width(&snapshot, &theme, usize::MAX, width));
        assert_eq!(
            narrow_text[selected_stats]
                .chars()
                .skip(1)
                .take(width - 2)
                .collect::<String>(),
            collapsed[stats]
                .chars()
                .skip(1)
                .take(width - 2)
                .collect::<String>(),
        );
    }

    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)
        [0]
    .as_agent_mut()
    .unwrap()
    .pending_waits
    .push(PendingWait {
        class: crate::agents::PendingWaitClass::Sleeping,
        name: "signal".to_owned(),
        trigger: PendingWaitTrigger::Signal {
            selector: "pr.merged".to_owned(),
        },
        armed_at: Some(fixed_now()),
    });
    let stats = selected_stats;
    let with_signal = group_lines_paged(&snapshot, &theme, 0);
    let with_signal_text = line_texts(&with_signal);
    assert!(with_signal_text[stats].contains("⧖ waits (3)"));
    let style = theme.styled(Component::WaitHeader, Modifier::empty());
    for (offset, glyph) in [
        (1, theme.glyph(GlyphRole::CardWaitTimer).to_owned()),
        (2, role_glyph(&theme, AnimationRole::Working, 0)),
        (4, theme.glyph(GlyphRole::CardWaitSignal).to_owned()),
    ] {
        let lead = with_signal[stats + offset]
            .spans
            .iter()
            .find(|span| span.content == glyph)
            .unwrap();
        assert_eq!(lead.style.fg, style.fg);
        assert_eq!(lead.style.add_modifier, style.add_modifier);
    }
    assert!(with_signal_text[stats + 4].contains("⌁ signal · pr.merged"));
    assert!(
        with_signal_text[stats + 1..=stats + 4]
            .iter()
            .all(|line| !line.contains(theme.glyph(GlyphRole::CardWaits)))
    );

    let card = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap();
    card.pending_waits.clear();
    // With the waits gone, the current-round finished child keeps `⧉ subagents (1)`.
    let cleared = line_texts(&group_lines_paged(&snapshot, &theme, 0));
    assert!(
        cleared[stats].contains("  ⧉ subagents (1)")
            && cleared[stats].trim_end_matches('▐').ends_with("$0.42"),
        "{}",
        cleared[stats]
    );
    assert!(!cleared.iter().any(|line| line.contains("⧖")));

    // Once that child belongs to an earlier round, the opened card keeps its total count,
    // done mark, and cost.
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap()
    .sub_agents[0]
        .prior_turn = true;
    let cleared = line_texts(&group_lines_paged(&snapshot, &theme, 0));
    assert!(
        cleared[stats].contains("  ⧉ subagents (1) ")
            && cleared[stats]
                .trim_end_matches('▐')
                .ends_with("✓ done (1)  $0.42"),
        "{}",
        cleared[stats]
    );
    let narrow = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 36));
    assert!(
        narrow[stats].starts_with("▌  ⧉ 1 ")
            && narrow[stats]
                .trim_end_matches('▐')
                .ends_with("✓ done (1)  $0.42")
            && !narrow[stats].contains("subagents"),
        "{}",
        narrow[stats]
    );
}

#[test]
fn wait_entries_show_trigger_program_and_command() {
    let mut parent = agent(
        "claude-1",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("working"),
    );
    parent.pending_waits = vec![
        PendingWait {
            class: crate::agents::PendingWaitClass::Sleeping,
            name: "timer".to_owned(),
            trigger: PendingWaitTrigger::Timer {
                due: fixed_now() + Duration::from_secs(720),
                delay: Some("30m".to_owned()),
            },
            armed_at: Some(fixed_now() - Duration::from_secs(1080)),
        },
        PendingWait {
            class: crate::agents::PendingWaitClass::Working,
            name: "command".to_owned(),
            trigger: PendingWaitTrigger::Command {
                command: "/usr/bin/cargo xtask gate --name foo_test".to_owned(),
                label: None,
            },
            armed_at: Some(fixed_now() - Duration::from_secs(240)),
        },
        PendingWait {
            class: crate::agents::PendingWaitClass::Sleeping,
            name: "signal".to_owned(),
            trigger: PendingWaitTrigger::Signal {
                selector: "pr.merged".to_owned(),
            },
            armed_at: Some(fixed_now() - Duration::from_secs(3600)),
        },
    ];
    let mut snapshot = snapshot_with(vec![parent]);
    let theme = Theme::fixed(false);
    let lines = group_lines(&snapshot, &theme, 0);
    let rows = line_texts(&lines);
    let start = rows
        .iter()
        .position(|line| line.contains("◷ timer · in 12m"))
        .unwrap();
    for (offset, label, seconds, elapsed) in [
        (0, "◷ timer · in 12m".to_owned(), 1080, "18m"),
        (1, shell_lead(&theme, "shell · cargo"), 240, "4m"),
        (3, "⌁ signal · pr.merged".to_owned(), 3600, "1h"),
    ] {
        assert!(
            rows[start + offset].contains(&label),
            "{}",
            rows[start + offset]
        );
        assert!(rows[start + offset].ends_with(&format!(
            "{} {elapsed:>3}▐",
            elapsed_glyph(&theme, seconds, ATTENTION_AGE_CEILING_SECS)
        )));
        assert_eq!(lines[start + offset].width(), 54);
        let clock = format!(
            "{} {elapsed:>3}",
            elapsed_glyph(&theme, seconds, ATTENTION_AGE_CEILING_SECS)
        );
        assert_eq!(
            lines[start + offset]
                .spans
                .iter()
                .find(|span| span.content == clock)
                .unwrap()
                .style
                .fg,
            theme.muted().fg
        );
    }
    assert_eq!(rows.len(), start + 4, "only the shell takes two lines");
    assert!(rows[start + 2].contains("      cargo xtask gate --name foo_test"));
    assert!(!rows[start + 1].contains("/usr/bin"));
    assert_snapshot("wait_entries", snapshot_to_screen(&snapshot, 54, 25));
    let cost_rolls = CostRolls::default();
    let lead_style = theme.styled(Component::WaitHeader, Modifier::empty());
    let mut frames = Vec::new();
    for phase in [0, 7] {
        let ctx = test_row_ctx(&snapshot, &theme, 54, 0, phase, &cost_rolls);
        let block = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None);
        let lead = &block.lines[start + 1].spans[2];
        assert_eq!(
            lead.content,
            role_glyph(&theme, AnimationRole::Working, phase)
        );
        assert_eq!(lead.style.fg, lead_style.fg);
        assert_eq!(lead.style.add_modifier, lead_style.add_modifier);
        frames.push(block.lines[start..=start + 3].to_vec());
    }
    assert_eq!(frames[0][0], frames[1][0], "a timer lead is static");
    assert_eq!(frames[0][3], frames[1][3], "a signal lead is static");
    assert_ne!(frames[0][1], frames[1][1], "a shell animates");

    let narrow = group_lines_at_width(&snapshot, &theme, 0, 24);
    let narrow_text = line_texts(&narrow);
    assert!(narrow_text[start + 3].contains("⌁ signal"));
    assert!(narrow_text[start + 3].ends_with("1h▐"));
    assert!(narrow_text[start + 1].contains(&shell_lead(&theme, "shell")));
    assert!(!narrow_text[start + 1].contains("foo_test"));
    assert!(
        narrow[start..=start + 3]
            .iter()
            .all(|line| line.width() == 24)
    );

    snapshot.now += Duration::from_secs(720);
    let advanced = line_texts(&group_lines(&snapshot, &theme, 0));
    assert!(advanced[start].contains("◷ timer · due"));
    assert!(advanced[start].ends_with("30m▐"));
    assert!(advanced[start + 3].ends_with("1h▐"));
    assert!(advanced[start + 1].ends_with("16m▐"));
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap()
    .pending_waits[0]
        .trigger = PendingWaitTrigger::Timer {
        due: snapshot.now,
        delay: None,
    };
    assert!(line_texts(&group_lines(&snapshot, &theme, 0))[start].contains("◷ timer · due"));
    for (command, detail) in [
        ("env A=b /usr/bin/cargo build", "env A=b cargo build"),
        ("sh -c '/usr/bin/cargo build'", "sh -c 'cargo build'"),
    ] {
        std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )[0]
        .as_agent_mut()
        .unwrap()
        .pending_waits[1]
            .trigger = PendingWaitTrigger::Command {
            command: command.to_owned(),
            label: None,
        };
        let wrapped = line_texts(&group_lines(&snapshot, &theme, 0));
        assert!(wrapped[start + 2].contains(detail));
    }
}

#[test]
fn wait_entry_without_armed_at_has_no_clock() {
    let mut parent = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("working"),
    );
    parent.pending_waits.push(PendingWait {
        class: crate::agents::PendingWaitClass::Sleeping,
        name: "signal".to_owned(),
        trigger: PendingWaitTrigger::Signal {
            selector: "pr.merged".to_owned(),
        },
        armed_at: None,
    });
    let snapshot = snapshot_with(vec![parent]);
    let rows = line_texts(&group_lines(&snapshot, &Theme::fixed(false), 0));
    let stats = rows
        .iter()
        .position(|line| line.contains("waits (1)"))
        .unwrap();
    assert_eq!(rows[stats].trim_matches(['▌', '▐', ' ']), "⧖ waits (1)");
    assert_eq!(
        rows[stats + 1].trim_matches(['▌', '▐', ' ']),
        "⌁ signal · pr.merged"
    );
    let narrow = line_texts(&group_lines_at_width(
        &snapshot,
        &Theme::fixed(false),
        0,
        36,
    ));
    assert_eq!(narrow[stats].trim_matches(['▌', '▐', ' ']), "⧖ 1");

    let theme = Theme::fixed_for_theme(
        false,
        &toml::from_str::<crate::config::ThemeConfig>("[glyphs.unicode.value]\nseam = '|'")
            .unwrap(),
    );
    let rows = line_texts(&group_lines(&snapshot, &theme, 0));
    assert!(rows[stats + 1].contains("signal | pr.merged"));
}

#[test]
fn shell_waits_draw_as_shells_headed_by_label_else_command() {
    let mut parent = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("working"),
    );
    parent.pending_waits = vec![
        PendingWait {
            class: crate::agents::PendingWaitClass::Working,
            name: "shell-bare".to_owned(),
            trigger: PendingWaitTrigger::Command {
                command: "/usr/bin/test -f ready".to_owned(),
                label: None,
            },
            armed_at: None,
        },
        PendingWait {
            class: crate::agents::PendingWaitClass::Working,
            name: "shell-labeled".to_owned(),
            trigger: PendingWaitTrigger::Command {
                command: "! systemctl is-active --quiet abyssal-verify-boros".to_owned(),
                label: Some("verify boros".to_owned()),
            },
            armed_at: None,
        },
    ];
    let snapshot = snapshot_with(vec![parent]);
    let theme = Theme::fixed(false);
    let rows = line_texts(&group_lines(&snapshot, &theme, 0));
    let start = rows
        .iter()
        .position(|line| line.contains("shell · test"))
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert!(rows[start + 1].contains("      test -f ready"));
    assert!(
        rows[start + 2].contains("shell · verify boros"),
        "{rows:#?}"
    );
    assert!(rows[start + 3].contains("      ! systemctl is-active --quiet abyssal"));
    assert_eq!(rows.len(), start + 4);
}

#[test]
fn long_wait_clocks_and_child_runtimes_stay_muted() {
    let mut parent = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("working"),
    );
    let started = fixed_now() - Duration::from_secs(7200);
    parent.pending_waits.push(PendingWait {
        class: crate::agents::PendingWaitClass::Sleeping,
        name: "timer".to_owned(),
        trigger: PendingWaitTrigger::Timer {
            due: fixed_now() + Duration::from_secs(7200),
            delay: None,
        },
        armed_at: Some(started),
    });
    let mut child = agent(
        "child-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        None,
        Some("Explore"),
    );
    child.parent_agent_id = Some("claude-1".into());
    child.launch_depth = Some(1);
    child.subagent_started_at = Some(started);
    let snapshot = snapshot_with(vec![parent, child]);
    let theme = Theme::fixed(false);
    let lines = group_lines(&snapshot, &theme, 0);
    let clock = "●  2h";
    let tones: Vec<_> = lines
        .iter()
        .flat_map(|line| &line.spans)
        .filter(|span| span.content == clock)
        .map(|span| span.style.fg)
        .collect();
    assert_eq!(tones, vec![theme.muted().fg]);
    let runtime = lines
        .iter()
        .flat_map(|line| &line.spans)
        .find(|span| span.content == "   2h")
        .expect("a healthy child's runtime has no face");
    assert_eq!(runtime.style.fg, theme.muted().fg);
}

#[test]
fn background_shells_join_the_shell_jobs_and_the_count() {
    let mut parent = agent(
        "claude-1",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("finished work"),
    );
    parent.pending_waits = vec![
        PendingWait {
            class: crate::agents::PendingWaitClass::Sleeping,
            name: "timer".to_owned(),
            trigger: PendingWaitTrigger::Timer {
                due: fixed_now() + Duration::from_secs(720),
                delay: None,
            },
            armed_at: Some(fixed_now()),
        },
        PendingWait {
            class: crate::agents::PendingWaitClass::Working,
            name: "command".to_owned(),
            trigger: PendingWaitTrigger::Command {
                command: "make check".to_owned(),
                label: None,
            },
            armed_at: Some(fixed_now()),
        },
        PendingWait {
            class: crate::agents::PendingWaitClass::Sleeping,
            name: "signal".to_owned(),
            trigger: PendingWaitTrigger::Signal {
                selector: "pr.merged".to_owned(),
            },
            armed_at: Some(fixed_now()),
        },
    ];
    parent.background_shells = vec![
        BackgroundShell {
            id: "b1".to_owned(),
            command: Some("/usr/bin/cargo test --workspace".to_owned()),
            description: Some("Run the test suite".to_owned()),
            started_at: fixed_now() - Duration::from_secs(300),
        },
        BackgroundShell {
            id: "b2".to_owned(),
            command: Some("cat <<'EOF' > notes\nfoo\nEOF".to_owned()),
            description: Some("  ".to_owned()),
            started_at: fixed_now() - Duration::from_secs(120),
        },
        BackgroundShell {
            id: "b3".to_owned(),
            command: None,
            description: None,
            started_at: fixed_now() - Duration::from_secs(60),
        },
    ];
    let snapshot = snapshot_with(vec![parent]);
    let theme = Theme::fixed(false);

    let collapsed = line_texts(&group_lines(&snapshot, &theme, usize::MAX));
    assert!(collapsed.iter().any(|line| line.contains("⧖ waits (6)")));
    assert!(
        collapsed
            .iter()
            .any(|line| line.contains("wakes after make check"))
    );
    assert!(!collapsed.iter().any(|line| line.contains("shell · make")));

    let lines = group_lines(&snapshot, &theme, 0);
    let rows = line_texts(&lines);
    let timer = rows
        .iter()
        .position(|line| line.contains("◷ timer · in 12m"))
        .unwrap();
    assert!(rows[timer + 1].contains(&shell_lead(&theme, "shell · make")));
    assert!(rows[timer + 3].contains(&shell_lead(&theme, "shell · Run the test suite")));
    assert!(rows[timer + 3].ends_with(&format!(
        "{}  5m▐",
        elapsed_glyph(&theme, 300, ATTENTION_AGE_CEILING_SECS)
    )));
    assert!(rows[timer + 4].contains("      cargo test --workspace"));
    assert!(
        !rows[timer + 4].contains(elapsed_glyph(&theme, 300, ATTENTION_AGE_CEILING_SECS).as_str())
    );
    let detail = lines[timer + 4]
        .spans
        .iter()
        .find(|span| span.content == "cargo test --workspace")
        .unwrap();
    assert_eq!(detail.style.fg, theme.muted().fg);
    assert!(rows[timer + 5].contains(&shell_lead(&theme, "shell · cat")));
    assert!(!rows[timer + 5].contains(char::is_control));
    assert!(rows[timer + 5].ends_with(&format!(
        "{}  2m▐",
        elapsed_glyph(&theme, 120, ATTENTION_AGE_CEILING_SECS)
    )));
    assert!(rows[timer + 7].contains(&shell_lead(&theme, "shell")));
    assert!(rows[timer + 7].ends_with(&format!(
        "{}  1m▐",
        elapsed_glyph(&theme, 60, ATTENTION_AGE_CEILING_SECS)
    )));
    assert!(rows[timer + 8].contains("⌁ signal · pr.merged"));
    assert_eq!(
        rows.len(),
        timer + 9,
        "command and shells with commands take a second line"
    );
    assert!(rows[timer + 6].contains("      cat <<'EOF' > notes foo EOF"));
    assert!(!rows[timer + 7].contains("shell ·"));
    assert!(!rows.iter().any(|line| line.contains("bg")));
    let lead = &lines[timer + 3].spans[2];
    assert_eq!(lead.content, role_glyph(&theme, AnimationRole::Working, 0));
    assert_eq!(lead.style.fg, Some(theme.component(Component::WaitHeader)));
    assert!(lead.style.add_modifier.is_empty());
    assert_snapshot(
        "background_shell_entries",
        snapshot_to_screen(&snapshot, 54, 28),
    );

    let narrow = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 36));
    assert!(
        narrow
            .iter()
            .any(|line| line.trim_matches(['▌', '▐', ' ']) == "⧖ 6")
    );

    let mut shells_only = snapshot.clone();
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut shells_only.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap()
    .pending_waits
    .clear();
    let rows = line_texts(&group_lines(&shells_only, &theme, 0));
    let stats = rows
        .iter()
        .position(|line| line.contains("⧖ waits (3)"))
        .unwrap();
    assert!(rows[stats + 1].contains(&shell_lead(&theme, "shell · Run the test suite")));
}
