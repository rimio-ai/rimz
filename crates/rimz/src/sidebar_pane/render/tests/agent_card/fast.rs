use super::*;

fn fast_agent(id: &str, status: AgentStatus) -> AgentState {
    let mut state = agent(
        id,
        "codex",
        status,
        Some("/repo/main"),
        Some("main"),
        Some("Ship the badge"),
    );
    state.model = Some("gpt-6.1-sol".to_owned());
    state.effort = Some("xhigh".to_owned());
    state.context = Some(AgentContext {
        fast: Some(true),
        cost: Some(AgentCost {
            total_cost_usd: Some(1.0),
            ..Default::default()
        }),
        ..Default::default()
    });
    state
}

fn identity_text(snapshot: &SidebarSnapshot, theme: &Theme, width: usize) -> String {
    group_lines_at_width(snapshot, theme, usize::MAX, width)
        .iter()
        .find(|line| line.to_string().contains("$1.00"))
        .expect("the card's identity carries its cost")
        .to_string()
}

#[test]
fn fast_card_bolt_follows_the_model_across_tier_edges() {
    let theme = Theme::fixed(false);
    for width in [29, 30, 31, 43, 44, 45] {
        for fast in [true, false] {
            for model in [Some("gpt-6.1-sol"), None] {
                let mut state = fast_agent("fast", AgentStatus::Running);
                state.context.as_mut().unwrap().fast = Some(fast);
                state.model = model.map(str::to_owned);
                let snapshot = snapshot_with(vec![state]);
                let text = identity_text(&snapshot, &theme, width + 2);
                let capabilities = width >= 30 && model.is_some();
                assert_eq!(text.contains('ϟ'), fast && capabilities, "{width}: {text}");
                assert_eq!(
                    text.contains("xhigh"),
                    width >= 44 && model.is_some(),
                    "{width}: {text}"
                );
                if fast && capabilities {
                    assert!(text.contains("Sol 6.1 ϟ"), "{text}");
                    assert!(!text.contains("Sol · ϟ"), "{text}");
                    if let Some(reasoning) = text.find("xhigh") {
                        assert!(text.find('ϟ').unwrap() < reasoning, "{text}");
                    }
                }
                assert!(text.trim_end().ends_with("$1.00"), "{text}");
                assert_eq!(super::super::super::layout::text_width(&text), width + 2);
            }
        }
    }
}

#[test]
fn fast_card_two_cell_override_survives_model_clipping_and_keeps_cost_aligned() {
    let handle = "abcdefghijklmnopqr";
    let mut state = fast_agent("fast", AgentStatus::Running);
    // One word, so no child word can drop and the core itself is clipped.
    state.model = Some("amodelwithanunusuallylongname".to_owned());
    state.name = Some(handle.to_owned());
    state.name_explicit = true;
    let mut plain_state = state.clone();
    plain_state.context.as_mut().unwrap().fast = Some(false);
    let mut snapshot = snapshot_with(vec![state]);
    snapshot.theme = toml::from_str("[glyphs.unicode.card]\nfast = '++'").unwrap();
    let mut plain = snapshot_with(vec![plain_state]);
    plain.theme = snapshot.theme.clone();
    let theme = Theme::fixed_for_theme(false, &snapshot.theme);
    for width in [29, 30, 31, 32, 33, 34, 43, 44, 45] {
        let [plain, fast] = [&plain, &snapshot].map(|snapshot| {
            group_lines_at_width(snapshot, &theme, usize::MAX, width + 2)
                .into_iter()
                .find(|line| line.to_string().contains("$1.00"))
                .unwrap()
        });
        let handle_index = plain
            .spans
            .iter()
            .position(|span| span.content == handle)
            .expect("the full handle fits beside the cost");
        assert_eq!(
            fast.spans[..=handle_index],
            plain.spans[..=handle_index],
            "lead and handle stay unchanged at {width}"
        );
        let text = fast.to_string();
        if width < 33 {
            assert_eq!(fast, plain, "no room for a model cell and bolt at {width}");
        } else {
            assert!(text.contains("… ++"), "{width}: {text}");
        }
        assert!(text.trim_end().ends_with("$1.00"), "{text}");
        assert_eq!(super::super::super::layout::text_width(&text), width + 2);
    }
}

