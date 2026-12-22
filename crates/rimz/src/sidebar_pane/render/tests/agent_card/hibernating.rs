use super::*;
use crate::config::{CardDensityMode, ColorDepth, ThemeConfig, ThemeMode, ThemeStyle};
use crate::sidebar_pane::render::layout::text_width;
use crate::sidebar_pane::render::theme::Component;
use crate::theme::{Palette, Tone};

const UNICODE_SNOWFLAKE: &str = "❄\u{FE0E}";
const NERD_FONT_SNOWFLAKE: &str = "\u{f2dc}";

fn cool_color(config: &ThemeConfig, depth: ColorDepth) -> Color {
    match Palette::resolve(config, depth).cool {
        Tone::Rgb(r, g, b) => Color::Rgb(r, g, b),
        Tone::Indexed(index) => Color::Indexed(index),
    }
}

fn hibernating_state() -> crate::agents::state::Hibernation {
    crate::agents::state::Hibernation {
        since: fixed_now() - Duration::from_secs(7_200),
        reclaimed_bytes: 18 * 1024 * 1024,
        wake_error: None,
        next_wake_at: None,
    }
}

fn perf_agent(hibernating: bool) -> AgentState {
    let mut state = agent(
        "perf",
        "codex",
        AgentStatus::Idle,
        Some("/repo/main"),
        Some("main"),
        Some("perf analyze the rimz hooks drainer and see if can do better"),
    );
    state.name = Some("perf".to_owned());
    state.name_explicit = true;
    state.model = Some("gpt-6.2-astra".to_owned());
    state.effort = Some("high".to_owned());
    state.context = Some(AgentContext {
        cost: Some(AgentCost {
            total_cost_usd: Some(3.12),
            ..Default::default()
        }),
        ..Default::default()
    });
    if hibernating {
        state.hibernation = Some(hibernating_state());
    }
    state
}

fn set_hibernating_flag(snapshot: &mut SidebarSnapshot, hibernating: bool) {
    snapshot
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .hibernating = hibernating;
}

fn identity_line_of(
    snapshot: &SidebarSnapshot,
    theme: &Theme,
    selected: usize,
    width: usize,
) -> Line<'static> {
    group_lines_at_width(snapshot, theme, selected, width)
        .into_iter()
        .nth(1)
        .expect("worktree header followed by card identity line")
}

#[test]
fn hibernating_card_mocks_at_56_columns_resting_selected_and_awake() {
    let awake_snapshot = snapshot_with(vec![perf_agent(false)]);
    let hibernating_snapshot = snapshot_with(vec![perf_agent(true)]);

    let mut stopping_state = perf_agent(true);
    stopping_state.hibernation_transition = true;
    let stopping_snapshot = snapshot_with(vec![stopping_state]);

    let theme = Theme::fixed(false);
    let cool = cool_color(&ThemeConfig::default(), ColorDepth::Indexed);

    let awake_line = identity_line_of(&awake_snapshot, &theme, usize::MAX, 56);
    let stopping_line = identity_line_of(&stopping_snapshot, &theme, usize::MAX, 56);
    let resting_line = identity_line_of(&hibernating_snapshot, &theme, usize::MAX, 56);
    let selected_line = identity_line_of(&hibernating_snapshot, &theme, 0, 56);

    assert_eq!(
        stopping_line, awake_line,
        "stopping card matches awake card"
    );
    assert!(
        !awake_line.to_string().contains(UNICODE_SNOWFLAKE),
        "{awake_line}"
    );
    assert!(
        resting_line
            .to_string()
            .contains(&format!("○ perf {UNICODE_SNOWFLAKE} · Astra 6.2 · high")),
        "{resting_line}"
    );
    assert!(
        resting_line.to_string().trim_end().ends_with("$3.12"),
        "{resting_line}"
    );
    assert_eq!(text_width(&resting_line.to_string()), 56);
    assert_eq!(
        animation_cadence_for_test(&hibernating_snapshot),
        AnimationCadence::None
    );

    let resting_badge = resting_line
        .spans
        .iter()
        .find(|span| span.content.trim() == UNICODE_SNOWFLAKE)
        .expect("resting hibernating badge span");
    assert_eq!(resting_badge.style.fg, Some(cool));
    assert_eq!(resting_badge.style.add_modifier, Modifier::empty());

    assert!(
        selected_line
            .to_string()
            .starts_with(&format!("▌○ perf {UNICODE_SNOWFLAKE} · Astra 6.2 · high")),
        "{selected_line}"
    );
    assert!(
        selected_line.to_string().ends_with("$3.12▐"),
        "{selected_line}"
    );
    let selected_badge = selected_line
        .spans
        .iter()
        .find(|span| span.content.trim() == UNICODE_SNOWFLAKE)
        .expect("selected hibernating badge span");
    assert_eq!(selected_badge.style.fg, Some(cool));
    assert_eq!(selected_badge.style.add_modifier, Modifier::empty());
    assert_eq!(selected_badge.style.bg, theme.selection_band());
}

