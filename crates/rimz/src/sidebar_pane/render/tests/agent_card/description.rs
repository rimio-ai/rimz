use super::*;
use crate::sidebar_pane::render::layout::text_width;
use ratatui::text::Span;

fn waiting_asker() -> AgentState {
    let mut asker = agent(
        "claude-ask",
        "claude",
        AgentStatus::Waiting,
        Some("/repo/main"),
        Some("main"),
        Some("pricing cache"),
    );
    asker.context = Some(claude_context(fixed_now()));
    asker.turn_started_at = Some(fixed_now() - Duration::from_secs(120));
    asker.waiting_since = Some(fixed_now() - Duration::from_secs(60));
    asker.last_activity = asker.waiting_since.unwrap();
    asker.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: "ask_0123456789abcdef".parse().unwrap(),
        kind: crate::agents::AskKind::Question,
        detail: Some("Allow the pricing cache write?".to_owned()),
        native_key: None,
        since: asker.last_activity,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    asker
}

#[test]
fn waiting_question_count_follows_short_text() {
    let mut asker = waiting_asker();
    let ask = asker.open_ask.as_mut().unwrap();
    ask.detail = Some("Q?".to_owned());
    ask.extra_questions = 2;
    let snapshot = snapshot_with(vec![asker]);
    let screen = snapshot_to_screen(&snapshot, 32, 22);
    assert!(screen.contains("Q? +2"), "{screen}");
    assert_eq!(screen.matches("+2").count(), 1);
    assert_snapshot("waiting_question_count_short", screen);
}

#[test]
fn waiting_question_count_survives_wrapping_and_ellipsis() {
    let mut asker = waiting_asker();
    let ask = asker.open_ask.as_mut().unwrap();
    ask.detail = Some(
        concat!(
            "Should I refresh the pricing cache and every downstream consumer before ",
            "continuing the build with the latest complete dataset?"
        )
        .to_owned(),
    );
    ask.extra_questions = 2;
    let snapshot = snapshot_with(vec![asker]);
    let screen = snapshot_to_screen(&snapshot, 32, 22);
    assert!(screen.contains("… +2"), "{screen}");
    assert_eq!(screen.matches("+2").count(), 1);
    assert_snapshot("waiting_question_count_truncated", screen);
}

#[test]
fn waiting_question_count_keeps_two_full_width_lines() {
    let mut asker = waiting_asker();
    let ask = asker.open_ask.as_mut().unwrap();
    ask.detail = Some("Should I refresh the pricing cache before the build?".to_owned());
    ask.extra_questions = 2;
    let snapshot = snapshot_with(vec![asker]);
    let screen = snapshot_to_screen(&snapshot, 32, 22);
    assert!(screen.contains("Should I refresh the pricing"), "{screen}");
    assert!(screen.contains("cache before the build? +2"), "{screen}");
    assert!(!screen.contains('…'), "{screen}");
}

fn narrow_asker_snapshot() -> SidebarSnapshot {
    let mut asker = waiting_asker();
    let ask = asker.open_ask.as_mut().unwrap();
    ask.detail = Some("漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字?".to_owned());
    ask.extra_questions = 2;
    snapshot_with(vec![asker])
}

#[test]
fn waiting_question_count_fits_a_narrow_card() {
    let snapshot = narrow_asker_snapshot();
    let theme = Theme::fixed(false);
    for width in [16, 17, 18] {
        let lines = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width));
        let text = lines.join("\n");
        assert_eq!(text.matches("+2").count(), 1, "{text}");
        assert!(lines.iter().all(|line| text_width(line) <= width), "{text}");
    }
    assert_snapshot(
        "waiting_question_count_narrow",
        snapshot_to_screen(&snapshot, 16, 22),
    );
}

#[test]
fn a_narrow_frame_resolves_clicks_on_the_rows_it_painted() {
    let snapshot = narrow_asker_snapshot();
    let mut view = selected_ui();
    let mut ui = fixed_theme_ui(&snapshot, &UiState::default());
    let theme = ui.theme(&snapshot.theme);
    let composed = compose_lines(&snapshot, None, &view, &ui, theme.as_ref(), 16, 22);
    let mut terminal = Terminal::new(TestBackend::new(16, 22)).unwrap();
    draw_to_terminal(&mut terminal, &snapshot, None, &mut view, &mut ui).unwrap();
    let buffer = terminal.backend().buffer().clone();
    let rows = ui
        .frame_rows(&buffer)
        .map(|row| row.plain_text())
        .collect::<Vec<_>>();
    for (index, row) in rows.iter().enumerate() {
        let card = row.starts_with(['▌', '▎']);
        let target = ui.interactions.target_at(1, u16::try_from(index).unwrap());
        assert_eq!(
            target == Some(HitTarget::Row(0)),
            card,
            "row {index} {row:?} resolves to {target:?}\n{rows:#?}"
        );
    }
    let last = line_texts(&composed.lines).pop().unwrap();
    assert_eq!(
        rows.last().unwrap().trim_end(),
        last.trim_end(),
        "{rows:#?}"
    );
}

#[test]
fn waiting_question_wraps_naturally_without_its_preamble() {
    for width in [32, 46, 48] {
        let mut asker = waiting_asker();
        asker.open_ask.as_mut().unwrap().detail = Some(
            "The cache is ready. Should I keep the current pricing cache for this run? More details follow.".into(),
        );
        let snapshot = snapshot_with(vec![asker]);
        let theme = Theme::fixed(false);
        let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width));
        let shown = text
            .iter()
            .map(|line| line.trim_matches(['▌', '▐', ' ']))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            shown.contains("Should I keep the current pricing cache for this run?"),
            "{text:?}"
        );
        let question = text
            .iter()
            .position(|line| line.contains("Should I"))
            .unwrap();
        assert!(text[question + 1].contains('?'), "{text:?}");
        assert!(text[question + 2].contains('%'), "{text:?}");
        assert!(
            !shown.contains("ready") && !shown.contains("details") && !shown.contains('…'),
            "{text:?}"
        );
        assert_snapshot(
            &format!("waiting_question_{width}"),
            snapshot_to_screen(&snapshot, width as u16, 22),
        );
    }
}

#[test]
fn a_raised_brief_shows_whole_though_its_first_sentence_ends_early() {
    let mut asker = waiting_asker();
    asker.status = AgentStatus::Idle;
    asker.open_ask = None;
    asker.waiting_since = None;
    asker.raised_ask = Some(crate::agents::state::RaisedAsk {
        ask_id: "ask_0123456789abcdef".parse().unwrap(),
        state: crate::agents::state::RaisedAskState::Open,
        raised_at: asker.last_activity,
        basis_at: asker.last_activity,
        opened_at: Some(asker.last_activity),
        raised_by: None,
        text: Some("The cache is ready. Should I keep it? More details follow.".into()),
        brief: Some("Keep the cache? Or rebuild it?".into()),
    });
    let snapshot = snapshot_with(vec![asker]);
    let theme = Theme::fixed(false);
    let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 32));
    let shown = text
        .iter()
        .map(|line| line.trim_matches(['▌', '▐', ' ']))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(shown.contains("Keep the cache? Or rebuild it?"), "{text:?}");
    assert_snapshot("raised_brief_whole", snapshot_to_screen(&snapshot, 32, 22));
}

#[test]
fn waiting_description_marks_omitted_lines_and_wide_words() {
    for (name, detail) in [
        (
            "prose",
            "Bash: allow the pricing cache write and refresh every downstream consumer before continuing the build with the latest complete dataset",
        ),
        (
            "word",
            "漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字 done",
        ),
    ] {
        let mut asker = waiting_asker();
        asker.open_ask.as_mut().unwrap().detail = Some(detail.into());
        let snapshot = snapshot_with(vec![asker]);
        let theme = Theme::fixed(false);
        let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 32));
        let description = text
            .iter()
            .position(|line| line.contains(if name == "prose" { "Bash:" } else { "漢字" }))
            .unwrap();
        assert!(
            text[description + 1]
                .trim_end_matches(['▐', ' '])
                .ends_with('…'),
            "{text:?}"
        );
        assert_snapshot(
            &format!("waiting_truncated_{name}"),
            snapshot_to_screen(&snapshot, 32, 22),
        );
    }
}