fn fast_frame(width: u16, nerd_font: bool) -> String {
    let mut snapshot = snapshot_with(vec![fast_agent("fast", AgentStatus::Idle)]);
    if nerd_font {
        snapshot.theme.style = Some(crate::config::ThemeStyle::Modern);
    }
    let screen = snapshot_to_screen(&snapshot, width, 15);
    assert!(
        screen.contains(if nerd_font { '\u{f0e7}' } else { 'ϟ' }),
        "{screen}"
    );
    screen
}

#[test]
fn resting_fast_card_l2_frame() {
    assert_snapshot("resting_fast_card_l2", fast_frame(54, false));
}

#[test]
fn resting_fast_card_l1_frame() {
    assert_snapshot("resting_fast_card_l1", fast_frame(32, false));
}

#[test]
fn resting_fast_card_nerd_font_frame() {
    assert_snapshot("resting_fast_card_nerd_font", fast_frame(54, true));
}

fn bolt_style(snapshot: &SidebarSnapshot, theme: &Theme, phase: u64) -> Style {
    let cost_rolls = CostRolls::default();
    let ctx = test_row_ctx(snapshot, theme, 54, 0, phase, &cost_rolls);
    let block = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None);
    block
        .lines
        .iter()
        .flat_map(|line| &line.spans)
        .find(|span| span.content.trim() == theme.glyph(GlyphRole::CardFast))
        .expect("fast mode has its own bolt span")
        .style
}

#[test]
fn fast_bolt_stays_bold_and_still_for_every_resting_status() {
    let theme = Theme::fixed(false);
    for status in [
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Sleeping,
        AgentStatus::Paused,
        AgentStatus::Waiting,
        AgentStatus::Failed,
    ] {
        let snapshot = snapshot_with(vec![fast_agent("fast", status)]);
        assert_eq!(snapshot.rows().next().unwrap().status(), Some(status));
        let rest = bolt_style(&snapshot, &theme, 0);
        assert!(rest.add_modifier.contains(Modifier::BOLD), "{status:?}");
        let fast_mode =
            crate::theme::Palette::resolve(&snapshot.theme, crate::config::ColorDepth::Indexed)
                .fast_mode;
        let crate::theme::Tone::Indexed(index) = fast_mode else {
            panic!("indexed palette has indexed tones");
        };
        assert_eq!(rest.fg, Some(Color::Indexed(index)));
        for phase in 1..=64 {
            assert_eq!(
                bolt_style(&snapshot, &theme, phase),
                rest,
                "{status:?}, {phase}"
            );
        }
    }
}

#[test]
fn resting_fast_card_adds_no_animation_cadence() {
    let snapshot = snapshot_with(vec![fast_agent("fast", AgentStatus::Idle)]);
    assert_eq!(
        animation_cadence_for_test(&snapshot),
        AnimationCadence::None
    );
}

#[test]
fn fast_bolt_no_color_keeps_bold_without_a_foreground() {
    let theme = Theme::fixed(true);
    for status in [AgentStatus::Idle, AgentStatus::Running] {
        let snapshot = snapshot_with(vec![fast_agent("fast", status)]);
        for phase in 0..256 {
            let style = bolt_style(&snapshot, &theme, phase);
            assert_eq!(style.fg, None);
            assert!(style.add_modifier.contains(Modifier::BOLD));
        }
    }
}