#[test]
fn hibernating_unread_done_card_shimmers_handle_while_badge_stays_steady_cool() {
    let mut state = agent(
        "neon",
        "antigravity",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("finished task"),
    );
    state.name = Some("neon".to_owned());
    state.name_explicit = true;
    state.model = Some("gemini-4-neon".to_owned());
    state.effort = Some("high".to_owned());
    state.context = Some(AgentContext {
        cost: Some(AgentCost {
            total_cost_usd: Some(0.84),
            ..Default::default()
        }),
        ..Default::default()
    });
    state.hibernation = Some(hibernating_state());

    let mut snapshot = snapshot_with(vec![state]);
    snapshot.rows_mut().next().unwrap().unread = true;

    for (mode, depth) in [
        (ThemeMode::Truecolor, ColorDepth::Truecolor),
        (ThemeMode::Auto, ColorDepth::Indexed),
    ] {
        let config = ThemeConfig {
            mode,
            ..Default::default()
        };
        let theme = Theme::fixed_for_theme(false, &config);
        let cool = cool_color(&config, depth);
        let rolls = CostRolls::default();
        let mut handle_styles = Vec::new();
        for phase in 0..24 {
            let mut ctx = test_row_ctx(&snapshot, &theme, 56, usize::MAX, phase, &rolls);
            ctx.lead_unread = Some("neon");
            let lines = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None).lines;
            let identity = &lines[1];
            assert!(
                identity
                    .to_string()
                    .contains(&format!("✓ neon {UNICODE_SNOWFLAKE} · ")),
                "{mode:?} phase {phase}: {identity}"
            );
            let badge = identity
                .spans
                .iter()
                .find(|span| span.content.trim() == UNICODE_SNOWFLAKE)
                .expect("badge span on unread done card");
            assert_eq!(badge.style.fg, Some(cool), "{mode:?} phase {phase}");
            assert_eq!(
                badge.style.add_modifier,
                Modifier::empty(),
                "{mode:?} phase {phase}"
            );
            let n_span = identity
                .spans
                .iter()
                .find(|span| span.content.as_ref() == "n")
                .expect("shimmer splits handle per character");
            handle_styles.push(n_span.style);
        }
        assert!(
            handle_styles.windows(2).any(|pair| pair[0] != pair[1]),
            "unread handle should shimmer across phases at {mode:?}"
        );
    }
}

