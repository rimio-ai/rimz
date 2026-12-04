use super::*;
use crate::sidebar_pane::render::labels::mana_style;
use crate::sidebar_pane::render::layout::text_width;
use crate::sidebar_pane::render::theme::Component;

fn amount_window(mins: u32, used: u64, limit: u64) -> RateLimitWindow {
    serde_json::from_value(serde_json::json!({
        "duration_mins": mins,
        "used_percentage": crate::agents::context::WindowAmount { used, limit }.used_percentage(),
        "amount": {"used": used, "limit": limit},
        "resets_at": fixed_now() + Duration::from_secs(3_600)
    }))
    .unwrap()
}

fn budget_track(row: &Line<'_>) -> String {
    row.to_string()
        .chars()
        .filter(|ch| matches!(ch, '▰' | '▱' | '╱' | '╎'))
        .collect()
}

#[test]
fn ceiling_ticks_compare_amounts_against_the_shown_remainder() {
    let theme = Theme::fixed(false);
    let short = amount_window(300, 20, 100);
    let long = amount_window(10_080, 150, 200);
    let mut cases = vec![(short.clone(), vec![long.clone()], Some(50))];
    cases.push((short.clone(), vec![amount_window(10_080, 120, 200)], None));
    cases.push((short.clone(), vec![amount_window(10_080, 119, 200)], None));
    cases.push((
        short.clone(),
        vec![long.clone(), amount_window(43_200, 290, 300)],
        Some(10),
    ));
    cases.push((
        amount_window(300, 20, 1000),
        vec![amount_window(10_080, 999, 1000)],
        Some(1),
    ));
    let mut not_started = amount_window(300, 1, 100);
    not_started.resets_at = Some(fixed_now() + Duration::from_secs(300 * 60));
    cases.push((not_started, vec![amount_window(10_080, 1, 100)], Some(99)));
    for target in ["short", "long"] {
        for field in ["amount", "used_percentage", "lifted"] {
            let mut short = serde_json::to_value(&short).unwrap();
            let mut long = serde_json::to_value(&long).unwrap();
            let value = if target == "short" {
                &mut short
            } else {
                &mut long
            };
            if field == "lifted" {
                value[field] = true.into();
            } else {
                value.as_object_mut().unwrap().remove(field);
            }
            cases.push((
                serde_json::from_value(short).unwrap(),
                vec![serde_json::from_value(long).unwrap()],
                None,
            ));
        }
    }
    cases.push((short.clone(), vec![amount_window(10_080, 200, 200)], None));
    cases.push((amount_window(300, 100, 100), vec![long.clone()], None));
    let mut scoped = long.clone();
    scoped.scope = Some(crate::agents::RateLimitWindowScope {
        id: "model".to_owned(),
        label: "m".to_owned(),
    });
    cases.push((short.clone(), vec![scoped], None));
    let expected: Vec<_> = cases
        .iter()
        .map(|(_, _, expected)| expected.map(|pct| mana_style(&theme, pct, &Default::default())))
        .collect();
    let actual: Vec<_> = cases
        .into_iter()
        .map(|(short, mut longer, _)| {
            let mut panel = provider_panel("qwen", "Qwen", 1, true, false, None);
            panel.windows = vec![short];
            panel.windows.append(&mut longer);
            let rows = metered_bar_rows(&theme, &panel);
            let ticks: Vec<_> = rows[0]
                .spans
                .iter()
                .filter(|span| span.content == "╎")
                .collect();
            assert!(ticks.len() <= 1);
            ticks.first().map(|tick| tick.style)
        })
        .collect();
    assert_eq!(actual, expected);
    let mut panel = provider_panel("qwen", "Qwen", 1, true, false, None);
    panel.windows = vec![
        amount_window(300, 20, 1000),
        amount_window(10_080, 999, 1000),
    ];
    assert_eq!(
        budget_track(&metered_bar_rows(&theme, &panel)[0])
            .chars()
            .position(|ch| ch == '╎'),
        Some(1)
    );
}

#[test]
fn amount_windows_use_the_two_shortest_rows_until_the_month_is_spent() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("qwen", "Qwen", 1, true, false, None);
    panel.windows = vec![
        amount_window(300, 20, 100),
        amount_window(10_080, 150, 200),
        amount_window(43_200, 290, 300),
    ];
    let normal = metered_bar_rows(&theme, &panel);
    let labels: Vec<_> = normal
        .iter()
        .map(|row| row.spans[0].content.trim())
        .collect();
    assert_eq!(labels, ["5h", "7d"]);
    assert_eq!(budget_track(&normal[0]).matches('╎').count(), 1);
    assert_eq!(budget_track(&normal[1]).matches('╎').count(), 1);
    let mut percentage_only = panel.clone();
    percentage_only.windows = panel
        .windows
        .iter()
        .map(|window| {
            let mut wire = serde_json::to_value(window).unwrap();
            wire.as_object_mut().unwrap().remove("amount");
            serde_json::from_value(wire).unwrap()
        })
        .collect();
    assert!(
        metered_bar_rows(&theme, &percentage_only)
            .iter()
            .all(|row| !row.to_string().contains('╎'))
    );
    panel.windows[2] = amount_window(43_200, 300, 300);
    let spent = metered_bar_rows(&theme, &panel);
    assert_eq!(spent.len(), 1, "the spent month hides the 5h and 7d");
    assert_eq!(spent[0].spans[0].content.trim(), "mo");
    assert!(bar_row_facts(&spent[0]).2);
    assert!(
        spent
            .iter()
            .all(|row| !budget_track(row).contains(['▰', '╎', '╱']))
    );
}

#[test]
fn ceilings_use_absolute_remainders_and_wide_integer_comparisons() {
    let theme = Theme::fixed(false);
    let cases = [
        vec![
            amount_window(300, 20, 100),
            amount_window(10_080, 150, 200),
            amount_window(43_200, 940, 1000),
        ],
        vec![
            amount_window(300, 0, u64::MAX),
            amount_window(10_080, u64::MAX - 1, u64::MAX),
        ],
    ];
    let actual: Vec<_> = cases
        .into_iter()
        .map(|windows| {
            let mut panel = provider_panel("qwen", "Qwen", 1, true, false, None);
            panel.windows = windows;
            let track = budget_track(&metered_bar_rows(&theme, &panel)[0]);
            assert!(track.matches('╎').count() <= 1);
            track.chars().position(|ch| ch == '╎')
        })
        .collect();
    assert_eq!(actual, [Some(9), Some(1)]);
}

#[test]
fn a_ceiling_wins_a_cell_collision_with_a_tighter_model_sub_cap() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("qwen", "Qwen", 1, true, false, None);
    let short = amount_window(300, 20, 100);
    let mut sub = short.clone();
    sub.scope = Some(crate::agents::RateLimitWindowScope {
        id: "model".to_owned(),
        label: "m".to_owned(),
    });
    sub.used_percentage = Some(91);
    panel.windows = vec![short, amount_window(10_080, 190, 200), sub];
    let rows = metered_bar_rows(&theme, &panel);
    let track = budget_track(&rows[0]);
    assert_eq!(
        (track.matches('╎').count(), track.matches('╱').count()),
        (1, 0)
    );
    assert_eq!(
        rows[0]
            .spans
            .iter()
            .find(|span| span.content == "╎")
            .unwrap()
            .style,
        mana_style(&theme, 10, &Default::default())
    );
}

