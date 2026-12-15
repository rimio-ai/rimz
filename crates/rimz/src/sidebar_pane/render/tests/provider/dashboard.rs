use super::*;
use crate::sidebar_pane::render::PresentationToggles;
use crate::sidebar_pane::render::ViewportRequest;

#[test]
fn pi_block_follows_the_card_then_memory_then_the_top_level_in_both_layouts() {
    let mut agents = Vec::new();
    for (id, provider) in [
        ("api", Some("anthropic")),
        ("oauth", Some("openai-codex")),
        ("silent", None),
    ] {
        let mut card = agent(
            id,
            "pi",
            AgentStatus::Idle,
            Some("/repo/main"),
            Some("main"),
            None,
        );
        card.context = Some(AgentContext {
            sub_provider: provider.map(ToOwned::to_owned),
            ..Default::default()
        });
        agents.push(card);
    }
    let mut snapshot = snapshot_with(agents);
    let mut top = provider_panel("pi", "Pi", 28, true, false, Some((20, 30)));
    top.sub_provider = Some("openai-codex".to_owned());
    top.plan = Some(crate::store::snapshot::ProviderPlan {
        tier: "OpenAI-Codex OAuth".to_owned(),
        name: Some("OpenAI-Codex OAuth".to_owned()),
    });
    top.art.clear();
    let mut alternate = top.clone();
    alternate.sub_provider = Some("anthropic".to_owned());
    alternate.plan = Some(crate::store::snapshot::ProviderPlan {
        tier: "Anthropic API Key".to_owned(),
        name: None,
    });
    alternate.metered = false;
    alternate.windows.clear();
    top.alternates = vec![alternate];
    snapshot.providers = vec![top];
    let mut results = Vec::new();
    for layout in [
        crate::config::ProviderTabsMode::Always,
        crate::config::ProviderTabsMode::Never,
    ] {
        snapshot.theme.display.provider_tabs = layout;
        for (selected, remembered, remove_alternate) in [
            (Some("api"), None, false),
            (Some("oauth"), Some("anthropic"), false),
            (Some("silent"), Some("anthropic"), false),
            (None, Some("anthropic"), false),
            (None, Some("anthropic"), true),
            (None, None, false),
        ] {
            let mut frame = snapshot.clone();
            if remove_alternate {
                frame.providers[0].alternates.clear();
            }
            let mut ui = ViewState::default();
            ui.selected_index = selected.map(|id| {
                ui.visible_roster(&frame)
                    .rows()
                    .iter()
                    .position(|row| row.id == id)
                    .unwrap()
            });
            if let Some(provider) = remembered {
                ui.last_sub_providers.insert(
                    crate::ids::AgentKind::new_unchecked("pi"),
                    provider.to_owned(),
                );
            }
            let screen = snapshot_to_screen_with_alert_and_ui(
                &frame,
                None,
                &ui,
                &UiState::default(),
                72,
                50,
            );
            results.push((
                screen.contains("Anthropic API Key"),
                screen.contains("OpenAI-Codex OAuth"),
                screen.contains('∞'),
                screen.contains("5h"),
            ));
        }
    }
    let expected = [
        (true, false, true, false),
        (false, true, false, true),
        (true, false, true, false),
        (true, false, true, false),
        (false, true, false, true),
        (false, true, false, true),
    ];
    assert_eq!(results, expected.repeat(2));
}

#[test]
fn undecided_panel_keeps_its_header_and_stats_without_claiming_a_plan_or_budget() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("pi", "Pi", 28, false, false, None);
    panel.undecided = true;
    panel.plan = None;
    panel.art.clear();
    let panels = [panel];
    let outcomes: Vec<_> = [
        Dashboard::stacked(&theme, &panels),
        Dashboard::tabbed(&theme, &panels),
    ]
    .into_iter()
    .map(|dashboard| {
        let text = dashboard.width(60).text();
        (
            text.contains("Pi"),
            text.contains("api"),
            text.contains('∞'),
            text.contains('◎'),
            text.contains('▰'),
        )
    })
    .collect();
    assert_eq!(outcomes, [(true, false, false, true, false); 2]);
}

#[test]
fn qwen_shaped_panel_shows_a_month_ceiling_on_the_week() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("qwen", "Qwen", 1, true, false, None);
    let emblem = crate::agents::emblem_for("qwen");
    panel.art = emblem.lines;
    panel.art_tints = emblem.tints;
    panel.version = Some("1.0.0".to_owned());
    panel.plan = Some(crate::store::snapshot::ProviderPlan {
        tier: "Alibaba Coding Plan".to_owned(),
        name: None,
    });
    panel.windows = [(300, 300, 1200), (10_080, 600, 3000), (43_200, 5000, 6000)]
        .into_iter()
        .map(|(mins, used, limit)| {
            let amount = crate::agents::context::WindowAmount { used, limit };
            RateLimitWindow {
                duration_mins: Some(mins),
                used_percentage: Some(amount.used_percentage()),
                amount: Some(amount),
                resets_at: Some(fixed_now() + Duration::from_secs(3_600)),
                observed_at: Some(fixed_now()),
                source: crate::agents::context::WindowSource::Authoritative,
                fixed_period: mins == 43_200,
                ..Default::default()
            }
        })
        .collect();
    let panels = [panel];
    let rendered = Dashboard::stacked(&theme, &panels).width(60).text();
    assert!(rendered.contains("5h") && rendered.contains("7d"));
    assert_eq!(rendered.matches('╎').count(), 1);
    assert!(!rendered.contains("mo "));
    assert_snapshot("provider_qwen_ceiling", rendered);
}

fn skipped(count: usize, digest: &str) -> Option<crate::store::snapshot::SkippedSettings> {
    Some(crate::store::snapshot::SkippedSettings {
        count,
        digest: digest.into(),
    })
}