#[test]
fn waiting_card_description_prefers_open_ask_to_session_name() {
    let snapshot = snapshot_with(vec![waiting_asker()]);
    assert_eq!(
        snapshot.rows().next().unwrap().status(),
        Some(AgentStatus::Waiting)
    );
    let theme = Theme::fixed(false);
    let lines = group_lines(&snapshot, &theme, 0);
    let text = line_texts(&lines);
    let identity = text
        .iter()
        .position(|line| line.contains("? claude"))
        .unwrap();
    assert!(text[identity + 1].contains("Allow the pricing cache write?"));
    assert!(!text.iter().any(|line| line.contains("store refactor")));
    assert!(
        !span_for(&lines, "Allow the pricing cache write?")
            .style
            .add_modifier
            .contains(Modifier::ITALIC)
    );

    let mut multiline = waiting_asker();
    multiline.open_ask.as_mut().unwrap().detail = Some("Which approach?\n1. merge".to_owned());
    let snapshot = snapshot_with(vec![multiline]);
    let text = line_texts(&group_lines(&snapshot, &theme, 0));
    assert!(
        text.iter().any(|line| line.contains("Which approach?")),
        "{text:?}"
    );
    assert!(
        !text.iter().any(|line| line.contains("1. merge")),
        "{text:?}"
    );
    let question = text
        .iter()
        .position(|line| line.contains("Which approach?"))
        .unwrap();
    assert!(text[question + 1].contains('%'), "{text:?}");
    assert_snapshot(
        "waiting_short_question",
        snapshot_to_screen(&snapshot, 32, 22),
    );
}

#[test]
fn stale_waiting_card_description_returns_to_session_name() {
    let mut asker = waiting_asker();
    asker.last_activity = fixed_now() - Duration::from_secs(30);
    assert!(!asker.is_awaiting_input());
    let snapshot = snapshot_with(vec![asker]);
    let rendered = snapshot_to_screen(&snapshot, 54, 17);
    assert!(rendered.contains("store refactor"), "{rendered}");
    assert!(
        !rendered.contains("Allow the pricing cache write?"),
        "{rendered}"
    );
}

#[test]
fn failed_card_description_keeps_error_over_stale_ask() {
    let mut asker = waiting_asker();
    asker.status = AgentStatus::Failed;
    asker.context.as_mut().unwrap().turn_error = Some(AgentTurnError {
        model: None,
        ended_turn: false,
        class: TurnErrorClass::Failed,
        at: fixed_now() - Duration::from_secs(10),
        label: Some("API Error: Bad request".to_owned()),
        refill_at: None,
    });
    let snapshot = snapshot_with(vec![asker]);
    assert_eq!(
        snapshot.rows().next().unwrap().status(),
        Some(AgentStatus::Failed)
    );
    let rendered = snapshot_to_screen(&snapshot, 54, 17);
    assert!(rendered.contains("API Error: Bad request"), "{rendered}");
    assert!(
        !rendered.contains("Allow the pricing cache write?"),
        "{rendered}"
    );
}

#[test]
fn render_paused_turn_card_quotes_provider_reason_in_italics() {
    let mut claude = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("db migrate"),
    );
    claude.last_activity = fixed_now() - Duration::from_secs(60);
    let mut context = claude_context(fixed_now());
    context.turn_error = Some(AgentTurnError {
        model: None,
        ended_turn: false,
        class: TurnErrorClass::PausedOverloaded,
        at: fixed_now() - Duration::from_secs(10),
        label: Some("API Error: Overloaded".to_owned()),
        refill_at: None,
    });
    claude.context = Some(context);
    let snapshot = snapshot_with(vec![claude]);
    let rendered = snapshot_to_screen(&snapshot, 54, 17);
    assert!(rendered.contains("API Error: Overloaded"), "{rendered}");
    assert!(!rendered.contains("store refactor"), "{rendered}");
    let theme = Theme::fixed(false);
    let lines = group_lines(&snapshot, &theme, 0);
    assert!(
        span_for(&lines, "API Error: Overloaded")
            .style
            .add_modifier
            .contains(Modifier::ITALIC)
    );
    assert_snapshot("paused_turn_card", rendered);
}

#[test]
fn sleeping_card_describes_its_wait_using_the_snapshot_clock() {
    let mut sleeper = agent(
        "claude-1",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("finished work"),
    );
    sleeper.pending_waits.push(crate::agents::PendingWait {
        class: crate::agents::PendingWaitClass::Sleeping,
        name: "wait-test".to_owned(),
        trigger: crate::agents::PendingWaitTrigger::Timer {
            due: fixed_now() + jiff::SignedDuration::from_mins(12),
            delay: Some("30m".to_owned()),
        },
        armed_at: Some(fixed_now()),
    });
    let mut snapshot = snapshot_with(vec![sleeper]);
    let screen = snapshot_to_screen(&snapshot, 44, 20);
    assert!(screen.contains(Theme::fixed(false).glyph(GlyphRole::StatusSleeping)));
    assert!(screen.contains("wakes in 12m"));
    assert!(screen.contains("⧖ 1"));
    assert!(!screen.contains("finished work"));
    assert_snapshot("sleeping_card", screen);

    let theme = Theme::fixed(false);
    let lines = group_lines(&snapshot, &theme, 0);
    let style = span_for(&lines, "wakes in 12m").style;
    assert_eq!(style.fg, theme.body().fg);
    assert!(style.add_modifier.contains(Modifier::ITALIC));

    snapshot.now += jiff::SignedDuration::from_mins(12);
    assert!(snapshot_to_screen(&snapshot, 44, 20).contains("wakes now"));

    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap()
    .pending_waits[0]
        .trigger = crate::agents::PendingWaitTrigger::Signal {
        selector: "pr.merged".to_owned(),
    };
    let lines = group_lines(&snapshot, &theme, 0);
    assert!(
        line_texts(&lines)
            .iter()
            .any(|line| line.contains("wakes on pr.merged"))
    );
    let headline = span_for(&lines, "wakes on pr.merged");
    assert_eq!(headline.style.fg, theme.body().fg);
    assert!(headline.style.add_modifier.contains(Modifier::ITALIC));

    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap()
    .turn_error_label = Some("api error".to_owned());
    let screen = snapshot_to_screen(&snapshot, 44, 20);
    assert!(screen.contains("api error"));
    assert!(!screen.contains("wakes"));

    for status in [
        AgentStatus::Running,
        AgentStatus::Waiting,
        AgentStatus::Failed,
    ] {
        let card = std::sync::Arc::make_mut(
            &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
        )[0]
        .as_agent_mut()
        .unwrap();
        card.turn_error_label = None;
        card.status = status;
        let screen = snapshot_to_screen(&snapshot, 44, 20);
        assert!(screen.contains("finished work"), "{status:?}: {screen}");
        assert!(!screen.contains("wakes"), "{status:?}: {screen}");
        assert!(screen.contains("⧖ 1"), "{status:?}: {screen}");
    }
}