#[test]
fn hibernating_badge_kept_at_28_columns_and_drops_before_shortening_handle() {
    let theme = Theme::fixed(false);

    let perf = snapshot_with(vec![perf_agent(true)]);
    let line_28 = identity_line_of(&perf, &theme, usize::MAX, 28).to_string();
    assert!(
        line_28.contains(&format!("○ perf {UNICODE_SNOWFLAKE}")),
        "{line_28}"
    );
    assert!(!line_28.contains("Astra"), "{line_28}");
    assert!(!line_28.contains("high"), "{line_28}");
    assert!(line_28.trim_end().ends_with("$3.12"), "{line_28}");
    assert_eq!(text_width(&line_28), 28);

    let mut long_awake = agent(
        "docsmith",
        "claude",
        AgentStatus::Idle,
        Some("/repo/main"),
        Some("main"),
        Some("docs"),
    );
    long_awake.role = Some("claude-docsmith".to_owned());
    long_awake.context = Some(AgentContext {
        cost: Some(AgentCost {
            total_cost_usd: Some(1.20),
            ..Default::default()
        }),
        ..Default::default()
    });
    let awake_snapshot = snapshot_with(vec![long_awake.clone()]);
    let mut long_hibernating = long_awake;
    long_hibernating.hibernation = Some(hibernating_state());
    let hibernating_snapshot = snapshot_with(vec![long_hibernating]);

    for width in [24, 25, 26] {
        let awake_line = identity_line_of(&awake_snapshot, &theme, usize::MAX, width);
        let hibernating_line = identity_line_of(&hibernating_snapshot, &theme, usize::MAX, width);
        assert_eq!(
            hibernating_line, awake_line,
            "badge must drop without shortening handle at width {width}: {hibernating_line}"
        );
        if width >= 25 {
            assert!(
                hibernating_line.to_string().contains("claude-docsmith"),
                "full handle intact at width {width}: {hibernating_line}"
            );
        }
    }
    let exact_fit = identity_line_of(&hibernating_snapshot, &theme, usize::MAX, 27).to_string();
    assert!(
        exact_fit.contains(&format!("○ claude-docsmith {UNICODE_SNOWFLAKE} $1.20")),
        "{exact_fit}"
    );

    let mut seen_absent = false;
    for width in (24..=70).rev() {
        let text = identity_line_of(&hibernating_snapshot, &theme, usize::MAX, width).to_string();
        assert_eq!(text_width(&text), width);
        let has_badge = text.contains(UNICODE_SNOWFLAKE);
        if seen_absent {
            assert!(
                !has_badge,
                "badge reappeared at narrower width {width}: {text}"
            );
        } else if !has_badge {
            seen_absent = true;
        }
    }
}

#[test]
fn hibernating_badge_keeps_cells_ahead_of_capabilities_and_yields_to_message_marks() {
    let theme = Theme::fixed(false);

    // Capabilities (model, bolt, tier mark, effort, context size) yield before the badge.
    let mut cap_agent = perf_agent(true);
    cap_agent.status = AgentStatus::Success;
    cap_agent.name = Some("a-long-full-handle".to_owned());
    cap_agent.model = Some("gpt-6.2-astra".to_owned());
    cap_agent.effort = Some("high".to_owned());
    cap_agent.tier = Some(
        serde_json::from_value(serde_json::json!({
            "tier": "senior", "model": "astra",
            "unbuildable": [{"model": "opus", "error": "enable model invocation"}]
        }))
        .unwrap(),
    );
    cap_agent.usage.context_window = Some(200_000);
    cap_agent.context.as_mut().unwrap().fast = Some(true);
    let cap_snapshot = snapshot_with(vec![cap_agent]);

    let mut seen_badge_present = false;
    for width in 24..=72 {
        let text = identity_line_of(&cap_snapshot, &theme, usize::MAX, width).to_string();
        assert_eq!(text_width(&text), width);
        let has_badge = text.contains(UNICODE_SNOWFLAKE);
        if seen_badge_present {
            assert!(has_badge, "badge dropped at wider width {width}: {text}");
        }
        if has_badge {
            seen_badge_present = true;
        } else {
            for token in ["Astra", "ϟ", "↪", "high", "200k"] {
                assert!(
                    !text.contains(token),
                    "capability token {token} appeared without badge at width {width}: {text}"
                );
            }
        }
    }
    assert!(seen_badge_present);

    let mut compact_agent = agent(
        "compact",
        "claude",
        AgentStatus::Idle,
        Some("/repo/main"),
        Some("main"),
        None,
    );
    compact_agent.name = Some("a-long-full-handle".to_owned());
    compact_agent.name_explicit = true;
    compact_agent.prompt = Some("history".to_owned());
    compact_agent.model = Some("claude-opus-4-8".to_owned());
    compact_agent.context = Some(AgentContext {
        cost: Some(AgentCost {
            total_cost_usd: Some(1.27),
            ..Default::default()
        }),
        ..Default::default()
    });
    compact_agent.hibernation = Some(hibernating_state());

    let mut compact = snapshot_with(vec![compact_agent]);
    compact.theme.display.card_density = CardDensityMode::Compact;
    let pane_id = compact
        .rows()
        .next()
        .unwrap()
        .pane
        .as_ref()
        .unwrap()
        .pane_id
        .clone();
    compact
        .typing_until
        .insert(pane_id, compact.now + Duration::from_secs(30));
    compact
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .due_messages = 3;

    let mut plain_compact = compact.clone();
    set_hibernating_flag(&mut plain_compact, false);

    // left_base = 20 ("○ a-long-full-handle"), cost = "$1.27" (trailing 6),
    // full_marks = "✎ ↧ 3" (5, +1 gap => min_right = 12).
    // Badge needs 20 + 2 + 12 = 34 content cols (36 pane cols).
    let mut prev = (false, false, false, false);
    for width in 28..=56 {
        let text = identity_line_of(&compact, &theme, usize::MAX, width).to_string();
        assert_eq!(text_width(&text), width);
        let has_pen = text.contains('✎');
        let has_queued = text.contains('↧');
        let has_count = text.contains("↧ 3");
        let has_badge = text.contains(UNICODE_SNOWFLAKE);
        assert!(
            (!prev.0 || has_pen)
                && (!prev.1 || has_queued)
                && (!prev.2 || has_count)
                && (!prev.3 || has_badge),
            "non-monotonic at width {width}: prev={prev:?}, now=({has_pen}, {has_queued}, {has_count}, {has_badge}): {text}"
        );
        prev = (has_pen, has_queued, has_count, has_badge);
        if width < 36 {
            assert!(
                !has_badge,
                "badge must yield to message marks at {width}: {text}"
            );
            let plain_text =
                identity_line_of(&plain_compact, &theme, usize::MAX, width).to_string();
            assert_eq!(
                text, plain_text,
                "when badge drops, marks match plain card at {width}"
            );
        } else {
            assert!(
                has_badge && has_pen && has_queued && has_count,
                "badge and full marks both fit at {width}: {text}"
            );
        }
    }
}