#[test]
fn gateway_spend_limit_draws_last_in_exhausted_tone() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("claude", "Claude", 173, true, false, Some((25, 70)));
    panel.windows.push(RateLimitWindow {
        scope: Some(crate::agents::RateLimitWindowScope {
            id: "spend".to_owned(),
            label: "$".to_owned(),
        }),
        used_percentage: Some(100),
        resets_at: Some(fixed_now() + Duration::from_secs(3_600)),
        ..Default::default()
    });
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 3);
    for (row, label) in rows.iter().zip(["5h", "7d", "$"]) {
        assert!(row.spans.iter().any(|span| span.content.trim() == label));
    }
    let (label, bar, reset) = bar_row_facts(&rows[2]);
    assert_eq!(label, mana_style(&theme, 0, &Default::default()).fg);
    assert_eq!(bar, label);
    assert!(reset);
    assert_eq!(reset_marker_style(&rows[2]), Some(theme.body()));
    let text: String = rows[2]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    assert!(text.contains('▱'));
    assert!(!text.contains('▰'));
}

#[test]
fn lapsed_provider_replaces_plan_and_bars_with_one_alarm_row() {
    let theme = Theme::fixed(true);
    let panel = provider_panel("claude", "Claude · work", 173, true, true, Some((25, 40)));
    let mut value = serde_json::to_value(panel).unwrap();
    value["entitlement"] = serde_json::json!({"lapsed":{"since_ms":1_700_000_000_000_u64}});
    value["plan"] = serde_json::Value::Null;
    let panel: crate::store::snapshot::SidebarProviderPanel =
        serde_json::from_value(value).unwrap();
    for width in [24, 60, 100] {
        let mut unmetered = panel.clone();
        unmetered.metered = false;
        for panel in [&panel, &unmetered] {
            let lines = Dashboard::stacked(&theme, std::slice::from_ref(panel))
                .width(width)
                .lines();
            let rows: Vec<_> = lines
                .iter()
                .filter(|line| {
                    line.spans
                        .iter()
                        .any(|span| span.content.contains("plan lapsed"))
                })
                .collect();
            assert_eq!(rows.len(), 1);
            assert!(
                rows[0]
                    .spans
                    .iter()
                    .filter(|span| span.content.contains("plan lapsed"))
                    .all(|span| span.style == theme.alarm(Modifier::BOLD))
            );
            assert!(crate::sidebar_pane::render::layout::spans_width(&rows[0].spans) <= width);
        }
    }
    let lines = Dashboard::stacked(&theme, &[panel]).width(100).lines();
    let plain: Vec<String> = lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        })
        .collect();
    let lapse = plain
        .iter()
        .position(|line| line.contains("plan lapsed"))
        .expect("lapse row replaces bars");
    assert!(plain[lapse].contains("no Claude access · since "));
    assert_eq!(
        plain
            .iter()
            .filter(|line| line.contains("plan lapsed"))
            .count(),
        1
    );
    assert!(!plain.iter().any(|line| line.contains("Max")
        || line.contains('▰')
        || line.contains('▱')
        || line.contains('▒')));
    assert!(
        lines[lapse]
            .spans
            .iter()
            .any(|span| span.content.contains("plan lapsed")
                && span.style == theme.alarm(Modifier::BOLD))
    );
    let first_seen = crate::utils::time::format_local_timestamp(
        Timestamp::from_millisecond(1_700_000_000_000).unwrap(),
    );
    assert!(plain[lapse].contains(&first_seen));
    assert_snapshot(
        "provider_lapsed",
        plain.join("\n").replace(&first_seen, "<first seen>"),
    );
}

/// Every provider bar — `5h`, `7d` across blocks, and the API spend row —
/// shares one front (bar-start) column and one end (bar-end) column, so the
/// whole dashboard reads as one aligned grid. The structural payoff of the
/// shared bar grammar, now that the budgets live in the panel.
#[test]
fn provider_bars_share_one_front_and_end_column() {
    let theme = Theme::fixed(true);
    let panels = vec![
        provider_panel("claude", "Claude", 173, true, true, Some((25, 40))),
        provider_panel("codex", "Codex", 33, true, false, Some((55, 8))),
        provider_panel("pi", "Pi", 28, false, false, None),
    ];
    // Rendered narrow so the art column is dropped and the bar lines carry no
    // stray block glyphs from the emblem — the bar grid is what we measure.
    // The tabbed dashboard paints one panel at a time, so each panel renders
    // as its own active tab and the grid is asserted across those frames.
    let lines: Vec<String> = panels
        .iter()
        .flat_map(|panel| {
            Dashboard::tabbed(&theme, &panels)
                .active(panel.kind.as_str())
                .width(30)
                .lines()
        })
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .filter(|line| line.contains('▰') || line.contains('▱') || line.contains('▒'))
        .collect();
    assert!(
        lines.len() >= 5,
        "two metered providers + one api row: {lines:?}"
    );
    // Bar start: the first bar cell (tick or shade), by char column.
    let start = |line: &str| {
        line.chars()
            .position(|c| matches!(c, '▰' | '▱' | '▒'))
            .unwrap()
    };
    let starts: Vec<usize> = lines.iter().map(|line| start(line)).collect();
    assert!(
        starts.iter().all(|&s| s == starts[0]),
        "provider bars share a front column: {starts:?}"
    );
    // Bar end: the last bar cell column.
    let end = |line: &str| {
        line.char_indices()
            .filter(|(_, c)| matches!(c, '▰' | '▱' | '▒'))
            .count()
            + start(line)
    };
    let ends: Vec<usize> = lines.iter().map(|line| end(line)).collect();
    assert!(
        ends.iter().all(|&e| e == ends[0]),
        "provider bars share an end column: {ends:?}"
    );
}

#[test]
fn provider_money_values_share_the_header_end_column() {
    let theme = Theme::fixed(true);
    let mut extra = provider_panel("claude", "Claude", 173, true, false, Some((100, 40)));
    extra.extra_credits = Some(crate::agents::ExtraCredits::known(
        Some(7.0),
        None,
        Some(50.0),
    ));
    let mut api = provider_panel("pi", "Pi", 28, false, false, None);
    api.extra_credits = Some(crate::agents::ExtraCredits::known(
        Some(10.0),
        Some(40.0),
        Some(50.0),
    ));

    for (panel, bar_value) in [(extra, "$43"), (api, "$40")] {
        let lines = Dashboard::stacked(&theme, &[panel])
            .width(30)
            .lines()
            .into_iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        let header = lines
            .iter()
            .find(|line| line.contains("$3.50"))
            .expect("provider spend header");
        let bar = lines
            .iter()
            .find(|line| line.contains(bar_value))
            .expect("provider money bar");

        assert_eq!(
            text_width(header.trim_end()),
            text_width(bar.trim_end()),
            "{bar_value} should end under the header spend: {header:?} / {bar:?}"
        );
    }
}