#[test]
fn line_one_prefers_session_name_over_task() {
    let mut claude = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("db migrate"),
    );
    claude.context = Some(claude_context(fixed_now()));
    let snapshot = snapshot_with(vec![claude]);
    let rendered = snapshot_to_screen(&snapshot, 44, 15);

    assert!(rendered.contains("store refactor"));
    assert!(!rendered.contains("db migrate"));
}
/// An unnamed session whose turn has ended (the activity-bound `task` cleared)
/// keeps its latest prompt on line two instead of falling to an em dash, until
/// a real session name exists.
#[test]
fn line_two_falls_back_to_the_latest_prompt_when_unnamed() {
    let mut claude = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        None, // idle cleared the task; no session name (no context)
    );
    claude.prompt = Some("wire the relay".to_owned());
    let snapshot = snapshot_with(vec![claude]);
    let rendered = snapshot_to_screen(&snapshot, 44, 15);

    assert!(rendered.contains("wire the relay"));
    assert!(
        !rendered.contains('—'),
        "the prompt stands in for the em dash"
    );
}

#[test]
fn line_two_uses_launch_description_before_task_and_prompt() {
    let mut claude = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("db migrate"),
    );
    claude.description = Some("port auth".to_owned());
    claude.prompt = Some("wire the relay".to_owned());
    let rendered = snapshot_to_screen(&snapshot_with(vec![claude]), 44, 15);

    assert!(rendered.contains("port auth"));
    assert!(!rendered.contains("db migrate"));
    assert!(!rendered.contains("wire the relay"));
}

#[test]
fn line_two_rich_context_replaces_launch_description() {
    let mut preview = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("db migrate"),
    );
    preview.description = Some("port auth".to_owned());
    let mut preview_context = claude_context(fixed_now());
    preview_context.session_preview = Some("thread preview".to_owned());
    preview_context.session_name = Some("thread name".to_owned());
    preview.context = Some(preview_context);
    let rendered = snapshot_to_screen(&snapshot_with(vec![preview]), 44, 15);

    assert!(rendered.contains("thread name"));
    assert!(!rendered.contains("thread preview"));
    assert!(!rendered.contains("port auth"));

    let mut named = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("db migrate"),
    );
    named.description = Some("port auth".to_owned());
    let mut named_context = claude_context(fixed_now());
    named_context.session_preview = Some("thread preview".to_owned());
    named_context.session_name = None;
    named.context = Some(named_context);
    let rendered = snapshot_to_screen(&snapshot_with(vec![named]), 44, 15);

    assert!(rendered.contains("thread preview"));
    assert!(!rendered.contains("port auth"));
}

#[test]
fn pre_prompt_rich_context_cannot_reshape_a_fresh_card() {
    let mut kimi = agent(
        "kimi-1",
        "kimi",
        AgentStatus::Idle,
        Some("/repo/main"),
        Some("main"),
        None,
    );
    let mut context = codex_context(fixed_now());
    context.source = "kimi".to_owned();
    context.session_preview = Some("New Session".to_owned());
    context.session_name = Some("Automatic title".to_owned());
    context.model_id = None;
    context.model_display_name = None;
    context.effort = None;
    context.rate_limits = None;
    kimi.context = Some(context);
    let snapshot = snapshot_with(vec![kimi]);
    let theme = Theme::fixed(true);

    let unselected = line_texts(&group_lines(&snapshot, &theme, usize::MAX))
        .into_iter()
        .skip(1)
        .collect::<Vec<_>>();
    assert_eq!(unselected.len(), 1, "{}", unselected.join("\n"));
    assert!(!unselected.iter().any(|line| line.contains("New Session")));

    let selected = line_texts(&group_lines(&snapshot, &theme, 0))
        .into_iter()
        .skip(1)
        .collect::<Vec<_>>();
    assert_eq!(selected.len(), 1, "{}", selected.join("\n"));
    assert!(!selected.iter().any(|line| line.contains("New Session")));
}

#[test]
fn line_two_rejects_skill_blocks_at_renderer_backstop() {
    let codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some(
            "<skill name=\"merge\" Location=\"/home/u/.agents/skills/merge/SKILL.md\">body</skill>",
        ),
    );
    let rendered = snapshot_to_screen(&snapshot_with(vec![codex]), 44, 15);

    assert!(!rendered.contains("<skill"));
    assert!(
        rendered.contains("—"),
        "the rejected control block falls through to the empty description:\n{rendered}"
    );
}

#[test]
fn line_two_control_characters_collapse_before_framing() {
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("db migrate"),
    );
    let mut context = codex_context(fixed_now());
    context.session_preview = Some("ship\nwide\tlabel\rnow\u{0007}".to_owned());
    codex.context = Some(context);
    let rendered = snapshot_to_screen(&snapshot_with(vec![codex]), 44, 15);
    let line = rendered
        .lines()
        .find(|line| line.contains("ship wide label now"))
        .unwrap_or_else(|| panic!("single-line description rendered:\n{rendered}"));

    assert_eq!(
        line.chars().nth(43),
        Some('▐'),
        "the selected card's right rail stays in the final column:\n{rendered}"
    );
    for leaked in ['\n', '\r', '\t', '\u{0007}'] {
        assert!(
            !line.contains(leaked),
            "description line contains no control character {leaked:?}: {line:?}"
        );
    }
}

fn rendered_group_lines_with(
    snapshot: &SidebarSnapshot,
    theme: &Theme,
    phase: u64,
) -> Vec<Line<'static>> {
    let cost_rolls = CostRolls::default();
    let ctx = test_row_ctx(snapshot, theme, 54, 0, phase, &cost_rolls);
    worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None).lines
}

/// A theme config pinning the unread effect to `blink`, so a test reads one
/// whole-word definition span and the 2-pole weight toggle rather than the
/// default per-character shimmer.
fn blink_theme() -> crate::config::ThemeConfig {
    let mut theme = crate::config::ThemeConfig::default();
    theme.animations.unread = Some(crate::config::UnreadEffect::Blink);
    theme
}

fn rendered_group_lines_blink_no_color(
    snapshot: &SidebarSnapshot,
    phase: u64,
) -> Vec<Line<'static>> {
    rendered_group_lines_with(
        snapshot,
        &Theme::fixed_for_theme(true, &blink_theme()),
        phase,
    )
}

fn span_for<'a>(lines: &'a [Line<'static>], text: &str) -> &'a Span<'static> {
    lines
        .iter()
        .flat_map(|line| line.spans.iter())
        .find(|span| span.content.as_ref() == text)
        .unwrap_or_else(|| panic!("span {text:?} present"))
}

#[test]
fn parked_background_marker_falls_back_to_unicode() {
    let mut claude = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("done"),
    );
    claude.phase = crate::agents::TurnPhase::Parked;
    let snapshot = snapshot_with(vec![claude]);
    let theme = Theme::fixed_for_theme(
        true,
        &crate::config::ThemeConfig {
            glyphs: crate::config::ThemeGlyphsConfig {
                set: Some("nerd_font".to_owned()),
                ..crate::config::ThemeGlyphsConfig::default()
            },
            ..crate::config::ThemeConfig::default()
        },
    );
    let rendered = rendered_group_lines_with(&snapshot, &theme, 0)
        .into_iter()
        .map(|line| {
            line.spans
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");

    // `card.parked_bg` sits outside the curated Nerd Font overlay, so the parked
    // definition keeps its Unicode ellipsis even while the set is active. The
    // stage-fixed placeholder meter uses the overlay's empty-context tile.
    assert!(rendered.contains("\u{f11d9}"), "{rendered}");
    assert!(rendered.contains("⋯ bg"), "{rendered}");
}

#[test]
fn parked_projection_renders_success_with_background_marker() {
    let mut claude = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("done"),
    );
    claude.phase = crate::agents::TurnPhase::Parked;
    let rendered = snapshot_to_screen(&snapshot_with(vec![claude]), 44, 15);

    assert!(rendered.contains('✓'), "{rendered}");
    assert!(rendered.contains("⋯ bg"), "{rendered}");
}