fn bottom_chrome_text(snapshot: &SidebarSnapshot, view: &ViewState, cells: usize) -> String {
    let roster = VisibleRoster::new(snapshot, &BodyLens::default(), &Default::default(), None);
    let block = compose::build_bottom_chrome(
        snapshot,
        None,
        &Theme::fixed(false),
        cells,
        view,
        &UiState::default(),
        &roster,
        None,
    );
    block
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn skipped_settings_notice_shows_until_this_list_is_dismissed() {
    let mut snapshot = snapshot_with(Vec::new());
    snapshot.providers = two_provider_panels();
    let chip = "⚠ 2 settings skipped";
    for (shown, dismissed, visible) in [
        (skipped(2, "aa"), None, true),
        (None, None, false),
        (skipped(2, "aa"), Some("aa"), false),
        (skipped(2, "bb"), Some("aa"), true),
    ] {
        snapshot.skipped_settings = shown;
        let view = ViewState {
            dismissed_skipped: dismissed.map(Into::into),
            ..Default::default()
        };
        let text = bottom_chrome_text(&snapshot, &view, 90);
        assert_eq!(text.contains(chip), visible, "{dismissed:?}\n{text}");
        assert_eq!(text.contains("skipped"), visible, "{text}");
    }
    snapshot.skipped_settings = skipped(1, "aa");
    let text = bottom_chrome_text(&snapshot, &ViewState::default(), 90);
    assert!(text.contains("⚠ 1 setting skipped"), "{text}");
    assert!(!text.contains("dismiss"), "{text}");
    assert!(!text.contains("rimz doctor"), "{text}");
}

#[test]
fn skipped_settings_stays_on_the_folded_footer_and_clears_on_dismissal() {
    let mut snapshot = snapshot_with(Vec::new());
    snapshot.providers = two_provider_panels();
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Always;
    snapshot.theme.pets.enabled = true;
    let clean = bottom_chrome_text(&snapshot, &ViewState::default(), 60);
    snapshot.skipped_settings = skipped(2, "aa");
    let shown = bottom_chrome_text(&snapshot, &ViewState::default(), 60);
    assert_eq!(
        shown.lines().count(),
        clean.lines().count(),
        "a skipped-settings chip must not unfold the folded footer:\n{shown}\n---\n{clean}"
    );
    assert!(
        shown
            .lines()
            .last()
            .unwrap()
            .contains("⚠ 2 settings skipped"),
        "{shown}"
    );
    let dismissed = ViewState {
        dismissed_skipped: Some("aa".into()),
        ..Default::default()
    };
    assert_eq!(bottom_chrome_text(&snapshot, &dismissed, 60), clean);
}

#[test]
fn skipped_settings_chip_shortens_on_a_narrow_pane_without_adding_rows() {
    let mut snapshot = snapshot_with(Vec::new());
    snapshot.skipped_settings = skipped(2, "aa");
    let wide = bottom_chrome_text(&snapshot, &ViewState::default(), 46);
    let narrow = bottom_chrome_text(&snapshot, &ViewState::default(), 20);
    assert_eq!(wide.lines().count(), narrow.lines().count());
    assert!(
        wide.lines()
            .last()
            .unwrap()
            .contains("⚠ 2 settings skipped"),
        "{wide}"
    );
    assert!(
        narrow.lines().last().unwrap().contains("⚠ 2 skipped"),
        "{narrow}"
    );
    assert!(
        narrow
            .lines()
            .all(|line| crate::sidebar_pane::render::layout::text_width(line) <= 20),
        "{narrow}"
    );
}

#[test]
fn no_selection_derives_no_provider_and_rests_the_pet() {
    let mut snapshot = snapshot_with(vec![agent(
        "running",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        None,
    )]);
    snapshot.providers = two_provider_panels();
    snapshot.providers.reverse();
    let mut ui = ViewState::default();
    assert_eq!(selected_agent_kind(&snapshot, &ui), None);
    assert_eq!(selected_pet_action(&snapshot, &ui), PetAction::Idle);
    assert_eq!(
        active_dashboard_tab(&snapshot, &ui).unwrap().kind.as_str(),
        "codex"
    );
    ui.last_agent_kind = Some(crate::ids::AgentKind::new_unchecked("claude"));
    assert_eq!(
        active_dashboard_tab(&snapshot, &ui).unwrap().kind.as_str(),
        "claude"
    );
}
use ratatui::Terminal;
use ratatui::backend::TestBackend;

#[test]
fn render_provider_dashboard_two_logins() {
    let theme = Theme::fixed(false);
    let native = provider_panel("claude", "Claude", 173, true, false, Some((20, 10)));
    let mut work = provider_panel("claude", "Claude · work", 173, true, false, Some((100, 70)));
    work.account = "work".parse().unwrap();
    let panels = [native, work];
    let rendered = Dashboard::stacked(&theme, &panels).text();
    assert!(rendered.contains("Claude · work"), "{rendered}");
    assert_snapshot("provider_dashboard_two_logins", rendered);
    let block = Dashboard::tabbed(&theme, &panels).width(80).block();
    let keys: Vec<_> = block
        .interactions
        .regions()
        .iter()
        .filter_map(|hit| match &hit.target {
            HitTarget::ProviderTab(login) => Some(login.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(keys, ["claude@default", "claude@work"]);
}

#[test]
fn tab_rail_matches_painted_columns_at_unicode_label_drop_boundaries() {
    let theme = Theme::fixed(false);
    for (title, full_width) in [
        ("Codex · 仕事", 38),
        ("Codex · e\u{301}", 35),
        ("Codex · wo\u{200b}rk", 38),
    ] {
        let panels = [
            provider_panel("codex", title, 33, false, false, None),
            provider_panel("claude", "Claude", 173, false, false, None),
            provider_panel("pi", "Pi", 28, false, false, None),
        ];
        for width in full_width - 1..=full_width + 1 {
            let block = Dashboard::tabbed(&theme, &panels)
                .active("codex")
                .width(width)
                .block();
            let rail = rail_text(&block.lines);
            let hits = block.interactions.regions();
            let expected = &panels[..if width < full_width { 2 } else { 3 }];
            assert_eq!(
                hits.iter().map(provider_tab_kind).collect::<Vec<_>>(),
                expected
                    .iter()
                    .map(|panel| panel.kind.as_str())
                    .collect::<Vec<_>>(),
                "whole tabs at width {width}: {rail}"
            );
            assert_eq!(block.lines[0].width(), width, "{rail}");
            assert_eq!(rail.contains(" Pi "), width >= full_width, "{rail}");
            for (panel, hit) in expected.iter().zip(hits) {
                let start = rail.find(&panel.product_name).expect("complete tab label");
                let end = start + panel.product_name.len();
                let column = Line::from(&rail[..start]).width() as u16;
                let label_width = Line::from(panel.product_name.as_str()).width() as u16;
                assert_eq!(
                    hit.columns,
                    column - 2..column + label_width + 2,
                    "hit covers the painted tab at width {width}: {rail}"
                );
                assert_eq!(hit.rows, 0..1);
                assert!(hit.columns.end as usize <= width, "{rail}");
                assert!(rail[..start].ends_with("─ "), "{rail}");
                assert!(rail[end..].starts_with(" ─"), "unclipped tab: {rail}");
            }
        }
    }
}

#[test]
fn dashboard_mode_is_selected_once_from_display_and_pet_settings() {
    let mut snapshot = snapshot_with(Vec::new());
    snapshot.providers = two_provider_panels();
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Never;
    assert_eq!(dashboard_mode(&snapshot), DashboardMode::Stacked);

    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Always;
    assert_eq!(dashboard_mode(&snapshot), DashboardMode::Tabbed);

    snapshot.theme.pets.enabled = true;
    assert_eq!(dashboard_mode(&snapshot), DashboardMode::Pet);
}

fn assert_one_bar_emblem_raised(mode: DashboardMode, width: usize, crest_offset: usize) {
    let theme = Theme::fixed(false);
    let two_bars = [provider_panel(
        "claude",
        "Claude",
        173,
        true,
        false,
        Some((20, 30)),
    )];
    let mut one_bar = two_bars.clone();
    one_bar[0].windows.remove(0);
    let texts = Dashboard::new(&theme, &one_bar, mode).width(width).texts();
    let two_bar_lines = Dashboard::new(&theme, &two_bars, mode).width(width).lines();
    assert_eq!(texts.len() + 1, two_bar_lines.len(), "{}", texts.join("\n"));
    let header = texts
        .iter()
        .position(|line| line.contains("Claude Max"))
        .unwrap();
    let crest = header + crest_offset;
    for (index, art) in one_bar[0].art.iter().enumerate() {
        assert!(
            texts[crest + index].contains(art.trim()),
            "{}",
            texts.join("\n")
        );
    }
    assert!(texts[crest + 1].contains('◎'));
    assert!(texts[crest + 2].contains("7d"));
}

#[test]
fn one_bar_emblem_rides_the_tabbed_header() {
    assert_one_bar_emblem_raised(DashboardMode::Tabbed, 54, 0);
}

#[test]
fn one_bar_emblem_rides_the_wide_stacked_spacer() {
    assert_one_bar_emblem_raised(DashboardMode::Stacked, 52, 1);
}

#[test]
fn one_bar_emblem_rides_the_normal_stacked_header() {
    assert_one_bar_emblem_raised(DashboardMode::Stacked, 40, 0);
}

#[test]
fn one_bar_emblem_rides_the_narrow_stacked_header() {
    assert_one_bar_emblem_raised(DashboardMode::Stacked, 34, 0);
}

#[test]
fn undecided_emblem_uses_the_same_crest_slot_without_a_bar() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("claude", "Claude", 173, false, false, None);
    panel.undecided = true;
    panel.plan = None;
    let panels = [panel];
    let texts = Dashboard::tabbed(&theme, &panels).texts();
    let header = texts
        .iter()
        .position(|line| line.contains("v2.1.158"))
        .unwrap();
    for (index, art) in panels[0].art.iter().enumerate() {
        assert!(
            texts[header + index].contains(art.trim()),
            "{}",
            texts.join("\n")
        );
    }
    assert!(texts[header + 1].contains('◎'));
}

fn copilot_panel() -> crate::store::snapshot::SidebarProviderPanel {
    let definition = crate::agents::spec_by_kind("copilot").expect("copilot definition");
    let emblem = crate::agents::emblem_for("copilot");
    let mut panel = provider_panel(
        "copilot",
        definition.display_name,
        definition.brand.color,
        false,
        false,
        None,
    );
    panel.art = emblem.lines;
    panel.art_tints = emblem.tints;
    panel
}

#[test]
fn copilot_crest_rides_tabbed_header_without_growing_the_block() {
    let theme = Theme::fixed(false);
    let copilot = [copilot_panel()];
    let claude = [provider_panel(
        "claude",
        "Claude",
        173,
        true,
        false,
        Some((20, 30)),
    )];
    let copilot_lines = Dashboard::tabbed(&theme, &copilot).lines();
    let claude_lines = Dashboard::tabbed(&theme, &claude).lines();
    let texts = line_texts(&copilot_lines);
    let header = texts
        .iter()
        .find(|line| line.contains("v2.1.158"))
        .expect("tabbed provider header");

    assert!(header.contains(" ╭─╮╭─╮"), "{header}");
    assert_eq!(copilot_lines.len(), claude_lines.len());
    let mut two_bar_copilot = copilot_panel();
    two_bar_copilot.metered = true;
    two_bar_copilot.windows = claude[0].windows.clone();
    assert_eq!(
        copilot_lines.len(),
        Dashboard::tabbed(&theme, &[two_bar_copilot]).lines().len()
    );
}

#[test]
fn copilot_crest_uses_wide_stacked_spacer() {
    let theme = Theme::fixed(false);
    let texts = Dashboard::stacked(&theme, &[copilot_panel()]).texts();
    let crest = texts
        .iter()
        .position(|line| line.contains("╭─╮╭─╮"))
        .expect("copilot crest");

    assert!(
        texts[crest].starts_with(" ╭─╮╭─╮")
            && texts[crest + 1].starts_with(" ╰─╯╰─╯")
            && texts[crest + 2].starts_with(" █ ▘▝ █")
            && texts[crest + 3].starts_with("  ▔▔▔▔"),
        "{}",
        texts.join("\n")
    );
}

#[test]
fn theme_supplied_narrow_art_centers_as_one_emblem() {
    let theme = Theme::fixed(false);
    let mut panel = copilot_panel();
    panel.art = vec!["xxx".to_owned(), " x ".to_owned()];
    panel.art_tints.clear();

    let texts = Dashboard::stacked(&theme, &[panel]).texts();

    assert!(texts.iter().any(|line| line.starts_with("   xxx   ")));
    assert!(texts.iter().any(|line| line.starts_with("    x    ")));
    let header = texts
        .iter()
        .position(|line| line.contains("v2.1.158"))
        .unwrap();
    assert!(texts[header + 2].starts_with("   xxx   "));
}

#[test]
fn copilot_art_spans_use_catalog_tints_over_the_brand_tone() {
    let theme = Theme::fixed(false);
    let lines = Dashboard::stacked(&theme, &[copilot_panel()]).lines();
    let art_spans = lines
        .iter()
        .flat_map(|line| &line.spans)
        .collect::<Vec<_>>();
    let tint = |part: &str| {
        art_spans
            .iter()
            .find(|span| span.content.contains(part))
            .unwrap_or_else(|| panic!("{part} span"))
            .style
            .fg
    };

    assert_eq!(tint("╭─╮╭─╮"), Some(Color::Indexed(33)), "goggle");
    assert_eq!(tint("▘▝"), Some(Color::Indexed(84)), "eyes");
    assert_eq!(tint("█"), Some(Color::Indexed(99)), "head");
}

#[test]
fn copilot_art_stays_out_of_narrow_headers() {
    let theme = Theme::fixed(false);
    let rendered = Dashboard::tabbed(&theme, &[copilot_panel()])
        .width(33)
        .text();

    assert!(!rendered.contains("╭─╮╭─╮"), "{rendered}");
    assert!(!rendered.contains("╰─╯╰─╯"), "{rendered}");
}

/// The pinned per-provider dashboard, tabbed: the tab rail names every account
/// (the active tab a brand-filled chip set into the top hairline), and only the
/// active provider's block paints — here the selection-derived Claude tab, a metered block (the
/// de-named header with plan and version indented to the stats column, the
/// `⇅ rc` flag pinned top-right; the brand emblem; the `◎` session count
/// leading today's stats; 5h/7d "mana" bars draining toward their resets). The
/// other account stays a dim label resting in the rail, its block off screen.
#[test]
fn render_provider_dashboard_pins_panel_with_bars_and_rc_flag() {
    let mut snapshot = tabbed_provider_snapshot();
    let parent = snapshot.providers[0].windows[1].clone();
    snapshot.providers[0].windows.push(RateLimitWindow {
        scope: Some(crate::agents::RateLimitWindowScope {
            id: "model:fable".to_owned(),
            label: "Fable".to_owned(),
        }),
        used_percentage: Some(58),
        ..parent
    });
    let rendered = snapshot_to_screen(&snapshot, 54, 34);

    // The tab rail names both accounts set into the line; the active chip is a
    // styled span, so text snapshots only pin the semantic labels.
    assert!(
        rendered.contains("Claude") && rendered.contains("Codex"),
        "both tabs rest in the rail:\n{rendered}"
    );
    // The metered Claude block: the rail names the account, so the header
    // drops the name and reads plan-first with the `⇅ rc` remote-control flag
    // pinned to the top-right corner, then today's stats and 5h/7d budget bars
    // paint beside the emblem.
    assert!(rendered.contains("Claude Max · v2.1.158"), "{rendered}");
    assert!(
        !rendered.contains("Claude v2.1.158"),
        "the tabbed header repeats no product name:\n{rendered}"
    );
    assert!(
        rendered.contains("⇅ rc"),
        "rc flag pinned right:\n{rendered}"
    );
    assert!(rendered.contains('◎'), "the session count:\n{rendered}");
    assert!(rendered.contains("5h"), "{rendered}");
    assert!(rendered.contains("7d"), "{rendered}");
    assert!(rendered.contains('▰'), "a draining mana bar:\n{rendered}");
    assert!(
        rendered.contains('╱'),
        "a model sub-cap marks its own remaining budget on the weekly bar:\n{rendered}"
    );
    assert!(rendered.contains('↻'), "a reset countdown:\n{rendered}");
    // The inactive Codex block stays off screen — only its tab label shows.
    assert!(
        !rendered.contains("Codex v0.135.0"),
        "the inactive tab paints no block:\n{rendered}"
    );
    assert!(!rendered.contains('∞'), "no unmetered bar:\n{rendered}");
    assert_snapshot("provider_dashboard", rendered);
}

#[test]
fn render_provider_dashboard_marks_a_down_rc_host_in_alarm_color() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("claude", "Claude", 173, false, true, None);
    panel.remote_control = crate::store::snapshot::RemoteControlBadge::Down;

    let lines = Dashboard::stacked(&theme, &[panel]).lines();
    let flag = lines
        .iter()
        .flat_map(|line| &line.spans)
        .find(|span| span.content.contains("⇅ rc"))
        .expect("remote-control flag");

    assert_eq!(flag.style, theme.alarm(Modifier::BOLD));
}

#[test]
fn render_provider_dashboard_mutes_an_rc_host_the_user_waived_for_the_run() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("claude", "Claude", 173, false, true, None);
    panel.remote_control = crate::store::snapshot::RemoteControlBadge::OffForRun;

    let lines = Dashboard::stacked(&theme, &[panel]).lines();
    let flag = lines
        .iter()
        .flat_map(|line| &line.spans)
        .find(|span| span.content.contains("⇅ rc"))
        .expect("remote-control flag");

    assert_eq!(flag.style, theme.muted().add_modifier(Modifier::BOLD));
    assert!(flag.content.ends_with("rc off"), "{}", flag.content);
}

/// Regression (`fix(budget): keep daily caps config-armed and quiet`): a cap
/// that is merely close stays out of the headline, and only a parked account
/// spells the cap out beside the day's spend.
#[test]
fn daily_cap_details_surface_only_while_parked() {
    let theme = Theme::default();
    for (spend_usd, parked, expected) in [(9.5, false, "$3.50"), (10.25, true, "$10.25 of $10/day")]
    {
        let mut panels = two_provider_panels();
        panels[0].day_budget = Some(crate::store::snapshot::DailyBudgetView {
            cap_usd: 10.0,
            spend_usd,
            parked,
        });
        let rendered = Dashboard::stacked(&theme, &panels[..1]).text();

        assert!(rendered.contains(expected), "{expected}: {rendered}");
        if !parked {
            assert!(
                !rendered.contains(" of "),
                "healthy cap stays quiet: {rendered}"
            );
        }
    }
}

#[test]
fn ledgerless_provider_renders_placeholder_stats_row() {
    let theme = Theme::default();
    let mut antigravity = provider_panel("antigravity", "Antigravity", 33, true, false, None);
    antigravity.active_sessions = 1;
    antigravity.spending = None;
    let rendered = Dashboard::stacked(&theme, &[antigravity]).text();

    assert!(rendered.contains("◎ 1"), "{rendered}");
    for placeholder in ["◇ –", "↘ –", "↗ –", "◌ –", "$ –"] {
        assert!(rendered.contains(placeholder), "{placeholder}: {rendered}");
    }
    assert!(!rendered.contains("$0.00"), "{rendered}");

    let accounted = [provider_panel("claude", "Claude", 173, true, false, None)];
    let rendered = Dashboard::stacked(&theme, &accounted).text();

    assert!(rendered.contains("◎ 12"), "{rendered}");
    assert!(rendered.contains("◇ 498k"), "{rendered}");
    assert!(rendered.contains("$3.50"), "{rendered}");
}

#[test]
fn render_provider_dashboard_pins_empty_state_template() {
    let theme = Theme::fixed(false);
    let mut claude = provider_panel("claude", "Claude", 173, true, false, None);
    claude.active_sessions = 0;
    claude.spending = None;
    claude.window_placeholders = vec!["5h".to_owned(), "7d".to_owned()];
    let rendered = Dashboard::stacked(&theme, &[claude]).text();

    assert!(rendered.contains("Claude v2.1.158 · Claude Max"));
    assert!(rendered.contains("◎ 0  ◇ – ↘ – ↗ – ◌ –"));
    assert!(rendered.contains("$ –"));
    assert!(rendered.contains("5h"));
    assert!(rendered.contains("7d"));
    assert!(!rendered.contains('↻'));
    assert_snapshot("provider_dashboard_empty_state", rendered);
}
/// The dashboard paints the Codex block whichever way the active tab is
/// derived: a manual pick (`←`/`→` or a click on the label) swaps the chip onto
/// `Codex` — fill alone, no glyph moves in the rail — and with no manual pick
/// the focus follows the selected pane's provider. Either way the unmetered
/// block (the `∞` icon at the front, a full `▰` bar, no countdown) paints
/// where Claude's was and the Claude block stays off screen.
#[test]
fn render_provider_dashboard_codex_tab_paints_however_derived() {
    // A manual tab pick over a selected Claude row swaps to the Codex block.
    let snapshot = tabbed_provider_snapshot();
    let ui = ViewState {
        selected_index: Some(0),
        toggles: PresentationToggles {
            dashboard_tab: Some(DashboardTab {
                login: "codex@default".parse().unwrap(),
                derived_at_start: Some(crate::ids::AgentKind::new_unchecked("claude")),
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let pane_ui = UiState::default();
    let rendered = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 54, 34);

    assert!(
        rendered.contains("ChatGPT Pro 200 · v0.135.0"),
        "{rendered}"
    );
    assert!(rendered.contains('∞'), "infinity at the front:\n{rendered}");
    assert!(rendered.contains('▰'), "the full ∞ bar:\n{rendered}");
    assert!(!rendered.contains('▱'), "no empty track:\n{rendered}");
    assert!(
        !rendered.contains("Claude Max"),
        "the unpicked block stays off screen:\n{rendered}"
    );
    assert_snapshot("provider_dashboard_codex_tab", rendered);

    // With no manual pick, the focus follows a selected Codex row to the same
    // block, however the panels are ordered.
    let codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("add tests"),
    );
    let mut snapshot = snapshot_with(vec![codex]);
    snapshot.providers = two_provider_panels();
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Always;
    let rendered = snapshot_to_screen(&snapshot, 54, 34);

    assert!(
        rendered.contains("ChatGPT Pro 200 · v0.135.0"),
        "{rendered}"
    );
    assert!(
        !rendered.contains("Claude Max"),
        "the other block stays off screen:\n{rendered}"
    );
    let rail = rendered
        .lines()
        .find(|line| line.contains("Codex") && line.contains("Claude"))
        .expect("the tab rail");
    assert!(
        rail.find("Codex") < rail.find("Claude"),
        "the selected card's provider leads the rail:\n{rail}"
    );
}

/// The `▬` credit header shows for any kind with credits to report: a zero
/// count and an absent record leave the header off.
#[test]
fn reset_credit_header_shows_for_any_kind_with_credits() {
    let theme = Theme::fixed(false);
    let credits = |count| {
        Some(crate::ResetCredits {
            count,
            soonest_expiry: Some(fixed_now() + Duration::from_secs(36 * 3_600)),
            expiries: Vec::new(),
            effect: crate::agents::RedeemEffect::RestartsWindow,
            grants: Vec::new(),
        })
    };
    let mut codex = provider_panel("codex", "Codex", 33, false, false, None);
    codex.reset_credits = credits(3);
    let mut non_codex = provider_panel("claude", "Claude", 173, false, false, None);
    non_codex.reset_credits = credits(3);
    let mut zero = provider_panel("codex", "Codex", 33, false, false, None);
    zero.reset_credits = credits(0);
    let absent = provider_panel("codex", "Codex", 33, false, false, None);

    let mut manual = codex.clone();
    manual.redeem_forecast = Some(crate::store::snapshot::RedeemForecast::Manual);
    for panel in [codex, manual, non_codex] {
        assert!(
            Dashboard::stacked(&theme, &[panel]).text().contains("▬ 3"),
            "an account with credits shows the manual header"
        );
    }
    for (panel, why) in [
        (zero, "a zero credit count"),
        (absent, "an absent credit record"),
    ] {
        let rendered = Dashboard::stacked(&theme, &[panel]).text();
        assert!(
            !rendered.contains('▬'),
            "{why} hides the header:\n{rendered}"
        );
    }
}

fn codex_credit_panel(
    forecast: Option<crate::store::snapshot::RedeemForecast>,
    expiry_hours: u64,
) -> crate::store::snapshot::SidebarProviderPanel {
    let mut panel = provider_panel("codex", "Codex", 33, true, false, Some((100, 20)));
    panel.reset_credits = Some(crate::ResetCredits {
        count: 2,
        soonest_expiry: Some(fixed_now() + Duration::from_secs(expiry_hours * 3_600)),
        expiries: Vec::new(),
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    });
    panel.redeem_forecast = forecast;
    panel
}

fn header_span_style(
    theme: &Theme,
    panel: &crate::store::snapshot::SidebarProviderPanel,
    content: &str,
) -> Option<Style> {
    Dashboard::stacked(theme, std::slice::from_ref(panel))
        .lines()
        .into_iter()
        .flat_map(|line| line.spans)
        .find(|span| span.content.as_ref() == content)
        .map(|span| span.style)
}

/// The marker says who redeems and when it is worth it, one glyph and one tone
/// for glyph and count per forecast, even beside a spent window. A panel with
/// no forecast draws as the user's at rest. Only `NowWaiting` moves: its glyph
/// alone breathes along the calm ramp at the frame's breath amount, bold held,
/// while every other state and the count ignore it.
#[test]
fn reset_marker_breathes_only_while_an_agent_waits_on_a_limit() {
    use crate::store::snapshot::RedeemForecast;
    let theme = Theme::fixed(false);
    let lit = theme.good(Modifier::BOLD);
    for (forecast, glyph, glyph_style, count_style) in [
        (None, "▬", theme.body(), theme.body()),
        (
            Some(RedeemForecast::Manual),
            "▬",
            theme.body(),
            theme.body(),
        ),
        (
            Some(RedeemForecast::Armed),
            "⟳",
            theme.good(Modifier::empty()),
            theme.body(),
        ),
        (
            Some(RedeemForecast::Holding),
            "⟳",
            theme.muted(),
            theme.body(),
        ),
        (
            Some(RedeemForecast::Soon),
            "▬",
            theme.good(Modifier::empty()),
            theme.body(),
        ),
        (Some(RedeemForecast::Now), "▬", lit, lit),
        (Some(RedeemForecast::NowWaiting), "▬", lit, lit),
    ] {
        let panel = codex_credit_panel(forecast, 36);
        for breath in [None, Some(1.0), Some(0.25)] {
            let breathing = breath.filter(|_| forecast == Some(RedeemForecast::NowWaiting));
            let expected = breathing.map_or(glyph_style, |amount| {
                theme.style(theme.calm_tone(amount), Modifier::BOLD)
            });
            let style = |content| {
                Dashboard::stacked(&theme, std::slice::from_ref(&panel))
                    .redeem_breath(breath)
                    .lines()
                    .into_iter()
                    .flat_map(|line| line.spans)
                    .find(|span| span.content.as_ref() == content)
                    .map(|span| span.style)
            };
            assert_eq!(
                style(glyph),
                Some(expected),
                "{forecast:?} {breath:?} glyph"
            );
            assert_eq!(
                style(" 2"),
                Some(count_style),
                "{forecast:?} {breath:?} count"
            );
        }
    }
}

/// The expiry rides the marker at any distance, floored to one unit: muted
/// from a week out on both shapes, then on a heat ramp while the user must act
/// and a calm ramp while auto-redeem handles it.
#[test]
fn reset_marker_shows_expiry_at_any_distance() {
    use crate::store::snapshot::RedeemForecast;
    let theme = Theme::fixed(false);
    for (hours, text) in [
        (3, "▬ 2 · 3h"),
        (6 * 24, "▬ 2 · 6d"),
        (7 * 24, "▬ 2 · 7d"),
        (400 * 24, "▬ 2 · 400d"),
    ] {
        let rendered = Dashboard::stacked(&theme, &[codex_credit_panel(None, hours)]).text();
        assert!(rendered.contains(text), "{hours}h:\n{rendered}");
    }

    let amount = reset_expiry_heat_amount(3.0).expect("heat amount");
    let manual = codex_credit_panel(Some(RedeemForecast::Manual), 3);
    let armed = codex_credit_panel(Some(RedeemForecast::Armed), 3);
    assert_eq!(
        header_span_style(&theme, &manual, "3h"),
        Some(theme.style(theme.heat_tone(amount), Modifier::empty())),
        "manual expiry heats"
    );
    assert_eq!(
        header_span_style(&theme, &armed, "3h"),
        Some(theme.style(theme.calm_tone(amount), Modifier::empty())),
        "armed expiry stays calm"
    );
    for forecast in [
        None,
        Some(RedeemForecast::Manual),
        Some(RedeemForecast::Armed),
        Some(RedeemForecast::Now),
    ] {
        let panel = codex_credit_panel(forecast, 7 * 24);
        assert_eq!(
            header_span_style(&theme, &panel, "7d"),
            Some(theme.muted()),
            "{forecast:?}: a week out is muted"
        );
    }
}

fn credit_header(panel: &crate::store::snapshot::SidebarProviderPanel, width: usize) -> String {
    let theme = Theme::fixed(false);
    Dashboard::stacked(&theme, std::slice::from_ref(panel))
        .width(width)
        .texts()
        .into_iter()
        .find(|line| line.contains("Codex"))
        .expect("header line")
}

/// Where the header cannot hold both, an expiry a week or more out drops
/// before the version does; a nearer expiry keeps its place and the version
/// drops instead. Each case runs at the width where the element drops and one
/// column either side.
#[test]
fn far_expiry_yields_before_the_version_at_narrow_widths() {
    let artless = |hours| {
        let mut panel = codex_credit_panel(None, hours);
        panel.art.clear();
        panel
    };
    let (far, near) = (artless(23 * 24), artless(3));
    // Both sides and the one-cell gap between them, read off an ample pane.
    let whole = |panel| {
        let header = credit_header(panel, 200);
        let (left, right) = header.split_once("  ").expect("pinned right side");
        left.chars().count() + 1 + right.trim().chars().count()
    };
    let (far_whole, near_whole) = (whole(&far), whole(&near));
    for width in [far_whole + 1, far_whole] {
        let header = credit_header(&far, width);
        assert!(
            header.contains("v2.1.158") && header.contains("▬ 2 · 23d"),
            "{width}: {header}"
        );
    }
    let header = credit_header(&far, far_whole - 1);
    assert!(
        header.contains("v2.1.158") && header.contains("▬ 2") && !header.contains("23d"),
        "a far expiry drops first:\n{header}"
    );
    for width in [near_whole + 1, near_whole] {
        let header = credit_header(&near, width);
        assert!(
            header.contains("v2.1.158") && header.contains("▬ 2 · 3h"),
            "{width}: {header}"
        );
    }
    let header = credit_header(&near, near_whole - 1);
    assert!(
        !header.contains("v2.1.158") && header.contains("▬ 2 · 3h"),
        "a near expiry keeps its place:\n{header}"
    );
    // Once the version is gone, the far expiry returns where it fits beside the
    // short left side.
    let short_left = header.split_once("  ").expect("pinned right side").0;
    let returns = short_left.chars().count() + 1 + "▬ 2 · 23d".chars().count();
    assert!(returns < far_whole - 1, "{returns} vs {far_whole}");
    for width in [returns + 1, returns] {
        let header = credit_header(&far, width);
        assert!(
            !header.contains("v2.1.158") && header.contains("▬ 2 · 23d"),
            "{width}: {header}"
        );
    }
    let header = credit_header(&far, returns - 1);
    assert!(
        !header.contains("v2.1.158") && header.contains("▬ 2") && !header.contains("23d"),
        "{}: {header}",
        returns - 1
    );
}

/// With nothing pinned right (no credits, no `rc` badge) no gap is kept, so the
/// version stays while the left side alone fits the pane.
#[test]
fn bare_header_keeps_its_version_until_the_left_side_overflows() {
    let mut panel = codex_credit_panel(None, 3);
    panel.reset_credits = None;
    panel.art.clear();
    let left = credit_header(&panel, 200).trim_end().chars().count();
    for width in [left + 1, left] {
        let header = credit_header(&panel, width);
        assert!(header.contains("v2.1.158"), "{width}: {header}");
    }
    let header = credit_header(&panel, left - 1);
    assert!(!header.contains("v2.1.158"), "{}: {header}", left - 1);
}

#[test]
fn reset_expiry_heat_amount_matches_expiry_boundaries() {
    fn assert_amount(hours: f64, expected: f32) {
        let actual = reset_expiry_heat_amount(hours).expect("heat amount");
        assert!(
            (actual - expected).abs() < 0.001,
            "{hours}h => {actual}, expected {expected}"
        );
    }

    assert_amount(0.0, 1.0);
    assert_amount(24.0, 1.0);
    assert_amount(48.0, 2.0 / 3.0);
    assert_amount(72.0, 1.0 / 3.0);
    assert_amount(167.999, 0.0);
    assert_eq!(reset_expiry_heat_amount(168.0), None);
    assert_amount(-1.0, 1.0);
}

/// The pets body carries the sprite and its caption, and claims no click
/// targets. Under `NO_COLOR` the sprite drops out entirely while the caption —
/// the part that carries meaning without color — stays.
#[test]
fn pets_dashboard_body_renders_sprite_and_caption() {
    for (no_color, sprite_visible) in [(false, true), (true, false)] {
        let theme = Theme::fixed(no_color);
        let pet = cell_pet(1, 1, "all caught up");
        let dashboard = Dashboard::pets(&theme, &[]).pet(&pet).width(24);
        let rendered = dashboard.text();

        assert_eq!(
            rendered.contains('▀'),
            sprite_visible,
            "no_color={no_color} sprite:\n{rendered}"
        );
        assert!(rendered.contains("all caught up"), "{rendered}");
        assert!(!rendered.contains("Pets"), "{rendered}");
        assert!(dashboard.hits().is_empty());
    }
}

/// Regression (`fix(pets): render pixel placeholders in ratatui buffer`): the
/// kitty pixel path paints placeholder clusters whose diacritics distinguish
/// row from column, and never falls back to cell-art glyphs.
#[test]
fn render_provider_dashboard_pixel_pet_renders_placeholder_clusters() {
    let theme = Theme::fixed(false);
    let providers = two_provider_panels();
    let pet = pixel_pet();
    let rendered = Dashboard::pets(&theme, &providers)
        .active("claude")
        .pet(&pet)
        .width(66)
        .text();

    for (row, col, why) in [
        (0, 0, "pixel placeholder cells render"),
        (0, 1, "placeholder columns carry distinct diacritics"),
        (1, 0, "placeholder rows carry distinct diacritics"),
    ] {
        assert!(
            rendered.contains(&crate::sidebar_pane::pixel::placeholder_cluster(row, col)),
            "{why}:\n{rendered}"
        );
    }
    assert!(
        !rendered.contains('▀'),
        "cell-art glyphs stay off pixel path:\n{rendered}"
    );
}

#[test]
fn render_provider_dashboard_pixel_pet_buffer_cells_carry_image_id_color() {
    let mut snapshot = tabbed_provider_snapshot();
    snapshot.theme.pets.enabled = true;
    let ui = ViewState {
        selected_index: Some(0),
        ..Default::default()
    };
    let pane_ui = UiState {
        pet: Some(pixel_pet()),
        ..Default::default()
    };

    let backend = TestBackend::new(54, 34);
    let mut terminal = Terminal::new(backend).unwrap();
    let mut ui = ui;
    let mut pane_ui = fixed_theme_ui(&snapshot, &pane_ui);
    draw_to_terminal(&mut terminal, &snapshot, None, &mut ui, &mut pane_ui).unwrap();
    let buffer = terminal.backend().buffer();
    let first = crate::sidebar_pane::pixel::placeholder_cluster(0, 0);
    let (x, y) = (0..buffer.area.height)
        .flat_map(|y| (0..buffer.area.width).map(move |x| (x, y)))
        .find(|(x, y)| buffer[(*x, *y)].symbol() == first)
        .expect("first placeholder cell");

    assert_eq!(buffer[(x, y)].fg, Color::Rgb(0x12, 0x34, 0x56));
    assert_eq!(
        buffer[(x + 1, y)].symbol(),
        crate::sidebar_pane::pixel::placeholder_cluster(0, 1)
    );
    assert_eq!(
        buffer[(x, y + 1)].symbol(),
        crate::sidebar_pane::pixel::placeholder_cluster(1, 0)
    );
    assert_eq!(buffer[(x + 1, y)].fg, Color::Rgb(0x12, 0x34, 0x56));
}

#[test]
fn render_provider_dashboard_pixel_pet_keeps_total_spacer_row() {
    let theme = Theme::fixed(false);
    let providers = two_provider_panels();
    let pet = pixel_pet();
    let texts = Dashboard::pets(&theme, &providers)
        .active("claude")
        .pet(&pet)
        .width(66)
        .texts();
    let total_index = texts
        .iter()
        .position(|line| line.contains("Total:"))
        .expect("total delimiter");
    let above_total = texts
        .get(total_index.saturating_sub(1))
        .expect("row above total");
    let provider_above_total = above_total.chars().take(54).collect::<String>();

    assert!(
        provider_above_total.trim().is_empty(),
        "pixel mode keeps the spacer above Total:\n{}",
        texts.join("\n")
    );
}

#[test]
fn render_provider_dashboard_balances_totals_beside_pet() {
    let theme = Theme::fixed(false);
    let providers = two_provider_panels();
    let pet = cell_pet(
        usize::from(
            crate::sidebar_pane::pets::dashboard_pet_size(
                crate::sidebar_pane::pets::PetRenderTier::Cell,
            )
            .rows,
        ),
        2,
        "all caught up",
    );
    let fleet = crate::SpendTally {
        week: crate::SpendWindow {
            usd: 44.20,
            tokens: 4_200_000,
            input: 3_100_000,
            output: 1_100_000,
            cache_read: 9_900_000,
            sessions: 44,
            ..Default::default()
        },
        month: crate::SpendWindow {
            usd: 101.99,
            tokens: 9_100_000,
            input: 6_100_000,
            output: 3_000_000,
            cache_read: 20_000_000,
            sessions: 101,
            ..Default::default()
        },
        year: crate::SpendWindow {
            usd: 101.99,
            tokens: 9_100_000,
            ..Default::default()
        },
        ..Default::default()
    };

    let dashboard = Dashboard::pets(&theme, &providers)
        .active("claude")
        .pet(&pet)
        .fleet(&fleet)
        .width(52);
    let texts = dashboard.texts();
    let rendered = texts.join("\n");

    assert!(!rendered.contains("Pets"), "{rendered}");
    assert_eq!(
        rendered.chars().filter(|ch| *ch == '▀').count(),
        18,
        "one height-matched pet grid is zipped onto the active block:\n{rendered}"
    );
    assert_eq!(
        texts
            .iter()
            .skip(2)
            .filter(|line| line.contains('▀'))
            .count(),
        9,
        "the pet body keeps its fixed art height:\n{rendered}"
    );
    let last_pet_body_row = texts
        .iter()
        .rposition(|line| line.contains('▀'))
        .expect("pet body row");
    assert_eq!(
        last_pet_body_row + 1,
        texts.len() - 1,
        "cell art leaves one trailing blank row below it:\n{rendered}"
    );
    assert!(
        !texts.last().expect("bottom row").contains('▀'),
        "bottom row is pet breathing room:\n{rendered}"
    );
    assert_eq!(
        dashboard
            .hits()
            .iter()
            .map(provider_tab_kind)
            .collect::<Vec<_>>(),
        vec!["claude", "codex"]
    );
    assert!(
        !rendered.contains("T:"),
        "pet dashboard starts from the main provider stats layout:\n{rendered}"
    );
    let sessions_index = texts
        .iter()
        .position(|line| line.contains('◎') && line.contains("12"))
        .expect("today sessions row");
    let stats = &texts[sessions_index];
    assert!(stats.contains(" ▐▛███▜▌"), "{stats}");
    assert!(stats.contains("◇ 498k"), "{stats}");
    assert!(stats.contains("$3.50"), "{stats}");
    assert!(rendered.contains("Total:"), "{rendered}");
    assert!(rendered.contains("W: ◎"), "{rendered}");
    assert!(rendered.contains("M: ◎"), "{rendered}");
    let total_index = texts
        .iter()
        .position(|line| line.contains("Total:"))
        .expect("total delimiter");
    let above_total = texts
        .get(total_index.saturating_sub(1))
        .expect("row above total");
    let provider_above_total = above_total.split('▀').next().unwrap_or(above_total).trim();
    assert!(
        provider_above_total.is_empty(),
        "normal layout has a blank provider row above Total:\n{rendered}"
    );
    let week_tokens = texts
        .iter()
        .find(|line| line.contains("W: ◎"))
        .expect("week token row");
    let week_pet_col = week_tokens.find('▀').expect("pet column on week row");
    assert!(
        week_tokens.trim_start().starts_with("W: ◎  44"),
        "history session group starts left:\n{rendered}"
    );
    assert!(
        week_tokens[..week_pet_col.saturating_sub(1)]
            .trim_end()
            .ends_with("9.9M"),
        "history token rows end at the pet gap:\n{rendered}"
    );
    let total_usd = texts
        .iter()
        .find(|line| line.contains("W: $"))
        .expect("total USD row");
    assert!(
        total_usd.contains('▀'),
        "bottom-aligned cell-art pet reaches the final total row:\n{rendered}"
    );
    let total_pet_col = total_usd.find('▀').expect("pet column on total USD row");
    let provider_usd = total_usd[..total_pet_col.saturating_sub(1)].trim_end();
    assert!(
        provider_usd.trim_start().starts_with("W: $44.20"),
        "week USD starts left:\n{rendered}"
    );
    assert!(
        provider_usd.ends_with("M: $101.99"),
        "month USD is pinned right:\n{rendered}"
    );
    assert!(
        !total_usd.contains('·'),
        "normal total USD row uses spacing, not a dot:\n{rendered}"
    );
    let header = texts
        .get(sessions_index.saturating_sub(1))
        .expect("provider header");
    assert!(
        !header.contains("▐▛███▜▌"),
        "normal layout starts art one row below the header:\n{rendered}"
    );
    let spend = stats.find("$3.50").expect("headline spend");
    let pet_col = stats.find('▀').expect("pet column");
    assert!(spend < pet_col, "$ stays left of the pet column: {stats}");
}

/// Regressions (`fix(sidebar): align pet provider dashboard rows`, `fix(pets):
/// widen captions and move config to theme`): the caption is right-aligned with
/// exactly three trailing cells, and a long one runs the whole dashboard row
/// rather than being clipped to the pet column.
#[test]
fn pet_caption_is_right_aligned_with_three_trailing_cells() {
    let theme = Theme::fixed(false);
    let providers = two_provider_panels();
    for (text, ends_with) in [
        ("ready", "    ready   "),
        ("rough patch - take a look", "take a look   "),
    ] {
        let pet = cell_pet(3, 12, text);
        let texts = Dashboard::pets(&theme, &providers)
            .active("claude")
            .pet(&pet)
            .width(66)
            .texts();
        let caption = texts.get(1).expect("caption line");

        assert!(
            caption.contains(text),
            "caption is not clipped:\n{caption:?}"
        );
        assert!(
            caption.ends_with(ends_with),
            "caption is right-aligned with three trailing cells:\n{caption:?}"
        );
    }
}

#[test]
fn render_provider_dashboard_without_pet_uses_main_stats_body() {
    let theme = Theme::fixed(false);
    let mut providers = two_provider_panels();
    providers[0].plan = Some(crate::store::snapshot::ProviderPlan {
        tier: "max".to_owned(),
        name: Some("Max Enterprise".to_owned()),
    });
    let rendered = Dashboard::tabbed(&theme, &providers)
        .active("claude")
        .width(52)
        .text();

    let stats = rendered
        .lines()
        .find(|line| line.contains('◎') && line.contains("$3.50"))
        .expect("headline stats row");
    assert!(stats.contains("◇ 498k"), "{stats}");
    assert!(stats.contains("$3.50"), "{stats}");
    assert!(
        !rendered.contains("T:"),
        "no-pets dashboard keeps the main layout:\n{rendered}"
    );
}

#[test]
fn render_provider_dashboard_narrow_hides_io_tokens_and_version() {
    let theme = Theme::fixed(false);
    let mut providers = two_provider_panels();
    providers[0].plan = Some(crate::store::snapshot::ProviderPlan {
        tier: "max".to_owned(),
        name: Some("Max Enterprise".to_owned()),
    });
    let rendered = Dashboard::pets(&theme, &providers)
        .active("claude")
        .width(38)
        .text();

    assert!(
        !rendered.contains("v2.1.158"),
        "narrow header drops the version before truncating the plan:\n{rendered}"
    );
    assert!(rendered.contains("Claude Max Enterprise"), "{rendered}");
    assert!(
        !rendered.contains('↘') && !rendered.contains('↗'),
        "narrow token stats hide input/output splits:\n{rendered}"
    );
    assert!(rendered.contains("◇ 498k"), "{rendered}");
    assert!(rendered.contains("◌ 68k"), "{rendered}");
    assert!(rendered.contains("$3.50"), "{rendered}");
}

#[test]
fn render_scroll_keeps_gap_above_provider_dashboard() {
    let mut snapshot = overflowing_fleet();
    snapshot.providers = two_provider_panels();
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Always;
    let theme = Theme::for_sidebar(&snapshot.theme);
    let ui = ViewState {
        selected_index: Some(0),
        scroll_offset: 6,
        viewport: ViewportRequest {
            offset_authoritative: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let pane_ui = UiState::default();
    let frame = compose_lines(&snapshot, None, &ui, &pane_ui, &theme, 54, 23);
    let lines = line_texts(&frame.lines);
    let rendered = lines.join("\n");
    let rail = lines
        .iter()
        .position(|line| line.contains("Claude") && line.contains("Codex"))
        .expect("the tab rail renders");

    assert!(
        lines[rail - 1].trim().is_empty(),
        "a fixed blank separates scrolled cards from the dashboard:\n{rendered}"
    );
    assert!(
        !lines[rail - 2].trim().is_empty(),
        "the separator is not body padding; cards reach it while overflowing:\n{rendered}"
    );
    let provider_hits = frame
        .interactions
        .regions()
        .iter()
        .filter(|hit| matches!(hit.target, HitTarget::ProviderTab(_)))
        .collect::<Vec<_>>();
    assert!(
        !provider_hits.is_empty() && provider_hits.iter().all(|hit| hit.rows.start == rail),
        "dashboard tab hits stay on the rail row after the separator ({} hits):\n{rendered}",
        provider_hits.len()
    );
}
/// In `auto` mode, two providers stay stacked: both account blocks paint at
/// once, separated by a blank row, with no tab rail or tab hit surface.
#[test]
fn render_provider_dashboard_auto_stacks_two_provider_blocks() {
    let mut snapshot = tabbed_provider_snapshot();
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Auto;
    let rendered = snapshot_to_screen(&snapshot, 54, 40);

    assert!(
        !rendered.contains("─ Claude ─") && !rendered.contains("─ Codex ─"),
        "stacked mode paints no tab rail:\n{rendered}"
    );
    assert!(
        rendered.contains("Claude v2.1.158 · Claude Max"),
        "{rendered}"
    );
    assert!(
        rendered.contains("Codex v0.135.0 · ChatGPT Pro 200"),
        "{rendered}"
    );
    assert!(rendered.contains("5h"), "stacked 5h label:\n{rendered}");
    assert!(rendered.contains("7d"), "stacked 7d label:\n{rendered}");
    assert!(
        rendered.contains('∞'),
        "codex block paints too:\n{rendered}"
    );
    let lines: Vec<&str> = rendered.lines().collect();
    let codex_header = lines
        .iter()
        .position(|line| line.contains("Codex v0.135.0"))
        .expect("codex header");
    assert!(
        lines[codex_header - 1].trim().is_empty(),
        "a blank row separates stacked provider blocks:\n{rendered}"
    );
}
/// A dashboard with a single account keeps its block bare — no tab rail, a
/// plain hairline: there is nothing to switch to, so the header line alone
/// names the provider (the one place the de-named tabbed header never applies).
#[test]
fn render_single_provider_dashboard_has_no_tab_rail() {
    let mut snapshot = tabbed_provider_snapshot();
    snapshot.providers = vec![provider_panel(
        "claude",
        "Claude",
        173,
        true,
        true,
        Some((25, 40)),
    )];
    let rendered = snapshot_to_screen(&snapshot, 54, 34);
    assert!(
        !rendered.contains('┤') && !rendered.contains('├'),
        "one account, plain rule, no rail:\n{rendered}"
    );
    assert!(
        rendered.contains("Claude v2.1.158 · Claude Max"),
        "{rendered}"
    );
}

#[test]
fn render_provider_dashboard_shows_version_placeholder_when_unknown() {
    let mut snapshot = tabbed_provider_snapshot();
    snapshot.providers[0].version = None;
    snapshot.providers[0].plan = None;
    let rendered = snapshot_to_screen(&snapshot, 54, 34);

    assert!(
        rendered.contains("v?"),
        "the tabbed active header carries a version placeholder:\n{rendered}"
    );
    assert!(
        !rendered.contains("Claude Max ·"),
        "unknown plan stays absent:\n{rendered}"
    );

    let mut snapshot = snapshot_with(Vec::new());
    snapshot.providers = vec![provider_panel(
        "claude",
        "Claude",
        173,
        true,
        false,
        Some((25, 40)),
    )];
    snapshot.providers[0].version = None;
    snapshot.providers[0].plan = None;
    let rendered = snapshot_to_screen(&snapshot, 54, 34);

    assert!(
        rendered.contains("Claude v?"),
        "the untabbed header carries the version placeholder:\n{rendered}"
    );
    assert!(
        !rendered.contains("Claude Max"),
        "unknown plan stays absent:\n{rendered}"
    );
}

#[test]
fn equal_provider_panel_inputs_render_alike_across_kinds_including_plan_unsupported() {
    use crate::agents::{ProviderPanelValue, ValueState};
    let now = jiff::Timestamp::UNIX_EPOCH;

    let theme = Theme::fixed(false);
    let make_panel = |kind: &str, reported: bool, plan: Option<(&str, Option<&str>)>| {
        let mut panel = provider_panel(
            kind,
            "Provider",
            173,
            true,
            false,
            reported.then_some((25, 40)),
        );
        panel.art.clear();
        panel.art_tints.clear();
        if !reported {
            panel.version = None;
            panel.plan = None;
            panel.spending = None;
            panel.window_placeholders = vec!["5h".to_owned(), "7d".to_owned()];
        } else {
            panel.version = Some("2.0.0".to_owned());
            panel.plan = plan.map(|(tier, name)| crate::store::snapshot::ProviderPlan {
                tier: tier.to_owned(),
                name: name.map(ToOwned::to_owned),
            });
        }
        panel
    };

    let pending_claude = make_panel("claude", false, None);
    let pending_codex = make_panel("codex", false, None);
    let pending_opencode = make_panel("opencode", false, None);
    let pending_droid = make_panel("droid", false, None);
    for (label, left, right, left_plan_state, right_plan_state) in [
        (
            "claude vs codex pending",
            &pending_claude,
            &pending_codex,
            ValueState::Pending,
            ValueState::Pending,
        ),
        (
            "claude vs opencode pending",
            &pending_claude,
            &pending_opencode,
            ValueState::Pending,
            ValueState::Pending,
        ),
        (
            "codex vs opencode pending",
            &pending_codex,
            &pending_opencode,
            ValueState::Pending,
            ValueState::Pending,
        ),
        (
            "claude vs droid pending",
            &pending_claude,
            &pending_droid,
            ValueState::Pending,
            ValueState::Unsupported,
        ),
        (
            "codex vs droid pending",
            &pending_codex,
            &pending_droid,
            ValueState::Pending,
            ValueState::Unsupported,
        ),
    ] {
        assert_eq!(left.plan_label(), None, "{label} left");
        assert_eq!(right.plan_label(), None, "{label} right");
        assert_eq!(
            left.value_state(ProviderPanelValue::Plan, now),
            left_plan_state,
            "{label} left plan state"
        );
        assert_eq!(
            right.value_state(ProviderPanelValue::Plan, now),
            right_plan_state,
            "{label} right plan state"
        );
        assert_eq!(
            Dashboard::stacked(&theme, std::slice::from_ref(left)).texts(),
            Dashboard::stacked(&theme, std::slice::from_ref(right)).texts(),
            "{label}"
        );
    }

    let reported_claude = make_panel("claude", true, Some(("max", None)));
    let reported_opencode_claude = make_panel("opencode", true, Some(("max", Some("Claude Max"))));
    let reported_droid_claude = make_panel("droid", true, Some(("max", Some("Claude Max"))));
    let reported_codex = make_panel("codex", true, Some(("pro", None)));
    let reported_opencode_codex =
        make_panel("opencode", true, Some(("pro", Some("ChatGPT Pro 200"))));
    let reported_droid_codex = make_panel("droid", true, Some(("pro", Some("ChatGPT Pro 200"))));
    for (label, left, right, expected_label) in [
        (
            "claude vs opencode reported",
            &reported_claude,
            &reported_opencode_claude,
            "Claude Max",
        ),
        (
            "claude vs droid reported",
            &reported_claude,
            &reported_droid_claude,
            "Claude Max",
        ),
        (
            "codex vs opencode reported",
            &reported_codex,
            &reported_opencode_codex,
            "ChatGPT Pro 200",
        ),
        (
            "codex vs droid reported",
            &reported_codex,
            &reported_droid_codex,
            "ChatGPT Pro 200",
        ),
    ] {
        assert_eq!(
            left.plan_label().as_deref(),
            Some(expected_label),
            "{label} left"
        );
        assert_eq!(
            right.plan_label().as_deref(),
            Some(expected_label),
            "{label} right"
        );
        assert_eq!(
            left.value_state(ProviderPanelValue::Plan, now),
            ValueState::Reported,
            "{label} left state"
        );
        assert_eq!(
            right.value_state(ProviderPanelValue::Plan, now),
            ValueState::Reported,
            "{label} right state"
        );
        assert_eq!(
            Dashboard::stacked(&theme, std::slice::from_ref(left)).texts(),
            Dashboard::stacked(&theme, std::slice::from_ref(right)).texts(),
            "{label}"
        );
    }
}