#[test]
fn provider_bar_tones_labels_and_reset_countdowns() {
    let theme = Theme::fixed(false);
    let now = fixed_now();

    let panel = provider_panel("claude", "Claude", 173, true, false, Some((25, 70)));
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 2, "a metered panel draws a 5h and a 7d row");
    let (five_label, five_glyph, _) = bar_row_facts(&rows[0]);
    let (seven_label, seven_glyph, _) = bar_row_facts(&rows[1]);
    assert_eq!(five_label, five_glyph, "5h label mirrors its bar");
    assert_eq!(seven_label, seven_glyph, "7d label mirrors its bar");
    assert_ne!(five_label, seven_label);

    let mut panel = provider_panel("claude", "Claude", 173, true, false, None);
    panel.windows = vec![RateLimitWindow {
        used_percentage: Some(50),
        resets_at: Some(now + Duration::from_secs(4 * 3_600)),
        duration_mins: Some(5 * 60),
        ..Default::default()
    }];

    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1);
    let text = rows[0]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert!(
        text.contains("↻  4h00m"),
        "five-cell timers sit in the six-cell reset slot without a trailing gutter: {text:?}"
    );
    let (label_fg, glyph_fg, has_reset) = bar_row_facts(&rows[0]);
    assert!(has_reset, "started windows keep their reset countdown");
    assert_eq!(
        label_fg,
        Some(theme.heat_tone(1.0 / 3.0)),
        "50% remaining sits on the yellow zone, where the draining bar reaches warn"
    );
    assert_eq!(glyph_fg, label_fg, "the label still mirrors the bar");
    assert_eq!(
        reset_marker_fg(&rows[0]),
        theme.alarm(Modifier::empty()).fg,
        "2.5x pace colors only the reset marker"
    );
    assert_eq!(
        reset_time_style(&rows[0]),
        Some(theme.body()),
        "the reset time stays neutral"
    );

    let mut panel = provider_panel("claude", "Claude", 173, true, false, None);
    panel.windows = vec![RateLimitWindow {
        used_percentage: Some(50),
        resets_at: Some(now + Duration::from_secs(4 * 3_600)),
        duration_mins: Some(5 * 60),
        ..Default::default()
    }];

    let plain = Theme::fixed(true);
    let rows = metered_bar_rows(&plain, &panel);
    assert_eq!(rows.len(), 1);
    assert_eq!(reset_marker_style(&rows[0]), Some(plain.body()));
    assert_eq!(reset_time_style(&rows[0]), Some(plain.body()));

    let mut panel = provider_panel("claude", "Claude", 173, true, false, None);
    panel.windows = vec![
        RateLimitWindow {
            used_percentage: Some(0),
            resets_at: Some(now + Duration::from_secs(4 * 3_600)),
            duration_mins: Some(5 * 60),
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(50),
            resets_at: Some(now + Duration::from_secs(6 * 86_400)),
            duration_mins: Some(7 * 24 * 60),
            ..Default::default()
        },
    ];

    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 2);
    assert_eq!(
        reset_marker_style(&rows[0]),
        Some(theme.body()),
        "unused started 5h window keeps the marker soft like its countdown"
    );
    assert_eq!(
        reset_marker_fg(&rows[1]),
        theme.alarm(Modifier::empty()).fg,
        "half the 7d budget after one day burns at 3.5x pace"
    );

    let mut panel = provider_panel("claude", "Claude", 173, true, false, None);
    panel.windows = vec![RateLimitWindow {
        used_percentage: Some(50),
        resets_at: Some(now + Duration::from_secs(4 * 3_600)),
        duration_mins: None,
        ..Default::default()
    }];

    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1);
    assert_eq!(reset_marker_fg(&rows[0]), theme.body().fg);
    assert_eq!(reset_time_style(&rows[0]), Some(theme.body()));

    let mut panel = provider_panel("claude", "Claude", 173, true, false, None);
    panel.extra_credits = Some(crate::agents::ExtraCredits::Disabled);
    panel.windows = vec![RateLimitWindow {
        used_percentage: Some(100),
        resets_at: Some(now + Duration::from_secs(150 * 60)),
        duration_mins: Some(5 * 60),
        ..Default::default()
    }];

    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1);
    let (label_fg, _, has_reset) = bar_row_facts(&rows[0]);
    assert!(has_reset, "the spent window keeps its own countdown");
    assert_eq!(label_fg, theme.alarm(Modifier::empty()).fg);
    assert_eq!(
        reset_marker_fg(&rows[0]),
        theme.alarm(Modifier::empty()).fg,
        "spent exactly halfway through the window burns 2x — the red pace stop"
    );
    assert_eq!(reset_time_style(&rows[0]), Some(theme.body()));
}

#[test]
fn lifted_window_yields_to_a_live_window_and_remains_full_when_alone() {
    let theme = Theme::fixed(false);
    let now = fixed_now();
    let mut panel = provider_panel("codex", "Codex", 33, true, false, None);
    panel.windows = vec![
        RateLimitWindow {
            duration_mins: Some(5 * 60),
            lifted: true,
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(30),
            resets_at: Some(now + Duration::from_secs(6 * 86_400)),
            duration_mins: Some(7 * 24 * 60),
            ..Default::default()
        },
    ];

    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1, "only the enforced weekly window remains");
    let weekly = rows[0].to_string();
    assert!(weekly.starts_with("7d "), "{weekly}");
    assert!(!weekly.contains('∞'), "the weekly window stays metered");
    assert_eq!(weekly.chars().position(|ch| ch == '↻'), Some(22));

    panel.windows.pop();
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1);
    let unlimited = rows[0].to_string();
    assert!(unlimited.starts_with("5h "), "{unlimited}");
    assert_eq!(unlimited.chars().filter(|ch| *ch == '▰').count(), 17);
    assert_eq!(unlimited.chars().position(|ch| ch == '∞'), Some(22));
    assert_eq!(
        bar_row_facts(&rows[0]).0,
        mana_style(&theme, 100, &Default::default()).fg,
        "the lifted label uses the full-mana tone"
    );
}