#[test]
fn running_fast_bolt_crackles_aperiodically_with_an_agent_offset() {
    for mode in [
        crate::config::ThemeMode::Truecolor,
        crate::config::ThemeMode::Indexed,
    ] {
        let config = crate::config::ThemeConfig {
            mode,
            ..Default::default()
        };
        let theme = Theme::fixed_for_theme(false, &config);
        let rest = bolt_style(
            &snapshot_with(vec![fast_agent("fast", AgentStatus::Idle)]),
            &theme,
            0,
        );
        let flashes = ["fast-a", "fast-b"].map(|id| {
            let snapshot = snapshot_with(vec![fast_agent(id, AgentStatus::Running)]);
            let styles = (0..256)
                .map(|phase| bolt_style(&snapshot, &theme, phase))
                .collect::<Vec<_>>();
            let flashes = styles
                .iter()
                .map(|style| *style != rest)
                .collect::<Vec<_>>();
            let count = flashes.iter().filter(|flash| **flash).count();
            assert!(count > 0 && count < flashes.len() / 2, "{mode:?}: {count}");
            for period in 1..=flashes.len() / 2 {
                assert!(
                    (period..flashes.len()).any(|i| flashes[i] != flashes[i - period]),
                    "{id}, {mode:?}: periodic at {period}"
                );
            }
            let flash = styles.iter().find(|style| **style != rest).unwrap();
            if mode == crate::config::ThemeMode::Truecolor {
                let brightness = |color| match color {
                    Some(Color::Rgb(r, g, b)) => u32::from(r) + u32::from(g) + u32::from(b),
                    _ => panic!("truecolor bolt has an RGB tone"),
                };
                assert!(brightness(flash.fg) > brightness(rest.fg));
            } else {
                assert_eq!(flash.fg, rest.fg);
                assert!(flash.add_modifier.contains(Modifier::UNDERLINED));
            }
            flashes
        });
        assert_ne!(flashes[0], flashes[1], "{mode:?}");
    }
}

#[test]
fn fast_bolt_keeps_its_room_before_the_tier_move_mark() {
    let mut state = fast_agent("fast", AgentStatus::Idle);
    state.model = Some("astra".to_owned());
    state.effort = None;
    state.name = Some("abcdefghijklmnop".to_owned());
    state.name_explicit = true;
    state.tier = Some(
        serde_json::from_value(serde_json::json!({
            "tier": "senior", "model": "astra",
            "unbuildable": [{"model": "opus", "error": "enable model invocation"}]
        }))
        .unwrap(),
    );
    let theme = Theme::fixed(false);
    let snapshot = snapshot_with(vec![state]);
    for width in [33, 34, 35, 36, 37] {
        let text = identity_text(&snapshot, &theme, width + 2);
        assert!(text.contains("abcdefghijklmnop · "), "{width}: {text}");
        let model = if width >= 34 { "Astra ϟ" } else { "Ast… ϟ" };
        assert!(text.contains(model), "{width}: {text}");
        assert_eq!(text.contains("ϟ ↪"), width >= 36, "{width}: {text}");
        assert_eq!(text.contains('↪'), width >= 36, "{width}: {text}");
    }
}