#[test]
fn unread_descriptor_grows_bold_without_dimming() {
    // A single actionable row leads, so it carries the 2-pole blink the lead row
    // keeps under `blink`; a non-lead unread row would settle to a steady crest.
    let agent = agent(
        "claude-1",
        "claude",
        AgentStatus::Failed,
        Some("/repo/main"),
        Some("main"),
        Some("done"),
    );
    let mut unread = snapshot_with(vec![agent.clone()]);
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut unread.worktree_groups)[0].rows)
        [0]
    .unread = true;
    // Under NO_COLOR the blink unread definition shares the lead glyph/name
    // 2-pole toggle through a grow-only weight: plain on the off-pole, bold on
    // the on-pole, never dim.
    let unread_mods: Vec<_> = (0..32)
        .map(|phase| {
            span_for(&rendered_group_lines_blink_no_color(&unread, phase), "done")
                .style
                .add_modifier
        })
        .collect();
    assert!(unread_mods.iter().any(|m| m.contains(Modifier::BOLD)));
    assert!(unread_mods.iter().any(|m| m.is_empty()));
    assert!(unread_mods.iter().all(|m| !m.contains(Modifier::DIM)));

    // A read definition never blinks — its weight is the same at every phase.
    let read = snapshot_with(vec![agent]);
    for phase in 0..32 {
        let modifier = span_for(&rendered_group_lines_blink_no_color(&read, phase), "done")
            .style
            .add_modifier;
        assert!(!modifier.contains(Modifier::BOLD));
    }
}

#[test]
fn unread_descriptor_holds_bold_while_colored_pulse_brightens() {
    let mut theme_config = blink_theme();
    theme_config.mode = crate::config::ThemeMode::Truecolor;
    let theme = Theme::fixed_for_theme(false, &theme_config);
    // The lead unread row — the one that needs an answer — carries the continuous
    // pulse; a `failed` row is actionable, so a single one leads.
    let agent = agent(
        "claude-1",
        "claude",
        AgentStatus::Failed,
        Some("/repo/main"),
        Some("main"),
        Some("done"),
    );
    let mut snapshot = snapshot_with(vec![agent]);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .unread = true;

    let styles: Vec<_> = (0..32)
        .map(|phase| span_for(&rendered_group_lines_with(&snapshot, &theme, phase), "done").style)
        .collect();
    assert!(
        styles
            .iter()
            .all(|style| style.add_modifier == Modifier::BOLD),
        "colored unread descriptors hold bold through the whole pulse"
    );
    assert!(
        styles.iter().any(|style| style.fg != styles[0].fg),
        "the colored pulse changes lightness phase to phase"
    );
    assert!(
        styles
            .iter()
            .all(|style| !style.add_modifier.contains(Modifier::DIM)),
        "the grow-only colored pulse never dims"
    );
}

#[test]
fn unread_turn_error_label_pulses_and_stays_italic() {
    let agent = agent(
        "claude-1",
        "claude",
        AgentStatus::Failed,
        Some("/repo/main"),
        Some("main"),
        Some("done"),
    );
    let mut snapshot = snapshot_with(vec![agent]);
    let row = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0];
    row.unread = true;
    row.as_agent_mut().unwrap().turn_error_label = Some("api error".to_owned());

    let mods: Vec<_> = (0..32)
        .map(|phase| {
            span_for(
                &rendered_group_lines_blink_no_color(&snapshot, phase),
                "api error",
            )
            .style
            .add_modifier
        })
        .collect();
    assert!(
        mods.iter().any(|m| m.contains(Modifier::BOLD)),
        "the unread error label blinks bold throughout the colored pulse"
    );
    assert!(
        mods.iter().all(|m| m.contains(Modifier::ITALIC)),
        "the error-label branch keeps the soft italic style throughout"
    );
}

fn running_with_tool(
    kind: &str,
    description: &str,
    tool: Option<(&str, Option<&str>)>,
) -> AgentState {
    let mut state = agent(
        &format!("{kind}-tool"),
        kind,
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some(description),
    );
    state.role = Some("seat".to_owned());
    state.current_tool = tool.map(|(name, target)| crate::agent_activity::ToolUse {
        name: name.to_owned(),
        target: target.map(str::to_owned),
    });
    state
}

#[test]
fn running_card_renders_current_tool_pinned_right_with_muted_tone_and_zero_height_delta() {
    use crate::config::CardDensityMode;
    use crate::sidebar_pane::render::theme::Component;

    let theme = Theme::fixed(false);
    let with_target = snapshot_with(vec![running_with_tool(
        "claude",
        "implement the fix",
        Some(("Read", Some("src/main.rs"))),
    )]);
    let lines = group_lines_at_width(&with_target, &theme, 0, 54);
    let texts = line_texts(&lines);
    let desc_line = &texts[2];
    assert!(desc_line.contains("implement the fix"), "{texts:?}");
    assert!(desc_line.contains("Read src/main.rs"), "{texts:?}");
    assert_eq!(
        span_for(&lines, "Read src/main.rs").style.fg,
        Some(theme.component(Component::CurrentTool))
    );

    let name_only = snapshot_with(vec![running_with_tool(
        "deepseek",
        "implement the fix",
        Some(("Bash", None)),
    )]);
    let name_lines = group_lines_at_width(&name_only, &theme, 0, 54);
    let name_texts = line_texts(&name_lines);
    assert!(name_texts[2].contains("Bash"), "{name_texts:?}");
    assert!(!name_texts[2].contains("Bash  ▐"), "{name_texts:?}");
    assert_eq!(
        span_for(&name_lines, "Bash").style.fg,
        Some(theme.component(Component::CurrentTool))
    );

    for status in [
        AgentStatus::Waiting,
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Failed,
        AgentStatus::Paused,
    ] {
        let mut state = running_with_tool(
            "claude",
            "implement the fix",
            Some(("Read", Some("src/main.rs"))),
        );
        state.status = status;
        let snap = snapshot_with(vec![state]);
        let rendered = line_texts(&group_lines_at_width(&snap, &theme, 0, 54)).join("\n");
        assert!(
            !rendered.contains("Read src/main.rs"),
            "status {status:?} must hide current_tool:\n{rendered}"
        );
    }

    for modifier in ["stalled", "compacting", "parked", "delegated"] {
        let mut snap = with_target.clone();
        let card = snap.rows_mut().next().unwrap().as_agent_mut().unwrap();
        match modifier {
            "stalled" => card.stalled = true,
            "compacting" => card.compacting = true,
            "parked" => card.phase = crate::agents::TurnPhase::Parked,
            "delegated" => {
                card.delegated_wait = Some(crate::agents::DelegatedWait {
                    child_id: "child-1".to_owned(),
                    kind: crate::ids::AgentKind::new_unchecked("claude"),
                    handle: "@worker".to_owned(),
                    pane: None,
                    start: crate::agents::DelegatedWaitStart::default(),
                    detail: None,
                    own_turn_running: true,
                });
            }
            _ => unreachable!(),
        }
        let rendered = line_texts(&group_lines_at_width(&snap, &theme, 0, 54)).join("\n");
        assert!(
            !rendered.contains("Read src/main.rs"),
            "{modifier} must hide current_tool:\n{rendered}"
        );
    }

    let without_tool = snapshot_with(vec![running_with_tool("claude", "implement the fix", None)]);
    for density in [
        CardDensityMode::Compact,
        CardDensityMode::Auto,
        CardDensityMode::Expanded,
    ] {
        let mut base = without_tool.clone();
        base.theme.display.card_density = density;
        let mut active = with_target.clone();
        active.theme.display.card_density = density;
        for selected in [0, usize::MAX] {
            for width in 12..=80 {
                let base_lines = group_lines_at_width(&base, &theme, selected, width);
                let active_lines = group_lines_at_width(&active, &theme, selected, width);
                assert_eq!(
                    base_lines.len(),
                    active_lines.len(),
                    "height mismatch at density={density:?} selected={selected} width={width}"
                );
            }
        }
        let view = selected_ui();
        let mut ui = fixed_theme_ui(&active, &UiState::default());
        let theme_rc = ui.theme(&active.theme);
        let composed_base = compose_lines(&base, None, &view, &ui, theme_rc.as_ref(), 44, 24);
        let composed_active = compose_lines(&active, None, &view, &ui, theme_rc.as_ref(), 44, 24);
        assert_eq!(
            composed_base.lines.len(),
            composed_active.lines.len(),
            "compose_lines height mismatch at density={density:?}"
        );
    }
}