#[test]
fn lifted_window_infinity_stays_unicode_and_neutral_with_nerd_font() {
    let theme = Theme::fixed_for_theme(
        false,
        &crate::config::ThemeConfig {
            glyphs: crate::config::ThemeGlyphsConfig {
                set: Some("nerd_font".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let mut panel = provider_panel("codex", "Codex", 33, true, false, None);
    panel.windows = vec![RateLimitWindow {
        duration_mins: Some(5 * 60),
        lifted: true,
        ..Default::default()
    }];

    let rows = metered_bar_rows(&theme, &panel);
    let infinity = rows[0]
        .spans
        .iter()
        .find(|span| span.content == "∞")
        .expect("lifted window uses the Unicode infinity");
    assert_eq!(infinity.style, theme.body());
    assert_eq!(theme.glyph(GlyphRole::MeterUnlimited), "∞");
    assert_ne!(theme.glyph(GlyphRole::ChromeInfinity), "∞");
}

#[test]
fn spent_window_replaces_a_hidden_lifted_window_and_leads_available_extra() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("codex", "Codex", 33, true, false, None);
    panel.windows = vec![
        RateLimitWindow {
            duration_mins: Some(5 * 60),
            lifted: true,
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(100),
            duration_mins: Some(7 * 24 * 60),
            ..Default::default()
        },
    ];

    for (credits, expected_rows) in [
        (crate::agents::ExtraCredits::Disabled, 1),
        (
            crate::agents::ExtraCredits::known(None, Some(10.0), Some(20.0)),
            2,
        ),
        (crate::agents::ExtraCredits::Unlimited, 2),
    ] {
        panel.extra_credits = Some(credits);
        let rows = metered_bar_rows(&theme, &panel);
        assert_eq!(rows.len(), expected_rows);
        let spent = rows[0].to_string();
        assert!(spent.starts_with("7d "), "{spent}");
        assert!(!spent.contains('∞') && !spent.contains('▰'), "{spent}");
        let (label, track, has_reset) = bar_row_facts(&rows[0]);
        assert_eq!(label, theme.alarm(Modifier::empty()).fg);
        assert_eq!(track, label);
        assert!(!has_reset);
        if expected_rows == 2 {
            assert!(rows[1].to_string().starts_with("ex "));
            assert_eq!(
                rows[1].to_string().contains('∞'),
                panel.extra_credits == Some(crate::agents::ExtraCredits::Unlimited)
            );
        }
    }
}

#[test]
fn provider_reset_marker_greens_only_mature_underspend() {
    let theme = Theme::fixed(false);
    let now = fixed_now();
    let mut panel = provider_panel("claude", "Claude", 173, true, false, None);
    panel.windows = vec![
        RateLimitWindow {
            used_percentage: Some(10),
            resets_at: Some(now + Duration::from_secs(3 * 3_600)),
            duration_mins: Some(5 * 60),
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(10),
            resets_at: Some(now + Duration::from_secs(4 * 3_600)),
            duration_mins: Some(5 * 60),
            ..Default::default()
        },
    ];

    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 2);
    let (label_fg, glyph_fg, has_reset) = bar_row_facts(&rows[0]);
    assert!(has_reset);
    assert_eq!(label_fg, mana_style(&theme, 90, &Default::default()).fg);
    assert_eq!(
        glyph_fg, label_fg,
        "the bar keeps its remaining-budget tone"
    );
    assert_eq!(
        reset_marker_fg(&rows[0]),
        Some(theme.calm_tone(1.0)),
        "0.25x pace after two hours reaches full green"
    );
    assert_eq!(reset_time_style(&rows[0]), Some(theme.body()));
    assert_eq!(
        reset_marker_style(&rows[1]),
        Some(theme.body()),
        "0.5x pace after one hour stays soft before the elapsed-share gate"
    );
    assert_eq!(reset_time_style(&rows[1]), Some(theme.body()));
}

#[test]
fn provider_bar_selection_puts_the_binding_window_before_extra_usage() {
    let theme = Theme::fixed(false);
    let labels = |panel: &crate::store::snapshot::SidebarProviderPanel| -> Vec<String> {
        metered_bar_rows(&theme, panel)
            .into_iter()
            .map(|line| {
                line.spans
                    .first()
                    .expect("label span")
                    .content
                    .trim()
                    .to_owned()
            })
            .collect()
    };

    let mut panel = provider_panel("claude", "Claude", 173, true, false, Some((25, 40)));
    assert_eq!(labels(&panel), vec!["5h", "7d"]);

    panel.windows[0].used_percentage = Some(100);
    panel.extra_credits = Some(crate::agents::ExtraCredits::known(
        Some(7.0),
        None,
        Some(50.0),
    ));
    assert_eq!(labels(&panel), vec!["5h", "ex"]);
    let row_text = metered_bar_rows(&theme, &panel)[1]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert!(row_text.contains("$43"), "{row_text:?}");
    assert!(!row_text.contains("$7"), "{row_text:?}");

    panel.extra_credits = Some(crate::agents::ExtraCredits::Disabled);
    assert_eq!(
        labels(&panel),
        vec!["5h", "7d"],
        "disabled extra usage falls back to the included-window pair"
    );

    panel.windows[0].used_percentage = Some(5);
    panel.windows[1].used_percentage = Some(100);
    panel.extra_credits = None;
    assert_eq!(
        labels(&panel),
        vec!["7d"],
        "unknown extra credits leave the spent 7d alone"
    );
    panel.extra_credits = Some(crate::agents::ExtraCredits::known(
        Some(7.0),
        None,
        Some(50.0),
    ));
    assert_eq!(
        labels(&panel),
        vec!["7d", "ex"],
        "the binding window leads usable credit"
    );
    panel.extra_credits = Some(crate::agents::ExtraCredits::known(
        Some(50.0),
        None,
        Some(50.0),
    ));
    assert_eq!(
        labels(&panel),
        vec!["7d"],
        "exhausted extra credits leave the spent 7d alone"
    );

    panel.windows = vec![
        RateLimitWindow {
            used_percentage: Some(5),
            resets_at: None,
            duration_mins: Some(5 * 60),
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(100),
            resets_at: None,
            duration_mins: Some(7 * 24 * 60),
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(10),
            resets_at: None,
            duration_mins: Some(30 * 24 * 60),
            ..Default::default()
        },
    ];
    panel.extra_credits = None;
    assert_eq!(
        labels(&panel),
        vec!["7d"],
        "unknown extra credits leave the binding middle window alone"
    );
    panel.extra_credits = Some(crate::agents::ExtraCredits::known(
        Some(7.0),
        None,
        Some(50.0),
    ));
    assert_eq!(
        labels(&panel),
        vec!["7d", "ex"],
        "the binding middle window leads usable credit"
    );
    panel.extra_credits = Some(crate::agents::ExtraCredits::Disabled);
    assert_eq!(
        labels(&panel),
        vec!["7d"],
        "disabled extra usage leaves the binding spent window alone"
    );

    panel.windows = vec![
        RateLimitWindow {
            used_percentage: Some(100),
            resets_at: None,
            duration_mins: Some(5 * 60),
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(10),
            resets_at: None,
            duration_mins: Some(7 * 24 * 60),
            ..Default::default()
        },
    ];
    panel.extra_credits = None;
    assert_eq!(
        labels(&panel),
        vec!["5h", "7d"],
        "unknown extra credits keep the included-window pair"
    );
    panel.extra_credits = Some(crate::agents::ExtraCredits::known(
        Some(50.0),
        None,
        Some(50.0),
    ));
    assert_eq!(
        labels(&panel),
        vec!["5h", "7d"],
        "exhausted extra credits show 7d in place of a zero balance"
    );
    panel.extra_credits = Some(crate::agents::ExtraCredits::known(None, Some(0.0), None));
    assert_eq!(
        labels(&panel),
        vec!["5h", "7d"],
        "a zero uncapped balance shows 7d in place of ex"
    );
}

#[test]
fn unlimited_codex_credit_under_ceiling_follows_spent_window() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("codex", "Codex", 173, true, false, Some((40, 100)));
    panel.extra_credits =
        Some(crate::agents::ExtraCredits::Unlimited.with_limit_if_missing(Some(25.0)));
    let rows = metered_bar_rows(&theme, &panel);
    let labels: Vec<_> = rows.iter().map(|row| row.spans[0].content.trim()).collect();
    assert_eq!(labels, ["7d", "ex"]);
    assert!(rows[1].to_string().contains('∞'));
    assert!(rows[1].to_string().contains('▰'));
    assert!(!rows[1].to_string().contains('▱'));
}

#[test]
fn extra_usage_value_is_dollars_left_or_unlimited() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("claude", "Claude", 173, true, false, Some((100, 40)));

    for (used, limit, expected) in [
        (Some(45.0), Some(50.0), "$5"),
        (Some(12.0), None, "∞"),
        (None, None, "∞"),
    ] {
        panel.extra_credits = Some(crate::agents::ExtraCredits::known(used, None, limit));
        let rows = metered_bar_rows(&theme, &panel);
        let values = rows[1]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .filter(|value| value.starts_with('$') || *value == "∞")
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(values, vec![expected.to_owned()]);
        let text = rows[1].to_string();
        assert!(text.contains('▰'));
        assert_eq!(text.contains('▱'), limit.is_some());
    }
}