#[test]
fn hibernating_badge_closing_stale_densities_nerd_font_override_and_no_color() {
    // 1. Closing card turns the badge muted without moving lines.
    let snapshot = snapshot_with(vec![perf_agent(true)]);
    let theme = Theme::fixed(false);
    let rolls = CostRolls::default();
    let pane = snapshot
        .rows()
        .next()
        .unwrap()
        .pane
        .as_ref()
        .unwrap()
        .pane_id
        .clone();
    let closing = std::collections::HashMap::from([(pane, 0)]);
    let mut ctx = test_row_ctx(&snapshot, &theme, 56, usize::MAX, 0, &rolls);
    let open = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None).lines;
    ctx.closing = &closing;
    let muted = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None).lines;
    assert_eq!(line_texts(&muted), line_texts(&open));
    let closing_badge = muted[1]
        .spans
        .iter()
        .find(|span| span.content.trim() == UNICODE_SNOWFLAKE)
        .expect("badge stays on closing card");
    assert_eq!(
        closing_badge.style.fg,
        Some(theme.component(Component::CardClosing))
    );

    // 2. Stale line shows the badge after the handle, before ` · description`, and keeps the age
    //    column.
    let mut stale = snapshot.clone();
    {
        let row = stale.rows_mut().next().unwrap();
        row.last_activity = fixed_now() - Duration::from_secs(3 * 86_400);
        row.unread = false;
        row.as_agent_mut().unwrap().status = AgentStatus::Success;
    }
    let stale_lines = group_lines_at_width(&stale, &theme, usize::MAX, 56);
    assert_eq!(stale_lines.len(), 2, "header plus single stale line");
    let stale_text = stale_lines[1].to_string();
    assert!(
        stale_text.contains(&format!("✓ perf {UNICODE_SNOWFLAKE} · perf analyze")),
        "{stale_text}"
    );
    assert!(
        stale_text.contains("3d") && stale_text.trim_end().ends_with("$3.12"),
        "{stale_text}"
    );
    let stale_badge = stale_lines[1]
        .spans
        .iter()
        .find(|span| span.content.trim() == UNICODE_SNOWFLAKE)
        .expect("stale line badge span");
    assert_eq!(
        stale_badge.style.fg,
        Some(cool_color(&ThemeConfig::default(), ColorDepth::Indexed))
    );
    assert_eq!(stale_badge.style.add_modifier, Modifier::empty());

    // 3. Every density renders the badge without changing card height.
    let awake_snapshot = snapshot_with(vec![perf_agent(false)]);
    for density in [
        CardDensityMode::Auto,
        CardDensityMode::Compact,
        CardDensityMode::Expanded,
    ] {
        let mut with_badge = snapshot.clone();
        with_badge.theme.display.card_density = density;
        let mut without_badge = awake_snapshot.clone();
        without_badge.theme.display.card_density = density;
        let badged = group_lines_at_width(&with_badge, &theme, usize::MAX, 56);
        let plain = group_lines_at_width(&without_badge, &theme, usize::MAX, 56);
        assert_eq!(badged.len(), plain.len(), "{density:?}");
        assert!(
            badged[1].to_string().contains(UNICODE_SNOWFLAKE),
            "{density:?}: {}",
            badged[1]
        );
    }

    // 4. Nerd Font set renders U+F2DC.
    let mut nerd = snapshot.clone();
    nerd.theme.style = Some(ThemeStyle::Modern);
    let nerd_theme = Theme::fixed_for_theme(false, &nerd.theme);
    let nerd_line = identity_line_of(&nerd, &nerd_theme, usize::MAX, 56).to_string();
    let nerd_idle = nerd_theme.glyph(GlyphRole::StatusIdle);
    assert!(
        nerd_line.contains(&format!(
            "{nerd_idle} perf {NERD_FONT_SNOWFLAKE} · Astra 6.2 · high"
        )),
        "{nerd_line}"
    );
    let nerd_screen = snapshot_to_screen(&nerd, 56, 15);
    assert!(nerd_screen.contains(NERD_FONT_SNOWFLAKE), "{nerd_screen}");

    // 5. Two-cell custom override uses display width, dropping one column earlier than 1-cell.
    let mut wide = snapshot_with(vec![perf_agent(true)]);
    wide.rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .handle = Some("claude-docsmith".to_owned());
    wide.theme = toml::from_str("[glyphs.unicode.card]\nhibernating = '++'").unwrap();
    let wide_theme = Theme::fixed_for_theme(false, &wide.theme);
    // left_base = 17, cost = "$3.12" (trailing 6), 2-cell badge = " ++" (3): needs 26 content cols
    // (28 pane cols).
    assert!(
        !identity_line_of(&wide, &wide_theme, usize::MAX, 27)
            .to_string()
            .contains("++"),
        "2-cell override drops at 27 cols"
    );
    let wide_28 = identity_line_of(&wide, &wide_theme, usize::MAX, 28).to_string();
    assert!(wide_28.contains("○ claude-docsmith ++ $3.12"), "{wide_28}");

    // 6. NO_COLOR drops foreground color, keeps regular weight and shape.
    let plain_theme = Theme::fixed(true);
    let no_color_line = identity_line_of(&snapshot, &plain_theme, usize::MAX, 56);
    let no_color_badge = no_color_line
        .spans
        .iter()
        .find(|span| span.content.trim() == UNICODE_SNOWFLAKE)
        .expect("badge under NO_COLOR");
    assert_eq!(no_color_badge.style.fg, None);
    assert_eq!(no_color_badge.style.add_modifier, Modifier::empty());

    // 7. Stale line badge drops before shortening handle or message marks and stays monotonic.
    let mut stale_marks = stale.clone();
    let stale_pane = stale_marks
        .rows()
        .next()
        .unwrap()
        .pane
        .as_ref()
        .unwrap()
        .pane_id
        .clone();
    stale_marks
        .typing_until
        .insert(stale_pane, stale_marks.now + Duration::from_secs(30));
    {
        let card = stale_marks
            .rows_mut()
            .next()
            .unwrap()
            .as_agent_mut()
            .unwrap();
        card.handle = Some("a-long-full-handle".to_owned());
        card.due_messages = 3;
    }
    let mut prev = (false, false, false, false);
    for width in 26..=60 {
        let lines = group_lines_at_width(&stale_marks, &theme, usize::MAX, width);
        assert_eq!(lines.len(), 2, "stale card stays one line at {width}");
        let text = lines[1].to_string();
        assert_eq!(text_width(&text), width);
        assert!(
            text.contains("3d") && text.trim_end().ends_with("$3.12"),
            "{width}: {text}"
        );
        let has_pen = text.contains('✎');
        let has_queued = text.contains('↧');
        let has_count = text.contains("↧ 3");
        let has_badge = text.contains(UNICODE_SNOWFLAKE);
        assert!(
            (!prev.0 || has_pen)
                && (!prev.1 || has_queued)
                && (!prev.2 || has_count)
                && (!prev.3 || has_badge),
            "stale line non-monotonic at {width}: prev={prev:?}, now=({has_pen}, {has_queued}, {has_count}, {has_badge}): {text}"
        );
        if has_badge {
            assert!(
                text.contains("a-long-full-handle") && has_pen && has_queued && has_count,
                "stale badge must not cut handle or drop marks at {width}: {text}"
            );
        }
        prev = (has_pen, has_queued, has_count, has_badge);
    }
    assert!(prev.3, "stale badge eventually appears at wide widths");

    let screen = snapshot_to_screen(&snapshot, 56, 15);
    assert!(screen.lines().nth(5).unwrap().contains("○ 1"), "{screen}");
    assert!(
        !screen.lines().nth(5).unwrap().contains('❄'),
        "no snowflake bucket in cockpit: {screen}"
    );
    assert!(
        screen.contains(&format!("○ perf {UNICODE_SNOWFLAKE}")),
        "{screen}"
    );
}