#[test]
fn current_tool_width_walk_is_monotonic_and_preserves_description_half_and_message_marks() {
    use crate::sidebar_pane::render::theme::Component;

    let theme = Theme::fixed(false);
    let snap = snapshot_with(vec![running_with_tool(
        "claude",
        "implement the authentication timeout fix across handlers",
        Some(("WebFetch", Some("https://example.com/docs/spec"))),
    )]);
    let tool_color = Some(theme.component(Component::CurrentTool));
    let tool_text_at = |snapshot: &SidebarSnapshot, width: usize| -> Option<String> {
        let lines = group_lines_at_width(snapshot, &theme, 0, width);
        lines[2]
            .spans
            .iter()
            .find(|span| span.style.fg == tool_color)
            .map(|span| span.content.to_string())
    };
    let mut prev_stage = 0usize;
    let mut prev_len = 0usize;
    let mut seen_stages = std::collections::BTreeSet::new();
    for width in 10usize..=90 {
        let content_w = width.saturating_sub(2);
        let lines = group_lines_at_width(&snap, &theme, 0, width);
        let desc_plain = line_texts(&lines)[2].clone();
        assert!(
            text_width(&desc_plain) <= width,
            "width {width}: {desc_plain:?}"
        );
        let tool = tool_text_at(&snap, width);
        let (stage, len) = match tool.as_deref() {
            None => (0, 0),
            Some(text) if text == "WebFetch https://example.com/docs/spec" => (4, text_width(text)),
            Some(text) if text.starts_with("WebFetch ") => (3, text_width(text)),
            Some("WebFetch") => (2, text_width("WebFetch")),
            Some(text) => {
                assert!(
                    text_width(text) >= 4,
                    "width {width} cut tool name below stem 4: {text:?}"
                );
                (1, text_width(text))
            }
        };
        if let Some(text) = tool.as_deref() {
            let desc_kept = content_w.saturating_sub(text_width(text) + 1);
            assert!(
                desc_kept >= content_w.div_ceil(2),
                "width {width} left only {desc_kept} cells for description (< half of {content_w}): {desc_plain:?}"
            );
        }
        assert!(
            stage >= prev_stage,
            "non-monotonic stage drop at width {width}: {prev_stage} -> {stage} ({tool:?})"
        );
        if stage == prev_stage {
            assert!(
                len >= prev_len,
                "non-monotonic length shrink at width {width}: {prev_len} -> {len} ({tool:?})"
            );
        }
        seen_stages.insert(stage);
        prev_stage = stage;
        prev_len = len;
    }
    assert_eq!(
        seen_stages,
        std::collections::BTreeSet::from([0, 1, 2, 3, 4]),
        "walk must exercise every tier: dropped, name stem, full name, ellipsized target, full target"
    );

    let mut with_marks = snapshot_with(vec![running_with_tool(
        "claude",
        "implement the fix",
        Some(("Bash", Some("cargo test"))),
    )]);
    with_marks
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .due_messages = 3;
    let mut prev_marks_tool_len = 0usize;
    for width in 16..=64 {
        let lines = group_lines_at_width(&with_marks, &theme, 0, width);
        let desc_plain = line_texts(&lines)[2].clone();
        assert!(
            desc_plain.contains('↧'),
            "width {width} clipped message mark: {desc_plain:?}"
        );
        let len = tool_text_at(&with_marks, width)
            .as_deref()
            .map_or(0, text_width);
        assert!(
            len >= prev_marks_tool_len,
            "non-monotonic tool width with marks at width {width}: {prev_marks_tool_len} -> {len}"
        );
        prev_marks_tool_len = len;
    }
    assert!(
        tool_text_at(&with_marks, 64).as_deref() == Some("Bash cargo test"),
        "wide card draws both current_tool and message marks"
    );
}

#[test]
fn current_tool_equal_card_inputs_render_alike_across_kinds() {
    use crate::agents::{CardValue, ValueState};

    let theme = Theme::fixed(false);
    let desc_line = |snapshot: &SidebarSnapshot| {
        line_texts(&group_lines_at_width(snapshot, &theme, 0, 54))[2].clone()
    };

    let claude_pending =
        snapshot_with(vec![running_with_tool("claude", "implement the fix", None)]);
    let amp_unsupported = snapshot_with(vec![running_with_tool("amp", "implement the fix", None)]);
    assert_eq!(
        claude_pending
            .rows()
            .next()
            .unwrap()
            .value_state(CardValue::CurrentTool, fixed_now()),
        ValueState::Pending
    );
    assert_eq!(
        amp_unsupported
            .rows()
            .next()
            .unwrap()
            .value_state(CardValue::CurrentTool, fixed_now()),
        ValueState::Unsupported
    );
    assert_eq!(
        desc_line(&claude_pending),
        desc_line(&amp_unsupported),
        "pending and unsupported current_tool both draw nothing on the description line"
    );

    let claude_reported = snapshot_with(vec![running_with_tool(
        "claude",
        "implement the fix",
        Some(("Read", Some("src/lib.rs"))),
    )]);
    let deepseek_reported = snapshot_with(vec![running_with_tool(
        "deepseek",
        "implement the fix",
        Some(("Read", Some("src/lib.rs"))),
    )]);
    let amp_reported = snapshot_with(vec![running_with_tool(
        "amp",
        "implement the fix",
        Some(("Read", Some("src/lib.rs"))),
    )]);
    assert_eq!(desc_line(&claude_reported), desc_line(&deepseek_reported));
    assert_eq!(desc_line(&claude_reported), desc_line(&amp_reported));
}

fn waiting_permission_asker(
    kind: &str,
    detail: Option<&str>,
    tool: Option<(&str, Option<&str>)>,
) -> AgentState {
    let mut asker = agent(
        &format!("{kind}-perm"),
        kind,
        AgentStatus::Waiting,
        Some("/repo/main"),
        Some("main"),
        Some("pricing cache"),
    );
    asker.context = Some(claude_context(fixed_now()));
    asker.turn_started_at = Some(fixed_now() - Duration::from_secs(120));
    asker.waiting_since = Some(fixed_now() - Duration::from_secs(60));
    asker.last_activity = asker.waiting_since.unwrap();
    asker.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: "ask_0123456789abcdef".parse().unwrap(),
        kind: crate::agents::AskKind::Permission,
        detail: detail.map(str::to_owned),
        native_key: None,
        since: asker.last_activity,
        granted_mode: None,
        permission_tool: tool.map(|(name, target)| crate::agent_activity::ToolUse {
            name: name.to_owned(),
            target: target.map(str::to_owned),
        }),
        plan_excerpt: None,
    });
    asker
}