#[test]
fn model_sub_cap_marks_its_own_axis_only_on_its_parent_without_changing_rows() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("claude", "Claude", 173, true, false, Some((25, 37)));
    let text = |row: &Line<'_>| {
        row.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>()
    };
    let baseline = metered_bar_rows(&theme, &panel);
    let parent = panel.windows[1].clone();
    panel.windows.push(RateLimitWindow {
        scope: Some(crate::agents::RateLimitWindowScope {
            id: "model:fable".to_owned(),
            label: "Fable".to_owned(),
        }),
        used_percentage: Some(58),
        ..parent
    });
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], baseline[0]);
    assert_eq!(text(&rows[1]).replace('╱', "▰"), text(&baseline[1]));
    let bar = text(&rows[1])
        .chars()
        .filter(|ch| matches!(ch, '▰' | '▱' | '╱'))
        .collect::<String>();
    assert_eq!(bar, "▰▰▰▰▰▰▰╱▰▰▰▱▱▱▱▱▱");
    let tick = rows[1]
        .spans
        .iter()
        .find(|span| span.content == "╱")
        .unwrap();
    assert_eq!(tick.style, mana_style(&theme, 42, &Default::default()));
    assert_eq!(bar_row_facts(&rows[1]), bar_row_facts(&baseline[1]));

    panel.extra_credits = Some(crate::agents::ExtraCredits::known(
        None,
        Some(10.0),
        Some(10.0),
    ));
    panel.windows[2].used_percentage = Some(100);
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0], baseline[0],
        "a model cap cannot gate 5h or substitute ex"
    );
    assert!(text(&rows[1]).starts_with("7d  ╱"));
    assert_eq!(bar_row_facts(&rows[1]), bar_row_facts(&baseline[1]));
    assert_eq!(
        rows[1]
            .spans
            .iter()
            .find(|span| span.content == "╱")
            .unwrap()
            .style,
        mana_style(&theme, 0, &Default::default())
    );

    panel.windows[0].used_percentage = Some(100);
    let rows = metered_bar_rows(&theme, &panel);
    assert!(text(&rows[0]).starts_with("5h"));
    assert!(
        text(&rows[1]).starts_with("ex") && !text(&rows[1]).contains('╱'),
        "the hidden parent cannot lend its tick to extra usage"
    );

    let rows = metered_bar_rows(&Theme::fixed(true), &panel);
    assert!(!text(&rows[1]).contains('╱'));
    assert!(
        rows.iter()
            .flat_map(|row| &row.spans)
            .all(|span| span.style.fg.is_none())
    );

    panel.extra_credits = Some(crate::agents::ExtraCredits::Disabled);
    panel.windows[0].used_percentage = Some(25);
    panel.windows[1].used_percentage = Some(60);
    panel.windows[2].used_percentage = Some(0);
    let rows = metered_bar_rows(&theme, &panel);
    assert!(text(&rows[1]).contains("▱╱"), "a fresh cap ticks the track");
    panel.windows[2].used_percentage = None;
    assert!(
        !metered_bar_rows(&theme, &panel)
            .iter()
            .any(|row| text(row).contains('╱'))
    );
    panel.windows[1].used_percentage = Some(100);
    panel.windows[2].used_percentage = Some(100);
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1);
    assert!(!text(&rows[0]).contains('▰'));
    assert!(!text(&rows[0]).contains('╱'));

    panel.windows[2].duration_mins = panel.windows[0].duration_mins;
    panel.windows[2].used_percentage = Some(0);
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1);
    assert!(
        text(&rows[0]).starts_with("7d") && !text(&rows[0]).contains('╱'),
        "a gated parent gets no row to tick"
    );
    panel.windows.push(RateLimitWindow {
        scope: Some(crate::agents::RateLimitWindowScope {
            id: "build_minutes".to_owned(),
            label: "bld".to_owned(),
        }),
        used_percentage: Some(20),
        ..Default::default()
    });
    let rows = metered_bar_rows(&theme, &panel);
    assert!(
        text(&rows[0]).starts_with("5h") && !text(&rows[0]).contains('╱'),
        "beside a named quota a gated parent keeps its row and hides its tick"
    );
    panel.windows.pop();
    panel.windows[2].duration_mins = panel.windows[1].duration_mins;

    panel.windows[1].used_percentage = None;
    assert!(!text(&metered_bar_rows(&theme, &panel)[1]).contains('╱'));

    panel.windows.remove(1);
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(
        rows.len(),
        1,
        "a missing parent cannot promote Fable to a row"
    );
    assert_eq!(rows[0], baseline[0]);
}

#[test]
fn credit_balances_draw_full_or_spent_on_extra_and_api_rows() {
    let theme = Theme::fixed(false);
    for metered in [true, false] {
        for (left, expected, percentage) in [(2414.19, "$2,414", 100), (0.0, "$0", 0)] {
            let mut panel = provider_panel("codex", "Codex", 33, metered, false, Some((0, 100)));
            panel.windows[0].lifted = true;
            panel.extra_credits = Some(crate::agents::ExtraCredits::known(None, Some(left), None));
            let rows = metered_bar_rows(&theme, &panel);
            assert_eq!(rows.len(), if metered && left > 0.0 { 2 } else { 1 });
            if metered && left == 0.0 {
                let labels: Vec<_> = rows.iter().map(|row| row.spans[0].content.trim()).collect();
                assert_eq!(labels, ["7d"], "a spent balance yields to 7d");
                continue;
            }
            if metered {
                assert!(rows[0].to_string().starts_with("7d"));
            }
            let row = rows.last().unwrap();
            let text = row.to_string();
            assert!(text.starts_with(if metered { "ex" } else { "api" }));
            assert!(text.ends_with(expected));
            assert_eq!(text.contains('▰'), left > 0.0);
            assert_eq!(text.contains('▱'), left == 0.0);
            let (label, bar, _) = bar_row_facts(row);
            assert_eq!(
                label,
                mana_style(&theme, percentage, &Default::default()).fg
            );
            assert_eq!(bar, label);
        }
    }
}

#[test]
fn unknown_extra_credit_uses_disabled_rows_and_small_balances_keep_one_cell() {
    let theme = Theme::fixed(false);
    for usage in [(100, 40), (25, 100)] {
        let mut panel = provider_panel("claude", "Claude", 173, true, false, Some(usage));
        panel.extra_credits = Some(crate::agents::ExtraCredits::Disabled);
        let disabled = metered_bar_rows(&theme, &panel);
        for credits in [
            None,
            Some(crate::agents::ExtraCredits::known(None, None, Some(50.0))),
        ] {
            panel.extra_credits = credits;
            assert_eq!(metered_bar_rows(&theme, &panel), disabled);
        }
        panel.extra_credits = Some(crate::agents::ExtraCredits::known(
            None,
            Some(0.2),
            Some(50.0),
        ));
        let rows = metered_bar_rows(&theme, &panel);
        let extra = rows[1].to_string();
        assert!(extra.starts_with("ex"));
        assert!(extra.ends_with("$0.20"));
        assert_eq!(extra.matches('▰').count(), 1);
    }
}