#[test]
fn yolo_tag_renders_only_for_yolo_launch_mode_in_alarm_red_with_no_added_height() {
    use crate::agents::{LivePermissionMode, PermissionMode};
    use crate::sidebar_pane::render::theme::Component;

    let theme = Theme::fixed(false);
    let plain_state = fast_agent("mode", AgentStatus::Running);
    let plain_snap = snapshot_with(vec![plain_state.clone()]);
    let plain_lines = group_lines_at_width(&plain_snap, &theme, usize::MAX, 64);

    for (kind, mode, live) in [
        ("codex", PermissionMode::Yolo, None),
        ("opencode", PermissionMode::AutoApprove, None),
        (
            "claude",
            PermissionMode::Yolo,
            Some(LivePermissionMode::Plan),
        ),
    ] {
        let mut state = plain_state.clone();
        state.kind = crate::ids::AgentKind::new_unchecked(kind);
        state.mode = Some(mode);
        state.context.as_mut().unwrap().permission_mode = live;
        let snap = snapshot_with(vec![state]);
        let lines = group_lines_at_width(&snap, &theme, usize::MAX, 64);
        assert_eq!(
            lines.len(),
            plain_lines.len(),
            "yolo tag must not add height for {kind}/{mode:?}"
        );
        let identity = lines
            .iter()
            .find(|line| line.to_string().contains("$1.00"))
            .unwrap();
        let text = identity.to_string();
        assert!(
            text.contains("· yolo"),
            "identity line must show yolo for {kind}/{mode:?}: {text}"
        );
        assert!(text.contains("Sol 6.1 ϟ"), "fast bolt stays intact: {text}");
        assert!(text.trim_end().ends_with("$1.00"), "{text}");
        let span = identity
            .spans
            .iter()
            .find(|span| span.content == "yolo")
            .unwrap();
        assert_eq!(
            span.style.fg,
            Some(theme.component(Component::PermissionModeYolo)),
            "{kind}/{mode:?} must resolve through PermissionModeYolo"
        );
    }

    for (kind, mode, live) in [
        (
            "claude",
            Some(PermissionMode::Auto),
            Some(LivePermissionMode::Yolo),
        ),
        (
            "claude",
            Some(PermissionMode::AutoApprove),
            Some(LivePermissionMode::Auto),
        ),
        (
            "claude",
            Some(PermissionMode::Ask),
            Some(LivePermissionMode::Ask),
        ),
        (
            "claude",
            Some(PermissionMode::Plan),
            Some(LivePermissionMode::Plan),
        ),
        ("claude", None, Some(LivePermissionMode::Yolo)),
        ("codex", Some(PermissionMode::Auto), None),
        ("codex", None, None),
    ] {
        let mut state = plain_state.clone();
        state.kind = crate::ids::AgentKind::new_unchecked(kind);
        state.mode = mode;
        state.context.as_mut().unwrap().permission_mode = live;
        let snap = snapshot_with(vec![state]);
        let text = identity_text(&snap, &theme, 64);
        for word in ["yolo", "auto", "plan", "ask", "edits"] {
            assert!(
                !text.contains(&format!("· {word}")),
                "non-yolo {kind}/{mode:?}/{live:?} must draw no tag ({word}): {text}"
            );
        }
    }

    let mut modelless = plain_state.clone();
    modelless.model = None;
    modelless.effort = None;
    modelless.mode = Some(PermissionMode::Yolo);
    modelless.context.as_mut().unwrap().fast = Some(false);
    let modelless_snap = snapshot_with(vec![modelless]);
    let text_l2 = identity_text(&modelless_snap, &theme, 50);
    assert!(
        text_l2.contains("· yolo"),
        "model-less non-L0 card shows yolo: {text_l2}"
    );
    let text_l1 = identity_text(&modelless_snap, &theme, 32);
    assert!(
        text_l1.contains("· yolo"),
        "model-less 32-column card shows yolo: {text_l1}"
    );
    let text_l0 = identity_text(&modelless_snap, &theme, 31);
    assert!(
        !text_l0.contains("yolo"),
        "L0 card below 32 columns omits yolo: {text_l0}"
    );
}

#[test]
fn yolo_tag_never_disappears_as_pane_widens() {
    use crate::agents::PermissionMode;

    let theme = Theme::fixed(false);

    for (label, handle, model, effort, fast) in [
        (
            "opus_fast_xhigh_yolo",
            "planner",
            "claude-opus-4-8",
            "xhigh",
            true,
        ),
        (
            "multiword_high_yolo",
            "coder",
            "gemini-3.1-flash-lite",
            "high",
            false,
        ),
    ] {
        let mut state = fast_agent(handle, AgentStatus::Running);
        state.name = Some(handle.to_owned());
        state.name_explicit = true;
        state.model = Some(model.to_owned());
        state.effort = Some(effort.to_owned());
        state.mode = Some(PermissionMode::Yolo);
        let ctx = state.context.as_mut().unwrap();
        ctx.model_id = Some(model.to_owned());
        ctx.effort = Some(effort.to_owned());
        ctx.fast = Some(fast);
        let snap = snapshot_with(vec![state]);
        let needle = "· yolo";
        let mut first_seen: Option<usize> = None;
        for width in 24..=80 {
            let text = identity_text(&snap, &theme, width);
            let has_tag = text.contains(needle);
            if has_tag {
                if first_seen.is_none() {
                    first_seen = Some(width);
                }
            } else if let Some(seen_at) = first_seen {
                panic!(
                    "{label}: `yolo` appeared at width {seen_at} then vanished at width {width}: {text:?}"
                );
            }
        }
        let seen_at = first_seen.expect("yolo must appear within 24..=80");
        assert!(seen_at >= 32, "{label}: yolo must stay hidden at L0");
        assert!(
            !identity_text(&snap, &theme, seen_at - 1).contains(needle),
            "{label}: width {} must omit yolo",
            seen_at - 1
        );
        assert!(
            identity_text(&snap, &theme, seen_at).contains(needle),
            "{label}: width {seen_at} must show yolo"
        );
        let wide = identity_text(&snap, &theme, 80);
        assert!(
            wide.contains(&format!("· {effort} · yolo")),
            "{label}: wide identity line keeps reasoning before yolo: {wide:?}"
        );
    }
}