#[test]
fn waiting_permission_card_leads_with_permission_tool_and_target_in_two_row_budget() {
    use crate::sidebar_pane::render::theme::Component;

    let theme = Theme::fixed(false);
    let tool_color = Some(theme.component(Component::PermissionTool));

    let with_target = snapshot_with(vec![waiting_permission_asker(
        "claude",
        Some("Bash: cargo test"),
        Some(("Bash", Some("cargo test"))),
    )]);
    let lines = group_lines_at_width(&with_target, &theme, 0, 44);
    let texts = line_texts(&lines);
    let identity = texts.iter().position(|l| l.contains("? claude")).unwrap();
    assert!(texts[identity + 1].contains("Bash cargo test"), "{texts:?}");
    assert!(!texts[identity + 1].contains("Bash:"), "{texts:?}");
    assert!(texts[identity + 2].contains('%'), "{texts:?}");
    assert_eq!(span_for(&lines, "Bash").style.fg, tool_color);
    assert_ne!(span_for(&lines, " cargo test").style.fg, tool_color);

    let url_with_query = snapshot_with(vec![waiting_permission_asker(
        "claude",
        Some("WebFetch: https://example.com/?a=1"),
        Some(("WebFetch", Some("https://example.com/?a=1"))),
    )]);
    let url_texts = line_texts(&group_lines_at_width(&url_with_query, &theme, 0, 56));
    assert!(
        url_texts
            .iter()
            .any(|line| line.contains("WebFetch https://example.com/?a=1")),
        "{url_texts:?}"
    );

    let codex_no_detail = snapshot_with(vec![waiting_permission_asker(
        "codex",
        None,
        Some(("Bash", Some("echo ok"))),
    )]);
    let codex_lines = group_lines_at_width(&codex_no_detail, &theme, 0, 44);
    let codex_texts = line_texts(&codex_lines);
    assert!(
        codex_texts.iter().any(|l| l.contains("Bash echo ok")),
        "{codex_texts:?}"
    );
    assert!(
        !codex_texts.iter().any(|l| l.contains("store refactor")),
        "{codex_texts:?}"
    );
    assert_eq!(span_for(&codex_lines, "Bash").style.fg, tool_color);

    let name_only = snapshot_with(vec![waiting_permission_asker(
        "deepseek",
        Some("bash: Run shell command"),
        Some(("bash", None)),
    )]);
    let name_only_lines = group_lines_at_width(&name_only, &theme, 0, 44);
    let name_only_texts = line_texts(&name_only_lines);
    assert!(
        name_only_texts
            .iter()
            .any(|l| l.trim_matches(['▌', '▐', ' ']) == "bash"),
        "{name_only_texts:?}"
    );
    assert!(
        !name_only_texts
            .iter()
            .any(|l| l.contains("Run shell command")),
        "{name_only_texts:?}"
    );
    assert_eq!(span_for(&name_only_lines, "bash").style.fg, tool_color);

    let mut long_ask = waiting_permission_asker(
        "opencode",
        None,
        Some((
            "shell",
            Some(
                "cargo test --workspace --all-targets && cargo clippy --all-targets -- -D warnings && cargo xtask invariants",
            ),
        )),
    );
    long_ask.open_ask.as_mut().unwrap().extra_questions = 2;
    let mut long_snap = snapshot_with(vec![long_ask]);
    long_snap
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .due_messages = 3;
    let long_lines = group_lines_at_width(&long_snap, &theme, 0, 32);
    let long_texts = line_texts(&long_lines);
    let id_idx = long_texts
        .iter()
        .position(|l| l.contains("? opencode"))
        .unwrap();
    assert!(long_texts[id_idx + 1].contains("shell"), "{long_texts:?}");
    assert!(long_texts[id_idx + 2].contains("… +2"), "{long_texts:?}");
    assert!(long_texts[id_idx + 2].contains("↧ 3"), "{long_texts:?}");
    assert!(long_texts[id_idx + 3].contains('%'), "{long_texts:?}");
    assert_eq!(span_for(&long_lines, "shell").style.fg, tool_color);

    let mut narrow_name = waiting_permission_asker("claude", None, Some(("WebFetch", None)));
    narrow_name.open_ask.as_mut().unwrap().extra_questions = 2;
    let narrow_snap = snapshot_with(vec![narrow_name]);
    for width in 10..=24 {
        let narrow_lines = group_lines_at_width(&narrow_snap, &theme, 0, width);
        let narrow_texts = line_texts(&narrow_lines);
        assert!(
            narrow_texts.iter().all(|l| text_width(l) <= width),
            "width {width}: {narrow_texts:?}"
        );
        let ask_row = &narrow_lines[2];
        assert!(
            ask_row.spans.iter().any(|span| span.style.fg == tool_color),
            "width {width} should keep PermissionTool style: {ask_row:?}"
        );
    }
}

#[test]
fn waiting_permission_tool_preserves_height_cache_and_equal_card_inputs_across_kinds() {
    use crate::agents::{CardValue, ValueState};
    use crate::config::CardDensityMode;

    let theme = Theme::fixed(false);
    let claude_no_tool = snapshot_with(vec![waiting_permission_asker(
        "claude",
        Some("Allow action?"),
        None,
    )]);
    let grok_no_tool = snapshot_with(vec![waiting_permission_asker(
        "grok",
        Some("Allow action?"),
        None,
    )]);
    assert_eq!(
        claude_no_tool
            .rows()
            .next()
            .unwrap()
            .value_state(CardValue::PermissionTool, fixed_now()),
        ValueState::Pending
    );
    assert_eq!(
        grok_no_tool
            .rows()
            .next()
            .unwrap()
            .value_state(CardValue::PermissionTool, fixed_now()),
        ValueState::Unsupported
    );
    let ask_row_plain =
        |snap: &SidebarSnapshot| line_texts(&group_lines_at_width(snap, &theme, 0, 44))[2].clone();
    assert_eq!(ask_row_plain(&claude_no_tool), ask_row_plain(&grok_no_tool));

    let claude_tool = snapshot_with(vec![waiting_permission_asker(
        "claude",
        None,
        Some(("Bash", Some("cargo test"))),
    )]);
    let codex_tool = snapshot_with(vec![waiting_permission_asker(
        "codex",
        None,
        Some(("Bash", Some("cargo test"))),
    )]);
    let grok_tool = snapshot_with(vec![waiting_permission_asker(
        "grok",
        None,
        Some(("Bash", Some("cargo test"))),
    )]);
    assert_eq!(ask_row_plain(&claude_tool), ask_row_plain(&codex_tool));
    assert_eq!(ask_row_plain(&claude_tool), ask_row_plain(&grok_tool));

    let short_ask = snapshot_with(vec![waiting_permission_asker(
        "claude",
        Some("Bash cargo test"),
        None,
    )]);
    for density in [
        CardDensityMode::Compact,
        CardDensityMode::Auto,
        CardDensityMode::Expanded,
    ] {
        let mut plain = short_ask.clone();
        plain.theme.display.card_density = density;
        let mut typed = claude_tool.clone();
        typed.theme.display.card_density = density;
        for width in 14..=64 {
            assert_eq!(
                group_lines_at_width(&plain, &theme, 0, width).len(),
                group_lines_at_width(&typed, &theme, 0, width).len(),
                "height mismatch at density={density:?} width={width}"
            );
        }
    }

    let view = selected_ui();
    let mut ui = fixed_theme_ui(&claude_tool, &UiState::default());
    let theme_rc = ui.theme(&claude_tool.theme);
    let first = compose_lines(&claude_tool, None, &view, &ui, theme_rc.as_ref(), 44, 24);
    let _ = draw_to_terminal(
        &mut Terminal::new(TestBackend::new(44, 24)).unwrap(),
        &claude_tool,
        None,
        &mut selected_ui(),
        &mut ui,
    );
    let _ = draw_to_terminal(
        &mut Terminal::new(TestBackend::new(44, 24)).unwrap(),
        &claude_tool,
        None,
        &mut selected_ui(),
        &mut ui,
    );
    assert!(
        !ui.card_heights.hits.is_empty(),
        "second draw must hit CardHeights cache"
    );
    let second = compose_lines(&claude_tool, None, &view, &ui, theme_rc.as_ref(), 44, 24);
    assert_eq!(first.lines.len(), second.lines.len());
}