#[test]
fn named_quotas_remain_independent_and_bypass_temporal_substitution() {
    let theme = Theme::fixed(false);
    let now = fixed_now();
    let scope = |id: &str, label: &str| crate::agents::RateLimitWindowScope {
        id: id.to_owned(),
        label: label.to_owned(),
    };
    let mut panel = provider_panel("plugin", "Plugin", 140, true, false, None);
    panel.extra_credits = Some(crate::agents::ExtraCredits::known(
        None,
        Some(10.0),
        Some(10.0),
    ));
    panel.windows = vec![
        RateLimitWindow {
            scope: Some(scope("build_minutes", "bld")),
            used_percentage: Some(100),
            resets_at: Some(now + Duration::from_secs(4 * 3_600)),
            ..Default::default()
        },
        RateLimitWindow {
            scope: Some(scope("deployments", "dep")),
            used_percentage: Some(20),
            resets_at: Some(now + Duration::from_secs(4 * 3_600)),
            ..Default::default()
        },
    ];

    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 2, "both provider-defined quotas stay visible");
    let texts = rows
        .iter()
        .map(|row| {
            row.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>();
    assert!(texts[0].trim_start().starts_with("bld"), "{:?}", texts);
    assert!(texts[1].trim_start().starts_with("dep"), "{:?}", texts);
    assert!(
        !texts[0].contains('▰'),
        "spent build quota has no fill: {:?}",
        texts
    );
    assert!(
        texts[1].contains('▰'),
        "spent build quota cannot paint deployments exhausted: {:?}",
        texts
    );
    assert!(texts.iter().all(|text| text.contains("↻  4h00m")));

    panel.windows[0].lifted = true;
    panel.windows[0].used_percentage = Some(0);
    panel.windows[0].resets_at = None;
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].to_string().starts_with("dep"));
    assert!(!rows[0].to_string().contains('∞'));
}

#[test]
fn copilot_credit_label_fills_the_shared_three_cell_slot() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("copilot", "Copilot", 140, true, false, None);
    panel.windows = vec![RateLimitWindow {
        scope: Some(crate::agents::RateLimitWindowScope {
            id: "chat".to_owned(),
            label: "cr".to_owned(),
        }),
        used_percentage: Some(20),
        ..Default::default()
    }];

    let rows = metered_bar_rows(&theme, &panel);
    let text = rows[0]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert!(
        text.starts_with("cr "),
        "literal three-cell label slot: {text:?}"
    );
}

#[test]
fn copilot_lifted_quotas_yield_only_to_an_enforced_quota() {
    let theme = Theme::fixed(false);
    let quota = |id: &str, label: &str| RateLimitWindow {
        scope: Some(crate::agents::RateLimitWindowScope {
            id: id.to_owned(),
            label: label.to_owned(),
        }),
        lifted: true,
        ..Default::default()
    };
    let mut panel = provider_panel("copilot", "Copilot", 33, true, false, None);
    panel.windows = vec![quota("chat", "cht")];
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1, "a single unlimited quota keeps its bar");
    assert!(rows[0].to_string().starts_with("cht"));
    assert!(rows[0].to_string().contains('∞'));

    panel.windows.push(quota("premium_interactions", "prm"));
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 2, "all-lifted quotas keep both bars");
    assert!(rows.iter().all(|row| row.to_string().contains('∞')));

    panel.windows[1].lifted = false;
    panel.windows[1].used_percentage = Some(40);
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1, "the enforced quota hides unlimited chat");
    assert!(rows[0].to_string().starts_with("prm"));
    assert!(!rows[0].to_string().contains('∞'));
}

#[test]
fn api_key_provider_shows_budget_left_or_unlimited_full_bar() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("codex", "Codex", 33, false, false, None);
    panel.extra_credits = Some(crate::agents::ExtraCredits::known(
        Some(12.0),
        None,
        Some(25.0),
    ));
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1);
    let text = rows[0]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert!(text.trim_start().starts_with("api"), "{text:?}");
    assert!(text.contains("$13"), "{text:?}");
    assert!(!text.contains("$12"), "{text:?}");
    assert!(!text.contains('/'), "{text:?}");
    assert!(
        text.contains('▰'),
        "known spend against a ceiling gets a filled remaining bar: {text:?}"
    );

    panel.extra_credits = Some(crate::agents::ExtraCredits::known(Some(12.0), None, None));
    let text = metered_bar_rows(&theme, &panel)[0]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert!(text.contains('∞'), "{text:?}");
    assert!(!text.contains('$'), "{text:?}");
    assert!(
        text.contains('▰') && !text.contains('▱'),
        "uncapped API usage paints a full unlimited bar: {text:?}"
    );
}

#[test]
fn api_month_budget_drains_and_names_a_parked_month_in_the_headline() {
    let theme = Theme::fixed(false);
    let mut panels = two_provider_panels();
    let panel = &mut panels[0];
    panel.metered = false;
    panel.extra_credits = Some(crate::agents::ExtraCredits::known(
        Some(6.0),
        None,
        Some(10.0),
    ));
    let rows = metered_bar_rows(&theme, panel);
    let text = rows[0].to_string();
    assert!(text.contains("$4"), "{text}");
    let track = budget_track(&rows[0]);
    assert!(track.contains('▰') && track.contains('▱'), "{text}");
    panel.extra_credits = Some(crate::agents::ExtraCredits::known(
        Some(9.0),
        None,
        Some(10.0),
    ));
    let rows = metered_bar_rows(&theme, panel);
    assert!(budget_track(&rows[0]).matches('▰').count() < track.matches('▰').count());
    panel.month_budget = Some(crate::store::snapshot::DailyBudgetView {
        cap_usd: 10.0,
        spend_usd: 10.25,
        parked: true,
    });
    let rendered = Dashboard::stacked(&theme, &panels[..1]).text();
    assert!(rendered.contains("$10.25 of $10/month"), "{rendered}");
}