#[test]
fn refused_wake_card_leads_with_the_failed_glyph_and_names_the_reason() {
    let mut refused = perf_agent(true);
    refused.hibernation.as_mut().unwrap().wake_error = Some("login expired".to_owned());
    let snapshot = snapshot_with(vec![refused.clone()]);
    let mut failed = perf_agent(false);
    failed.status = AgentStatus::Failed;
    let failed_snapshot = snapshot_with(vec![failed]);
    let theme = Theme::fixed(false);

    let lines = group_lines_at_width(&snapshot, &theme, usize::MAX, 56);
    let identity = &lines[1];
    let failed_glyph = crate::sidebar_pane::render::labels::role_glyph(
        &theme,
        crate::config::AnimationRole::Failed,
        0,
    );
    assert!(
        identity
            .to_string()
            .contains(&format!("{failed_glyph} perf {UNICODE_SNOWFLAKE}")),
        "{identity}"
    );
    let lead = |line: &Line<'static>| {
        line.spans
            .iter()
            .find(|span| span.content.trim() == failed_glyph)
            .expect("failed lead glyph")
            .style
            .fg
    };
    let failed_line = identity_line_of(&failed_snapshot, &theme, usize::MAX, 56);
    assert_eq!(lead(identity), lead(&failed_line));
    let texts = line_texts(&lines);
    assert!(
        texts.iter().any(|line| line.contains("login expired")),
        "{texts:?}"
    );
    assert!(
        !texts.iter().any(|line| line.contains("perf analyze")),
        "{texts:?}"
    );
    let row = snapshot.rows().next().unwrap();
    assert_eq!(row.status(), Some(AgentStatus::Idle));
    let screen = snapshot_to_screen(&snapshot, 56, 15);
    assert!(screen.lines().nth(5).unwrap().contains("○ 1"), "{screen}");

    let mut stale = snapshot.clone();
    {
        let row = stale.rows_mut().next().unwrap();
        row.last_activity = fixed_now() - Duration::from_secs(3 * 86_400);
        row.unread = false;
        row.as_agent_mut().unwrap().status = AgentStatus::Success;
    }
    let stale_lines = group_lines_at_width(&stale, &theme, usize::MAX, 56);
    assert_eq!(stale_lines.len(), 2, "header plus single stale line");
    assert!(
        stale_lines[1].to_string().contains(&format!(
            "{failed_glyph} perf {UNICODE_SNOWFLAKE} · login expired"
        )),
        "{}",
        stale_lines[1]
    );

    refused.prompt = None;
    refused.task = None;
    refused.context = None;
    let fresh = snapshot_with(vec![refused]);
    let fresh_lines = line_texts(&group_lines_at_width(&fresh, &theme, usize::MAX, 56));
    assert!(
        fresh_lines
            .iter()
            .any(|line| line.contains("login expired")),
        "{fresh_lines:?}"
    );
}