fn waiting_plan_asker(kind: &str, detail: Option<&str>, plan_excerpt: Option<&str>) -> AgentState {
    let mut asker = agent(
        &format!("{kind}-plan"),
        kind,
        AgentStatus::Waiting,
        Some("/repo/main"),
        Some("main"),
        Some("pricing cache"),
    );
    asker.context = Some(claude_context(fixed_now()));
    asker.turn_started_at = Some(fixed_now() - Duration::from_secs(120));
    asker.waiting_since = Some(fixed_now() - Duration::from_secs(60));
    asker.last_activity = asker.waiting_since.unwrap();
    asker.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: "ask_0123456789abcdef".parse().unwrap(),
        kind: crate::agents::AskKind::PlanApproval,
        detail: detail.map(str::to_owned),
        native_key: None,
        since: asker.last_activity,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: plan_excerpt.map(str::to_owned),
    });
    asker
}

#[test]
fn waiting_plan_card_leads_with_plan_label_and_excerpt_in_two_row_budget() {
    use crate::sidebar_pane::render::theme::Component;

    let theme = Theme::fixed(false);
    let plan_color = Some(theme.component(Component::PlanBody));

    let with_excerpt = snapshot_with(vec![waiting_plan_asker(
        "claude",
        Some("Requesting plan approval:"),
        Some("1. Update store schema 2. Render excerpt"),
    )]);
    let lines = group_lines_at_width(&with_excerpt, &theme, 0, 56);
    let texts = line_texts(&lines);
    let identity = texts.iter().position(|l| l.contains("? claude")).unwrap();
    assert!(
        texts[identity + 1].contains("plan 1. Update store schema 2. Render excerpt"),
        "{texts:?}"
    );
    assert!(
        !texts
            .iter()
            .any(|l| l.contains("Requesting plan approval:")),
        "{texts:?}"
    );
    assert!(texts[identity + 2].contains('%'), "{texts:?}");
    assert_eq!(span_for(&lines, "plan").style.fg, plan_color);
    assert_ne!(
        span_for(&lines, " 1. Update store schema 2. Render excerpt")
            .style
            .fg,
        plan_color
    );

    let question_mark_in_excerpt = snapshot_with(vec![waiting_plan_asker(
        "codex",
        Some("Requesting plan approval:"),
        Some("Check cache? Keep existing fallback path"),
    )]);
    let qm_texts = line_texts(&group_lines_at_width(
        &question_mark_in_excerpt,
        &theme,
        0,
        64,
    ));
    assert!(
        qm_texts
            .iter()
            .any(|line| line.contains("plan Check cache? Keep existing fallback path")),
        "{qm_texts:?}"
    );

    let no_detail = snapshot_with(vec![waiting_plan_asker(
        "qwen",
        None,
        Some("Split handler into read and apply passes"),
    )]);
    let no_detail_lines = group_lines_at_width(&no_detail, &theme, 0, 56);
    let no_detail_texts = line_texts(&no_detail_lines);
    assert!(
        no_detail_texts
            .iter()
            .any(|l| l.contains("plan Split handler into read and apply passes")),
        "{no_detail_texts:?}"
    );
    assert!(
        !no_detail_texts.iter().any(|l| l.contains("store refactor")),
        "{no_detail_texts:?}"
    );
    assert_eq!(span_for(&no_detail_lines, "plan").style.fg, plan_color);

    let mut long_plan = waiting_plan_asker(
        "claude",
        Some("Requesting plan approval:"),
        Some(
            "Migrate the durable ask payload, rebuild the snapshot projection, and verify sidebar and palette rendering across narrow widths",
        ),
    );
    long_plan.open_ask.as_mut().unwrap().extra_questions = 2;
    let mut long_snap = snapshot_with(vec![long_plan]);
    long_snap
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .due_messages = 3;
    let long_lines = group_lines_at_width(&long_snap, &theme, 0, 32);
    let long_texts = line_texts(&long_lines);
    let id_idx = long_texts
        .iter()
        .position(|l| l.contains("? claude"))
        .unwrap();
    assert!(long_texts[id_idx + 1].contains("plan"), "{long_texts:?}");
    assert!(long_texts[id_idx + 2].contains("… +2"), "{long_texts:?}");
    assert!(long_texts[id_idx + 2].contains("↧ 3"), "{long_texts:?}");
    assert!(long_texts[id_idx + 3].contains('%'), "{long_texts:?}");
    assert_eq!(span_for(&long_lines, "plan").style.fg, plan_color);

    let mut narrow_plan = waiting_plan_asker("claude", None, Some("Refactor auth"));
    narrow_plan.open_ask.as_mut().unwrap().extra_questions = 2;
    let narrow_snap = snapshot_with(vec![narrow_plan]);
    for width in 10..=24 {
        let narrow_lines = group_lines_at_width(&narrow_snap, &theme, 0, width);
        let narrow_texts = line_texts(&narrow_lines);
        assert!(
            narrow_texts.iter().all(|l| text_width(l) <= width),
            "width {width}: {narrow_texts:?}"
        );
        let ask_row = &narrow_lines[2];
        assert!(
            ask_row.spans.iter().any(|span| span.style.fg == plan_color),
            "width {width} should keep PlanBody style: {ask_row:?}"
        );
    }

    for status in [
        AgentStatus::Running,
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Failed,
        AgentStatus::Paused,
    ] {
        let mut snap = with_excerpt.clone();
        snap.rows_mut()
            .next()
            .unwrap()
            .as_agent_mut()
            .unwrap()
            .status = status;
        let rendered = line_texts(&group_lines_at_width(&snap, &theme, 0, 56)).join("\n");
        assert!(
            !rendered.contains("plan 1. Update"),
            "status {status:?} must hide plan_excerpt:\n{rendered}"
        );
    }

    let mut delegated = with_excerpt.clone();
    delegated
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .delegated_wait = Some(crate::agents::DelegatedWait {
        child_id: "child-1".to_owned(),
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        handle: "@worker".to_owned(),
        pane: None,
        start: crate::agents::DelegatedWaitStart::default(),
        detail: None,
        own_turn_running: false,
    });
    assert!(
        !line_texts(&group_lines_at_width(&delegated, &theme, 0, 56))
            .join("\n")
            .contains("plan 1. Update")
    );

    let mut overlay_asker = waiting_plan_asker(
        "claude",
        Some("Requesting plan approval:"),
        Some("1. Update store schema 2. Render excerpt"),
    );
    overlay_asker.status = AgentStatus::Idle;
    overlay_asker.waiting_since = None;
    overlay_asker.raised_ask = Some(crate::agents::state::RaisedAsk {
        ask_id: "ask_0123456789abcdef".parse().unwrap(),
        state: crate::agents::state::RaisedAskState::Open,
        raised_at: fixed_now(),
        basis_at: fixed_now(),
        opened_at: Some(fixed_now()),
        raised_by: None,
        text: Some("Raised brief".to_owned()),
        brief: Some("Raised brief".to_owned()),
    });
    let overlay = snapshot_with(vec![overlay_asker]);
    let overlay_rendered = line_texts(&group_lines_at_width(&overlay, &theme, 0, 56)).join("\n");
    assert!(
        overlay_rendered.contains("Raised brief"),
        "{overlay_rendered}"
    );
    assert!(
        !overlay_rendered.contains("plan 1. Update"),
        "{overlay_rendered}"
    );
}