#[test]
fn antigravity_metered_unknown_and_quota_rows_never_render_as_api() {
    let theme = Theme::fixed(true);
    let mut panel = provider_panel("antigravity", "Antigravity", 33, true, false, None);
    let initial = metered_bar_rows(&theme, &panel);
    assert_eq!(initial.len(), 1);
    let initial_text = initial[0]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert!(
        !initial_text.trim_start().starts_with("api"),
        "{initial_text:?}"
    );

    panel.windows = vec![
        RateLimitWindow {
            used_percentage: Some(70),
            duration_mins: Some(300),
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(60),
            duration_mins: Some(10_080),
            ..Default::default()
        },
    ];
    let rows = metered_bar_rows(&theme, &panel);
    let labels = rows
        .iter()
        .map(|row| row.spans.first().unwrap().content.trim().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(labels, vec!["5h", "7d"]);
    assert!(rows.iter().all(|row| {
        !row.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>()
            .trim_start()
            .starts_with("api")
    }));
}

#[test]
fn provider_window_states_control_countdowns_and_empty_tracks() {
    let theme = Theme::fixed(false);
    let now = fixed_now();

    let mut panel = provider_panel("claude", "Claude", 173, true, false, Some((0, 100)));
    panel.extra_credits = Some(crate::agents::ExtraCredits::Disabled);
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1, "the exhausted 7d hides the cascaded 5h");
    assert!(
        !rows[0].spans.iter().any(|span| span.content.contains('▰')),
        "the exhausted 7d bar is a full empty track, no fill"
    );

    let mut claude = provider_panel("claude", "Claude", 173, true, false, None);
    claude.windows = vec![RateLimitWindow {
        used_percentage: Some(1),
        resets_at: Some(now + Duration::from_secs(5 * 3_600 - 30)),
        duration_mins: Some(5 * 60),
        ..Default::default()
    }];
    let rows = metered_bar_rows(&theme, &claude);
    assert_eq!(rows.len(), 1);
    let (_, _, has_reset) = bar_row_facts(&rows[0]);
    assert!(
        !has_reset,
        "a not-started window (reset ~ full 5h) shows no countdown"
    );
    assert!(
        rows[0].spans.iter().any(|span| span.content.contains('▰')),
        "the not-started window shows a full bar, not an empty/exhausted track"
    );

    let mut codex = provider_panel("codex", "Codex", 33, true, false, None);
    codex.windows = vec![RateLimitWindow {
        used_percentage: Some(99),
        resets_at: None,
        duration_mins: Some(5 * 60),
        ..Default::default()
    }];
    let rows = metered_bar_rows(&theme, &codex);
    assert_eq!(rows.len(), 1);
    let (_, _, has_reset) = bar_row_facts(&rows[0]);
    assert!(!has_reset, "Codex not-started: no reset countdown");
    assert!(
        !rows[0].spans.iter().any(|span| span.content.contains('▱')),
        "Codex not-started: bar is full, no empty track cells"
    );

    let mut claude = provider_panel("claude", "Claude", 173, true, false, None);
    claude.windows = vec![RateLimitWindow {
        used_percentage: None,
        resets_at: None,
        duration_mins: Some(7 * 24 * 60),
        ..Default::default()
    }];
    let rows = metered_bar_rows(&theme, &claude);
    assert_eq!(rows.len(), 1);
    let label = rows[0]
        .spans
        .first()
        .expect("a label span")
        .content
        .trim()
        .to_owned();
    assert_eq!(label, "7d");
    let (label_fg, glyph_fg, has_reset) = bar_row_facts(&rows[0]);
    assert_eq!(label_fg, theme.muted().fg, "unknown label stays muted");
    assert_eq!(
        glyph_fg,
        Some(theme.component(Component::BudgetSpent)),
        "the unknown track is a step quieter than its label"
    );
    assert_ne!(
        glyph_fg,
        theme.alarm(Modifier::empty()).fg,
        "unknown is not exhausted"
    );
    assert!(!has_reset, "unknown windows have no reset countdown");
    assert!(
        !rows[0].spans.iter().any(|span| span.content.contains('▰')),
        "unknown windows have no filled budget cells"
    );
    assert!(
        rows[0].spans.iter().any(|span| span.content.contains('▱')),
        "unknown windows keep an empty track"
    );

    let mut claude = provider_panel("claude", "Claude", 173, true, false, None);
    claude.windows.clear();
    let rows = metered_bar_rows(&theme, &claude);
    assert_eq!(
        rows.len(),
        1,
        "a metered account without reported windows still paints one placeholder row"
    );
    let label = rows[0]
        .spans
        .first()
        .expect("a label span")
        .content
        .trim()
        .to_owned();
    assert_eq!(label, "", "the no-window placeholder has no fake label");
    let (label_fg, glyph_fg, has_reset) = bar_row_facts(&rows[0]);
    assert_eq!(
        label_fg,
        theme.muted().fg,
        "placeholder label slot stays muted"
    );
    assert_eq!(
        glyph_fg,
        Some(theme.component(Component::BudgetSpent)),
        "placeholder track is spent chrome"
    );
    assert!(!has_reset, "placeholder rows have no reset countdown");
    assert!(
        !rows[0].spans.iter().any(|span| span.content.contains('▰')),
        "placeholder rows have no filled budget cells"
    );
    assert!(
        rows[0].spans.iter().any(|span| span.content.contains('▱')),
        "placeholder rows keep the unknown empty track"
    );

    let mut claude = provider_panel("claude", "Claude", 173, true, false, None);
    claude.windows = vec![RateLimitWindow {
        used_percentage: Some(1),
        resets_at: Some(now + Duration::from_secs(4 * 3_600)),
        duration_mins: Some(5 * 60),
        ..Default::default()
    }];
    let rows = metered_bar_rows(&theme, &claude);
    assert_eq!(rows.len(), 1);
    let (_, _, has_reset) = bar_row_facts(&rows[0]);
    assert!(
        has_reset,
        "a started window (reset well below full) shows its countdown"
    );

    let mut claude = provider_panel("claude", "Claude", 173, true, false, None);
    claude.windows = vec![RateLimitWindow {
        used_percentage: Some(5),
        resets_at: Some(now + Duration::from_secs(5 * 3_600 - 30)),
        duration_mins: Some(5 * 60),
        ..Default::default()
    }];
    let rows = metered_bar_rows(&theme, &claude);
    assert_eq!(rows.len(), 1);
    let (_, _, has_reset) = bar_row_facts(&rows[0]);
    assert!(
        has_reset,
        "usage above ~1% shows the countdown even with a near-full reset"
    );
}

#[test]
fn provider_window_placeholders_preserve_known_shape() {
    let theme = Theme::fixed(false);
    let mut claude = provider_panel("claude", "Claude", 173, true, false, None);
    claude.window_placeholders = vec!["5h".to_owned(), "7d".to_owned()];

    let rows = metered_bar_rows(&theme, &claude);
    let labels = rows
        .iter()
        .map(|row| row.spans.first().unwrap().content.trim().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(labels, vec!["5h", "7d"]);
    for row in rows {
        let (label_fg, glyph_fg, has_reset) = bar_row_facts(&row);
        assert_eq!(label_fg, theme.muted().fg, "placeholder label stays muted");
        assert_eq!(
            glyph_fg,
            Some(theme.component(Component::BudgetSpent)),
            "placeholder track is spent chrome"
        );
        assert!(!has_reset, "placeholder rows have no reset countdown");
        assert!(
            row.spans.iter().any(|span| span.content.contains('▱')),
            "placeholder rows keep the unknown empty track"
        );
        assert!(
            !row.spans.iter().any(|span| span.content.contains('▰')),
            "placeholder rows have no filled budget cells"
        );
    }
}

#[test]
fn provider_window_layout_handles_single_windows_and_wide_hour_countdowns() {
    let theme = Theme::fixed(false);
    let now = fixed_now();

    let mut codex = provider_panel("codex", "Codex", 33, true, false, None);
    codex.windows = vec![RateLimitWindow {
        used_percentage: Some(7),
        resets_at: Some(now + Duration::from_secs(28 * 86_400 + 4 * 3_600)),
        duration_mins: Some(43_800),
        ..Default::default()
    }];
    let rows = metered_bar_rows(&theme, &codex);
    assert_eq!(rows.len(), 1, "one window -> one bar");
    let label = rows[0]
        .spans
        .first()
        .expect("a label span")
        .content
        .trim()
        .to_owned();
    assert_eq!(label, "mo", "the month-length window is labeled mo");
    let (_, _, has_reset) = bar_row_facts(&rows[0]);
    assert!(has_reset, "the bar carries its reset countdown");

    let mut claude = provider_panel("claude", "Claude", 173, true, false, None);
    claude.windows = vec![RateLimitWindow {
        used_percentage: Some(50),
        resets_at: Some(now + Duration::from_secs(20 * 3_600 + 20 * 60)),
        duration_mins: Some(7 * 24 * 60),
        ..Default::default()
    }];

    let rows = metered_bar_rows(&theme, &claude);
    assert_eq!(rows.len(), 1);
    let text = rows[0]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert_eq!(text.chars().count(), 30, "row keeps the fixed region");
    assert!(
        !text.ends_with(' '),
        "reset countdowns end at the right edge without an extra gutter: {text:?}"
    );
    assert_eq!(
        text.chars().position(|ch| ch == '↻'),
        Some(22),
        "the reset marker stays at the left edge of the fixed reset slot: {text:?}"
    );
    assert!(text.contains("↻ 20h20m"), "{text:?}");
}

/// The provider stats line reads today's transcript-history spend *and* token
/// burn from the JSONL `spending`, never the live active-session sum — the one
/// figure that also holds for a token-only provider (Codex) with no live cost.
#[test]
fn provider_stats_read_todays_jsonl_spend_and_tokens() {
    let theme = Theme::fixed(false);
    let mut codex = provider_panel("codex", "Codex", 33, false, false, None);
    codex.spending = Some(
        crate::SpendTally {
            headline: crate::SpendWindow {
                usd: 4.20,
                tokens: 486_000,
                input: 422_000,
                output: 64_000,
                cache_write: 0,
                cache_read: 68_000,
                sessions: 5,
                ..Default::default()
            },
            ..Default::default()
        }
        .into(),
    );
    let stats = stats_line(&theme, &codex);
    assert!(stats.contains("$4.20"), "today's JSONL spend: {stats:?}");
    assert!(stats.contains("486k"), "today's JSONL tokens: {stats:?}");
    assert!(stats.contains("↗ 64k"), "the output split: {stats:?}");
}

#[test]
fn a_spent_longer_window_hides_a_shorter_unknown_window() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("claude", "Claude", 173, true, false, Some((0, 40)));
    panel.extra_credits = Some(crate::agents::ExtraCredits::Disabled);
    panel.windows[0].used_percentage = None;
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(
        bar_row_facts(&rows[0]).0,
        theme.muted().fg,
        "an unknown 5h beside a live 7d paints the unknown track"
    );

    panel.windows[1].used_percentage = Some(100);
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1, "the spent 7d hides the 5h it forces spent");
    let row = rows[0].to_string();
    assert!(row.contains("7d") && !row.contains("5h"), "{row}");
    let (label, glyph, _) = bar_row_facts(&rows[0]);
    assert_eq!(label, mana_style(&theme, 0, &Default::default()).fg);
    assert_eq!(glyph, label);
    assert!(!row.contains('▰'));
}

#[test]
fn a_lifted_bar_draws_no_ticks_beside_a_matching_sub_cap() {
    let theme = Theme::fixed(false);
    let mut panel = provider_panel("claude", "Claude", 173, true, false, None);
    let weekly = RateLimitWindow {
        duration_mins: Some(7 * 24 * 60),
        lifted: true,
        ..Default::default()
    };
    panel.windows = vec![
        weekly.clone(),
        RateLimitWindow {
            scope: Some(crate::agents::RateLimitWindowScope {
                id: "model:fable".to_owned(),
                label: "Fable".to_owned(),
            }),
            used_percentage: Some(58),
            lifted: false,
            ..weekly
        },
    ];
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1, "the sub-cap takes no row of its own");
    let text = rows[0].to_string();
    assert!(text.starts_with("7d"), "{text}");
    assert!(text.contains('∞'), "{text}");
    assert_eq!(budget_track(&rows[0]), "▰".repeat(17), "{text}");
}

#[test]
fn missing_credit_draws_unlimited_on_an_api_row() {
    let theme = Theme::fixed(false);
    let panel = provider_panel("codex", "Codex", 33, false, false, None);
    assert!(panel.extra_credits.is_none());
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 1);
    let text = rows[0].to_string();
    assert!(text.starts_with("api"), "{text}");
    assert!(text.contains('∞'), "{text}");
    assert!(!budget_track(&rows[0]).contains('▱'), "{text}");
}

#[test]
fn deepseek_wallet_balance_renders_beside_api_row_in_native_currency_and_aligns() {
    use crate::agents::WalletBalance;

    let theme = Theme::fixed(true);
    let mut panel = provider_panel("deepseek", "DeepSeek", 69, false, false, None);
    panel.extra_credits = Some(crate::agents::ExtraCredits::known(
        Some(12.5),
        None,
        Some(50.0),
    ));
    panel.balance = Some(vec![WalletBalance {
        currency: "CNY".to_owned(),
        amount: 42.99,
        bonus: Some(9.5),
    }]);
    let lines: Vec<String> = Dashboard::stacked(&theme, &[panel])
        .width(34)
        .lines()
        .into_iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect();
    let header = lines
        .iter()
        .find(|line| line.contains("$3.50"))
        .expect("spend header");
    let api = lines
        .iter()
        .find(|line| line.contains("api"))
        .expect("api row kept for 30-day spend projection");
    let bal = lines
        .iter()
        .find(|line| line.contains("bal"))
        .expect("normal balance row");
    let bns = lines
        .iter()
        .find(|line| line.contains("bns"))
        .expect("bonus balance row");
    assert!(api.contains("$37"), "30-day spend ceiling kept: {api:?}");
    assert!(bal.contains("¥42"), "CNY normal balance floored: {bal:?}");
    assert!(
        bns.contains("¥9.50"),
        "CNY bonus balance kept apart: {bns:?}"
    );
    assert_eq!(text_width(header.trim_end()), text_width(api.trim_end()));
    assert_eq!(text_width(header.trim_end()), text_width(bal.trim_end()));
    assert_eq!(text_width(header.trim_end()), text_width(bns.trim_end()));
}

#[test]
fn zero_normal_wallet_draws_empty_track_and_omits_zero_bonus_row() {
    use crate::agents::WalletBalance;

    let theme = Theme::fixed(false);
    let mut panel = provider_panel("deepseek", "DeepSeek", 69, false, false, None);
    panel.balance = Some(vec![WalletBalance {
        currency: "CNY".to_owned(),
        amount: 0.0,
        bonus: None,
    }]);
    let rows = metered_bar_rows(&theme, &panel);
    assert_eq!(rows.len(), 2);
    assert!(rows[0].to_string().starts_with("api"));
    let bal = rows[1].to_string();
    assert!(bal.starts_with("bal"), "{bal}");
    assert!(bal.contains("¥0"), "{bal}");
    assert!(!budget_track(&rows[1]).contains('▰'), "{bal}");
}