#[test]
fn waiting_plan_body_preserves_height_cache_and_equal_card_inputs_across_kinds() {
    use crate::agents::{CardValue, ValueState};
    use crate::config::CardDensityMode;

    let theme = Theme::fixed(false);
    let claude_no_plan = snapshot_with(vec![waiting_plan_asker(
        "claude",
        Some("Requesting plan approval:"),
        None,
    )]);
    let deepseek_no_plan = snapshot_with(vec![waiting_plan_asker(
        "deepseek",
        Some("Requesting plan approval:"),
        None,
    )]);
    assert_eq!(
        claude_no_plan
            .rows()
            .next()
            .unwrap()
            .value_state(CardValue::PlanBody, fixed_now()),
        ValueState::Pending
    );
    assert_eq!(
        deepseek_no_plan
            .rows()
            .next()
            .unwrap()
            .value_state(CardValue::PlanBody, fixed_now()),
        ValueState::Unsupported
    );
    let ask_row_plain =
        |snap: &SidebarSnapshot| line_texts(&group_lines_at_width(snap, &theme, 0, 44))[2].clone();
    assert_eq!(
        ask_row_plain(&claude_no_plan),
        ask_row_plain(&deepseek_no_plan)
    );
    assert!(
        ask_row_plain(&claude_no_plan).contains("Requesting plan approval:"),
        "{}",
        ask_row_plain(&claude_no_plan)
    );

    let claude_plan = snapshot_with(vec![waiting_plan_asker(
        "claude",
        Some("Requesting plan approval:"),
        Some("Refactor store and render excerpt"),
    )]);
    let codex_plan = snapshot_with(vec![waiting_plan_asker(
        "codex",
        Some("Requesting plan approval:"),
        Some("Refactor store and render excerpt"),
    )]);
    let deepseek_plan = snapshot_with(vec![waiting_plan_asker(
        "deepseek",
        Some("Requesting plan approval:"),
        Some("Refactor store and render excerpt"),
    )]);
    let grok_plan = snapshot_with(vec![waiting_plan_asker(
        "grok",
        Some("Requesting plan approval:"),
        Some("Refactor store and render excerpt"),
    )]);
    assert_eq!(ask_row_plain(&claude_plan), ask_row_plain(&codex_plan));
    assert_eq!(ask_row_plain(&claude_plan), ask_row_plain(&deepseek_plan));
    assert_eq!(ask_row_plain(&claude_plan), ask_row_plain(&grok_plan));

    let plain_equiv = snapshot_with(vec![waiting_plan_asker(
        "claude",
        Some("plan Refactor store and render excerpt"),
        None,
    )]);
    for density in [
        CardDensityMode::Compact,
        CardDensityMode::Auto,
        CardDensityMode::Expanded,
    ] {
        let mut plain = plain_equiv.clone();
        plain.theme.display.card_density = density;
        let mut typed = claude_plan.clone();
        typed.theme.display.card_density = density;
        for width in 14..=64 {
            assert_eq!(
                group_lines_at_width(&plain, &theme, 0, width).len(),
                group_lines_at_width(&typed, &theme, 0, width).len(),
                "height mismatch at density={density:?} width={width}"
            );
        }
    }

    let view = selected_ui();
    let mut ui = fixed_theme_ui(&claude_plan, &UiState::default());
    let theme_rc = ui.theme(&claude_plan.theme);
    let first = compose_lines(&claude_plan, None, &view, &ui, theme_rc.as_ref(), 44, 24);
    let _ = draw_to_terminal(
        &mut Terminal::new(TestBackend::new(44, 24)).unwrap(),
        &claude_plan,
        None,
        &mut selected_ui(),
        &mut ui,
    );
    let _ = draw_to_terminal(
        &mut Terminal::new(TestBackend::new(44, 24)).unwrap(),
        &claude_plan,
        None,
        &mut selected_ui(),
        &mut ui,
    );
    assert!(
        !ui.card_heights.hits.is_empty(),
        "second draw must hit CardHeights cache"
    );
    let second = compose_lines(&claude_plan, None, &view, &ui, theme_rc.as_ref(), 44, 24);
    assert_eq!(first.lines.len(), second.lines.len());
}

#[test]
fn predecessor_end_reason_renders_on_description_line_without_adding_height_for_plain_cards() {
    use crate::agents::SessionEndReason;
    use crate::sidebar_pane::render::sections::engaged_base_lines;

    assert_eq!(engaged_base_lines(), 4);
    let theme = Theme::fixed(true);

    let plain_fresh = snapshot_with(vec![agent(
        "plain-fresh",
        "claude",
        AgentStatus::Idle,
        None,
        None,
        None,
    )]);
    let plain_lines = rendered_group_lines_with(&plain_fresh, &theme, 0);

    let mut cleared_agent = agent(
        "cleared-fresh",
        "claude",
        AgentStatus::Idle,
        None,
        None,
        None,
    );
    cleared_agent.predecessor_end_reason = Some(SessionEndReason::Cleared);
    let cleared_fresh = snapshot_with(vec![cleared_agent]);
    let cleared_lines = rendered_group_lines_with(&cleared_fresh, &theme, 0);
    let cleared_texts = line_texts(&cleared_lines);
    assert!(
        cleared_texts
            .iter()
            .any(|line| line.contains("after clear")),
        "fresh successor card should render predecessor reason:\n{cleared_texts:?}"
    );
    assert_eq!(plain_lines.len() + 1, cleared_lines.len());

    let plain_engaged = snapshot_with(vec![agent(
        "plain-engaged",
        "claude",
        AgentStatus::Success,
        None,
        None,
        None,
    )]);
    let mut cleared_engaged = agent(
        "cleared-engaged",
        "claude",
        AgentStatus::Success,
        None,
        None,
        None,
    );
    cleared_engaged.predecessor_end_reason = Some(SessionEndReason::Cleared);
    let cleared_engaged = snapshot_with(vec![cleared_engaged]);
    let plain_engaged_lines = rendered_group_lines_with(&plain_engaged, &theme, 0);
    let cleared_engaged_lines = rendered_group_lines_with(&cleared_engaged, &theme, 0);
    let cleared_engaged_texts = line_texts(&cleared_engaged_lines);
    assert_eq!(plain_engaged_lines.len(), cleared_engaged_lines.len());
    assert!(
        cleared_engaged_texts
            .iter()
            .any(|line| line.contains("after clear")),
        "engaged successor card should render predecessor reason in existing description slot:\n{cleared_engaged_texts:?}"
    );
}

#[test]
fn request_retry_renders_non_error_description_without_adding_height() {
    use crate::agents::{AgentContext, RequestRetry};
    use crate::sidebar_pane::render::sections::engaged_base_lines;
    use crate::sidebar_pane::render::theme::Component;

    assert_eq!(engaged_base_lines(), 4);
    let theme = Theme::fixed(true);

    let plain = agent(
        "oc-plain",
        "opencode",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("Reply with OK."),
    );
    let mut retrying = agent(
        "oc-retry",
        "opencode",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("Reply with OK."),
    );
    let mut ctx = AgentContext::new("opencode", fixed_now());
    ctx.request_retry = Some(RequestRetry {
        attempt: Some(2),
        wait_ms: Some(1_691),
    });
    retrying.context = Some(ctx);

    let plain_lines = rendered_group_lines_with(&snapshot_with(vec![plain]), &theme, 0);
    let retry_lines = rendered_group_lines_with(&snapshot_with(vec![retrying]), &theme, 0);
    assert_eq!(plain_lines.len(), retry_lines.len());

    let retry_texts = line_texts(&retry_lines);
    let line_idx = retry_texts
        .iter()
        .position(|line| line.contains("retrying #2 in 2s"))
        .unwrap_or_else(|| panic!("expected retry label in card:\n{retry_texts:?}"));
    let span = retry_lines[line_idx]
        .spans
        .iter()
        .find(|span| span.content.contains("retrying #2 in 2s"))
        .expect("retry span");
    assert_eq!(
        span.style,
        theme.styled(Component::RequestRetry, Modifier::ITALIC)
    );
}
