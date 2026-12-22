use super::*;
use crate::cli::stats::dashboard::{Dashboard, TabAssists};
use rimz::harness::assist_log::{Assist, AssistRecord};

mod charts;
mod columns;

const TODAY: i64 = 20_749;

#[test]
fn wordmark_uses_bold_logo_style() {
    let logo = render::palette::logo();
    assert_eq!(logo, render::palette::accent().bold());
    let lines = panel::header_lines(80);
    for (line, wordmark) in lines.iter().skip(1).zip(WORDMARK.lines()) {
        assert_eq!(line.trim_start(), render::paint(logo, wordmark));
    }
}

#[test]
fn dashboard_clicks_select_only_the_last_painted_tab_spans() {
    use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    for (cols, rows) in [(119, None), (60, None), (160, Some(100))] {
        let (stats, assists) = fixture();
        let dir = tempfile::tempdir().unwrap();
        let mut state = HeldStats::new(false, panel_glyphs(), false, Window::Today, dir.path());
        let mut out = Vec::new();
        let mouse = |kind, column, row| MouseEvent {
            kind,
            column: u16::try_from(column).unwrap(),
            row: u16::try_from(row).unwrap(),
            modifiers: KeyModifiers::NONE,
        };
        for tab in Window::TABS {
            for edge in [false, true] {
                let target = if state.active() == tab {
                    format!(
                        "[ {} {} ]",
                        tab.label(),
                        fmt_usd(tab.select(&stats.total).usd)
                    )
                } else if cols == 60 {
                    tab.label().to_owned()
                } else {
                    format!("{} {}", tab.label(), fmt_usd(tab.select(&stats.total).usd))
                };
                let output = frame(&stats, &assists, state.active(), cols, rows);
                let text = strip_ansi(&output.text);
                let (row, rail) = text
                    .lines()
                    .enumerate()
                    .find(|(_, line)| line.contains("[ "))
                    .unwrap();
                let start = display_width(&rail[..rail.find(&target).unwrap()]);
                let column = start + if edge { display_width(&target) - 1 } else { 0 };
                state
                    .paint_frame(output.text.as_bytes(), output.tab_hits, &mut out)
                    .unwrap();
                assert_eq!(
                    state
                        .apply_mouse(
                            mouse(MouseEventKind::Down(MouseButton::Left), column, row),
                            &mut out
                        )
                        .unwrap(),
                    KeyOutcome::SelectWindow(tab),
                    "{cols}: {rail}"
                );
                assert_eq!(state.active(), tab);
            }
        }
        let output = frame(&stats, &assists, state.active(), cols, rows);
        let text = strip_ansi(&output.text);
        let (row, rail) = text
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains("[ "))
            .unwrap();
        let separator = display_width(&rail[..rail.find('·').unwrap()]);
        let label = display_width(&rail[..rail.find("Today").unwrap()]);
        state
            .paint_frame(output.text.as_bytes(), output.tab_hits, &mut out)
            .unwrap();
        for event in [
            mouse(MouseEventKind::Down(MouseButton::Left), separator, row),
            mouse(MouseEventKind::Down(MouseButton::Left), label, row + 1),
            mouse(MouseEventKind::ScrollUp, label, row),
            mouse(MouseEventKind::ScrollDown, label, row),
            mouse(MouseEventKind::Up(MouseButton::Left), label, row),
            mouse(MouseEventKind::Drag(MouseButton::Left), label, row),
            mouse(MouseEventKind::Down(MouseButton::Right), label, row),
        ] {
            assert_eq!(
                state.apply_mouse(event, &mut out).unwrap(),
                KeyOutcome::Ignore,
                "{event:?}"
            );
            assert_eq!(state.active(), Window::Year);
        }
        let truncated = frame(&stats, &assists, state.active(), cols, Some(1));
        state
            .paint_frame(truncated.text.as_bytes(), truncated.tab_hits, &mut out)
            .unwrap();
        for hidden_row in [row, 0] {
            assert_eq!(
                state
                    .apply_mouse(
                        mouse(MouseEventKind::Down(MouseButton::Left), label, hidden_row),
                        &mut out
                    )
                    .unwrap(),
                KeyOutcome::Ignore
            );
        }
        let clipped = frame(&stats, &assists, Window::Today, 24, None);
        let text = strip_ansi(&clipped.text);
        let row = text.lines().position(|line| line.contains("[ ")).unwrap();
        state
            .paint_frame(clipped.text.as_bytes(), clipped.tab_hits, &mut out)
            .unwrap();
        assert_eq!(
            state
                .apply_mouse(
                    mouse(MouseEventKind::Down(MouseButton::Left), 23, row),
                    &mut out
                )
                .unwrap(),
            KeyOutcome::SelectWindow(Window::Week)
        );
        assert_eq!(
            state
                .apply_mouse(
                    mouse(MouseEventKind::Down(MouseButton::Left), 24, row),
                    &mut out
                )
                .unwrap(),
            KeyOutcome::Ignore
        );
    }
}

#[test]
fn dashboard_row_bars_scale_to_the_largest_drawn_row_including_other() {
    let (mut stats, assists) = fixture();
    stats.agents = [
        ("largest", 100.0),
        ("half", 75.0),
        ("third", 60.0),
        ("fourth", 50.0),
        ("tail-a", 30.0),
        ("tail-b", 30.0),
        ("tail-c", 30.0),
        ("tail-d", 30.0),
        ("tail-e", 30.0),
    ]
    .into_iter()
    .map(|(name, usd)| {
        (
            name.into(),
            effort_role(every_window(tally(1, usd, 1)), EffortWindow::default()),
        )
    })
    .collect();
    let stacked = strip_ansi(&frame(&stats, &assists, Window::Month, 99, None).text);
    let section = stacked
        .split("\nAgents ")
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap();
    let other = section.lines().find(|line| line.contains("Other")).unwrap();
    let half = section.lines().find(|line| line.contains("half")).unwrap();
    assert_eq!(other.matches('━').count(), 24, "{section}");
    assert_eq!(half.matches('━').count(), 12, "{section}");
    let paired = strip_ansi(&frame(&stats, &assists, Window::Month, 100, None).text);
    let section = paired
        .split("\nAgents ")
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap();
    let other_left: String = section
        .lines()
        .find(|line| line.contains("Other"))
        .unwrap()
        .chars()
        .take(48)
        .collect();
    let half_left: String = section
        .lines()
        .find(|line| line.contains("half"))
        .unwrap()
        .chars()
        .take(48)
        .collect();
    assert_eq!(other_left.matches('━').count(), 18, "{section}");
    assert_eq!(half_left.matches('━').count(), 9, "{section}");
    for row in stacked
        .lines()
        .chain(paired.lines())
        .filter(|line| line.contains('●') || line.contains('█') && line.contains('$'))
    {
        assert!(!row.contains('─'), "{row}");
    }
}

#[test]
fn dashboard_providers_use_dollar_bars_hit_column_and_full_names() {
    let (mut stats, assists) = fixture();
    stats.teams.clear();
    stats.total.day.usd = 236.4;
    stats.by_provider = [
        ("claude", 129.0, 144, 96),
        ("codex", 60.0, 278, 98),
        ("antigravity", 47.0, 10, 88),
        ("opencode", 0.4, 3, 90),
    ]
    .map(|(kind, usd, sessions, hit)| {
        (
            kind.into(),
            mock_tally(
                mock_window(usd, 10_000, hit, 0, sessions),
                mock_window(usd, 10_000, hit, 0, sessions),
            ),
        )
    })
    .into();
    for cols in [96, 103] {
        let raw = frame(&stats, &assists, Window::Today, cols, None).text;
        let output = strip_ansi(&raw);
        let block = output
            .split("\n\n")
            .find(|block| block.trim_start().starts_with("Providers"))
            .expect(&output);
        let header = block.lines().next().unwrap();
        assert!(
            header.contains("Providers") && header.contains("HIT") && header.contains("SESSIONS"),
            "{cols}: {header}"
        );
        assert!(
            !block.contains("session") && !block.contains("hit"),
            "{cols}: {block}"
        );
        assert_eq!(block.lines().count(), 5, "header + 4 rows: {cols}\n{block}");
        for (name, hit_text, sessions_text, has_bar) in [
            ("Claude", "96%", "144", true),
            ("Codex", "98%", "278", true),
            ("Antigravity", "88%", "10", true),
            ("Open Code", "–", "3", false),
        ] {
            let row = block
                .lines()
                .find(|line| line.contains(name))
                .unwrap_or_else(|| panic!("missing {name} at {cols}:\n{block}"));
            assert!(row.contains(hit_text), "{cols} {name}: {row}");
            assert!(row.ends_with(sessions_text), "{cols} {name}: {row}");
            assert_eq!(row.contains('━'), has_bar, "{cols} {name}: {row}");
        }
        let claude_raw = raw
            .lines()
            .find(|line| line.contains("Claude") && line.contains('$'))
            .unwrap();
        let claude_bar_style = render::palette::identity("claude");
        assert!(
            claude_raw.contains(&format!("{claude_bar_style}━")),
            "{cols}: {claude_raw:?}"
        );
        let claude_bars = block
            .lines()
            .find(|line| line.contains("Claude"))
            .unwrap()
            .matches('━')
            .count();
        let codex_bars = block
            .lines()
            .find(|line| line.contains("Codex"))
            .unwrap()
            .matches('━')
            .count();
        assert!(
            claude_bars > codex_bars && codex_bars > 0,
            "{cols}: claude={claude_bars} codex={codex_bars}\n{block}"
        );
    }
}

#[test]
fn dashboard_units_are_muted_without_restyling_digits_or_other_rows() {
    let (mut stats, assists) = fixture();
    let output = frame(&stats, &assists, Window::Month, 119, None).text;
    let muted = |text| render::paint(render::palette::muted(), text);
    let model = output
        .lines()
        .find(|line| line.contains("Opus 5.5"))
        .unwrap();
    assert!(model.contains(&format!("15.4{}", muted("B"))), "{model}");
    let team = output.lines().find(|line| line.contains("recon")).unwrap();
    assert!(
        team.contains(&format!("18{}10{}", muted("h"), muted("m"))),
        "{team}"
    );
    for unit in ["h", "GB"] {
        assert!(output.contains(&muted(unit)), "{unit}: {output}");
    }
    let rollup = AssistRollup {
        resumes: 1,
        recovered_secs: 3_600,
        sweeps: 1,
        reclaimed_bytes: 64 * 1_024 * 1_024,
        hibernations: 1,
        hibernate_reclaimed_bytes: 480 * 1_024 * 1_024 * 1_024,
        ..Default::default()
    };
    let dashboard = assists::category_entries(&rollup, assists::CategoryMode::Dashboard);
    let timeline = assists::category_entries(&rollup, assists::CategoryMode::Timeline);
    for (unit, digits) in [("h", "1.0"), ("MB", "64 "), ("GB", "480 ")] {
        assert!(
            dashboard
                .iter()
                .any(|(_, value)| value.contains(&format!("{digits}{}", muted(unit)))),
            "{dashboard:?}"
        );
        assert!(
            !timeline
                .iter()
                .any(|(_, value)| value.contains(&muted(unit))),
            "{timeline:?}"
        );
    }
    assert_eq!(
        dashboard
            .iter()
            .map(|(label, value)| (*label, strip_ansi(value)))
            .collect::<Vec<_>>(),
        timeline
    );
    let today = frame(&stats, &assists, Window::Today, 119, None).text;
    let other = today
        .lines()
        .find(|line| line.contains("Other") && line.contains("10M"))
        .unwrap();
    assert!(!other.contains(&muted("M")), "{other}");
    let recon = stats
        .teams
        .get_mut("recon")
        .unwrap()
        .values_mut()
        .next()
        .unwrap();
    recon.effort.month.active_ms = (3 * 86_400 + 2 * 3_600) * 1_000;
    recon.tally.month = mock_window(2_620.6, 6_000, 0, 0, 1);
    let output = frame(&stats, &assists, Window::Month, 119, None).text;
    let recon = output.lines().find(|line| line.contains("recon")).unwrap();
    assert!(
        recon.contains(&format!("3{}02{}", muted("d"), muted("h"))),
        "{recon}"
    );
}

fn mock_window(usd: f64, tokens: u64, hit: u64, rate: u64, sessions: u32) -> SpendWindow {
    let output = tokens / 10;
    let input = (tokens - output) * (100 - hit) / 100;
    let cache_read = tokens - output - input;
    SpendWindow {
        usd,
        tokens: input + output,
        input,
        output,
        cache_read,
        timed_ms: if rate == 0 { 0 } else { 1_000 },
        timed_output: rate,
        sessions,
        ..Default::default()
    }
}

fn mock_tally(month: SpendWindow, day: SpendWindow) -> SpendTally {
    let mut week = month.clone();
    week.usd = (month.usd * 5_239.0 / 24_571.4).max(day.usd);
    week.tokens = (month.tokens / 4).max(day.tokens);
    week.input = (month.input / 4).max(day.input);
    week.output = (month.output / 4).max(day.output);
    week.cache_read = (month.cache_read / 4).max(day.cache_read);
    week.sessions = (month.sessions / 4).max(day.sessions);
    week.timed_ms = 0;
    week.timed_output = 0;
    let mut year = month.clone();
    year.usd *= 56_300.0 / 24_571.4;
    year.tokens *= 3;
    year.input *= 3;
    year.output *= 3;
    year.cache_read *= 3;
    year.sessions *= 3;
    year.timed_ms = 4_000;
    year.timed_output = 200;
    SpendTally {
        headline: month.clone(),
        day,
        week,
        month,
        year,
    }
}

pub(super) fn fixture() -> (Stats, TabAssists) {
    let mut cache = ProviderSpendingCache {
        timezone: "UTC".into(),
        refreshed_at_ms: (TODAY as u64 * 86_400 + 15 * 3_600) * 1_000,
        day_cutoff_secs: TODAY as u64 * 86_400 + 15 * 3_600,
        ..Default::default()
    };
    cache.chart.today = TODAY;
    cache.chart.hour = 15;
    cache.spending.total = mock_tally(
        mock_window(24_571.4, 39_800_000_000, 96, 0, 6_873),
        mock_window(1_024.42, 3_010_000_000, 97, 0, 390),
    );
    cache.spending.total.week.usd = 5_239.0;
    cache.spending.total.year.usd = 56_300.0;
    for (id, kind, month_usd, day_usd, month_tokens, day_tokens, hit, day_hit, rate, day_rate) in [
        (
            "opus-5.5",
            "claude",
            9_370.88,
            687.51,
            15_400_000_000,
            1_300_000_000,
            96,
            97,
            85,
            88,
        ),
        (
            "gpt-6-astra",
            "codex",
            7_958.88,
            0.0,
            6_100_000_000,
            0,
            98,
            98,
            27,
            0,
        ),
        (
            "fable-5.1",
            "claude",
            3_640.88,
            0.0,
            1_500_000_000,
            0,
            93,
            93,
            71,
            0,
        ),
        (
            "gpt-6.1-sol",
            "codex",
            3_255.88,
            332.51,
            15_500_000_000,
            1_700_000_000,
            97,
            98,
            35,
            45,
        ),
        (
            "small",
            "claude",
            300.0,
            2.2,
            600_000_000,
            5_000_000,
            94,
            92,
            20,
            0,
        ),
        (
            "",
            "codex",
            44.88,
            2.2,
            700_000_000,
            5_000_000,
            94,
            92,
            10,
            0,
        ),
    ] {
        let mut month = mock_window(month_usd, month_tokens, hit, rate, 0);
        month.timed_ms *= 2;
        month.timed_output *= 2;
        if id == "gpt-6-astra" {
            month.output = 1_000_000;
            month.input = (month_tokens - month.output) / 50;
            month.cache_read = month_tokens - month.output - month.input;
            month.tokens = month.input + month.output;
        }
        cache.models.insert(
            id.into(),
            ModelTally {
                kind: kind.into(),
                tally: mock_tally(
                    month,
                    mock_window(day_usd, day_tokens, day_hit, day_rate, 0),
                ),
            },
        );
    }
    for (kind, month, today, sessions, day_sessions, hit, day_hit) in [
        ("claude", 13_231.6, 690.51, 877, 42, 96, 97),
        ("codex", 11_339.76, 333.91, 5_995, 348, 97, 97),
        ("pi", 0.04, 0.0, 1, 0, 0, 0),
    ] {
        cache.spending.by_provider.insert(
            kind.into(),
            mock_tally(
                mock_window(month, 1_000_000, hit, 0, sessions),
                mock_window(
                    today,
                    if today == 0.0 { 0 } else { 1_000 },
                    day_hit,
                    0,
                    day_sessions,
                ),
            ),
        );
    }
    for offset in 0..65 {
        let usd = match offset {
            0 => 1_024.42,
            1 => 1_293.0,
            2..=6 => (5_239.0 - 1_024.42 - 1_293.0) / 5.0,
            7..=29 => (24_571.4 - 5_239.0) / 23.0,
            30 => 1_024.42 + 23_550.0 - 24_571.4,
            _ => (24_571.4 / 2.86 - (1_024.42 + 23_550.0 - 24_571.4)) / 29.0,
        };
        cache.days.insert(
            TODAY - offset,
            day(if offset == 1 { 2_000 } else { 1_000 }, usd),
        );
    }
    for offset in 0..30 {
        let usd = cache.days[&(TODAY - offset)].usd;
        cache.chart.days.insert(
            TODAY - offset,
            cache
                .models
                .iter()
                .map(|(id, model)| {
                    let cell = if offset == 0 {
                        model.tally.day.usd
                    } else {
                        (model.tally.month.usd - model.tally.day.usd) * usd / (24_571.4 - 1_024.42)
                    };
                    (id.clone(), cell)
                })
                .collect(),
        );
    }
    for ago in 0..=7 {
        let hours = if ago == 0 { 16 } else { 24 };
        for hour in 0..hours {
            cache.chart.hours.insert(
                (TODAY - ago) * 24 + hour,
                cache.chart.days[&(TODAY - ago)]
                    .iter()
                    .map(|(id, usd)| (id.clone(), usd / hours as f64))
                    .collect(),
            );
        }
    }
    let retained_usd = cache.days.values().map(|day| day.usd).sum::<f64>();
    cache
        .days
        .insert(TODAY - 100, day(500, 56_300.0 - retained_usd));
    for (id, model) in &mut cache.models {
        model.tally.week.usd = cache
            .chart
            .days
            .range((TODAY - 6)..)
            .map(|(_, cells)| cells[id])
            .sum();
    }
    for (&day, total) in &cache.days {
        let end = TODAY - (TODAY - day) / 7 * 7;
        let cells = cache.chart.weeks.entry(end).or_default();
        for (id, model) in &cache.models {
            let usd = cache.chart.days.get(&day).map_or_else(
                || {
                    (model.tally.year.usd - model.tally.month.usd) * total.usd
                        / (56_300.0 - 24_571.4)
                },
                |cells| cells[id],
            );
            *cells.entry(id.clone()).or_default() += usd;
        }
    }
    for (view, entries) in [
        (
            RoleView::Agents,
            vec![
                ("brainstormer", 266.0, 13.71),
                ("yagni", 160.0, 26.9),
                ("sweeper", 156.0, 19.4),
                ("prompter", 74.0, 2.42),
                ("tail-0", 61.95, 0.865),
                ("tail-1", 61.95, 0.865),
                ("tail-2", 61.95, 0.865),
                ("tail-3", 61.95, 0.865),
            ],
        ),
        (
            RoleView::Subagents,
            vec![
                ("implementer", 1_060.0, 141.6),
                ("explorer", 190.0, 18.9),
                ("gatekeeper", 134.0, 19.1),
                ("general", 127.0, 27.4),
                ("tail-0", 85.0, 12.8),
                ("tail-1", 85.0, 12.8),
            ],
        ),
        (
            RoleView::Teams,
            vec![
                ("recon", 2_620.6, 525.91),
                ("forge", 414.2, 51.0),
                ("spot", 68.8, 11.6),
                ("mill", 44.0, 21.0),
            ],
        ),
    ] {
        for (i, (name, month_usd, day_usd)) in entries.into_iter().enumerate() {
            let effort = if view == RoleView::Teams {
                EffortWindow {
                    active_ms: [65_400, 9_600, 1_740, 4_260][i] * 1_000,
                    from_user: u64::from(i == 3),
                    from_teammates: [34, 10, 3, 3][i],
                    ..Default::default()
                }
            } else {
                EffortWindow {
                    active_ms: 60_000,
                    from_teammates: 1,
                    ..Default::default()
                }
            };
            let month_tokens = if view == RoleView::Teams {
                [4_500_000_000, 609_000_000, 112_000_000, 75_000_000][i]
            } else {
                1_000_000
            };
            let day_tokens = if view == RoleView::Teams {
                [1_000_000_000, 97_000_000, 18_000_000, 38_000_000][i]
            } else {
                100_000
            };
            let role = effort_role(
                mock_tally(
                    mock_window(month_usd, month_tokens, 0, 0, 1),
                    mock_window(day_usd, day_tokens, 0, 0, 1),
                ),
                effort,
            );
            match view {
                RoleView::Agents => {
                    cache.roles.agents.insert(name.into(), role);
                }
                RoleView::Subagents => {
                    cache.roles.subagents.insert(name.into(), role);
                }
                RoleView::Teams => {
                    cache
                        .roles
                        .teams
                        .insert(name.into(), BTreeMap::from([("coder".into(), role)]));
                }
            }
        }
    }
    cache.roles.recorded_since_secs = Some((TODAY as u64 - 8) * 86_400);
    cache.roles.effort_since_secs = cache.roles.recorded_since_secs;
    let today = AssistRollup {
        resident_launches: 53,
        resumes: 16,
        recovered_secs: 18_360,
        compacts: 60,
        keepalives: 39,
        hibernations: 374,
        hibernate_reclaimed_bytes: 25 * 1_024 * 1_024 * 1_024,
        launch_retries: 17,
        sweeps: 2,
        reclaimed_bytes: 5 * 1_024 * 1_024 / 2,
        held: BTreeMap::from([("compacts", 6)]),
        ..Default::default()
    };
    let month = AssistRollup {
        stall_notices: 16,
        workflow_starts: 30,
        resident_launches: 957,
        judge_declines: 344,
        model_aliases: 4,
        empty_dir_grants: 0,
        tier_fallbacks: 200,
        resumes: 680,
        recovered_secs: 161_280,
        compacts: 717,
        keepalives: 735,
        idle_stops: 19,
        idle_stop_withdrawals: 1,
        molts: 19,
        hibernations: 3_646,
        hibernate_reclaimed_bytes: 272 * 1_024 * 1_024 * 1_024,
        launch_retries: 186,
        redeems: 5,
        resets: 5,
        restores: 8,
        restored_sessions: 240,
        sweeps: 117,
        reclaimed_bytes: 575 * 1_024 * 1_024 * 1_024,
        ..Default::default()
    };
    let assists = TabAssists {
        tabs: [today.clone(), today, month.clone(), month],
        earliest: None,
        ..Default::default()
    };
    (Stats::from_provider(cache), assists)
}

pub(super) fn capped_fixture() -> (Stats, TabAssists) {
    let (mut stats, assists) = fixture();
    stats.by_model = [
        (
            "opus-5.5",
            "claude",
            9_370.88,
            430.0,
            15_400_000_000,
            1_300_000_000,
            96,
            97,
            85,
            88,
        ),
        (
            "gpt-6-astra",
            "codex",
            5_100.0,
            210.0,
            6_100_000_000,
            500_000_000,
            98,
            98,
            27,
            30,
        ),
        (
            "neon-4",
            "antigravity",
            3_059.0,
            130.0,
            8_800_000_000,
            400_000_000,
            96,
            96,
            90,
            92,
        ),
        (
            "fable-5.1",
            "claude",
            2_700.0,
            95.0,
            2_200_000_000,
            200_000_000,
            96,
            95,
            71,
            74,
        ),
        (
            "gpt-6.1-sol",
            "codex",
            2_300.0,
            75.0,
            8_600_000_000,
            300_000_000,
            98,
            98,
            38,
            45,
        ),
        (
            "gpt-6.2-sol",
            "codex",
            1_200.0,
            45.0,
            5_500_000_000,
            200_000_000,
            96,
            96,
            40,
            42,
        ),
        (
            "astra-6.2",
            "claude",
            620.52,
            30.0,
            605_000_000,
            120_000_000,
            97,
            97,
            33,
            35,
        ),
        (
            "small-a",
            "opencode",
            140.0,
            5.42,
            400_000_000,
            5_000_000,
            94,
            92,
            20,
            0,
        ),
        (
            "small-b",
            "pi",
            81.0,
            4.0,
            271_000_000,
            5_000_000,
            94,
            92,
            10,
            0,
        ),
    ]
    .into_iter()
    .map(
        |(id, kind, month_usd, day_usd, month_tokens, day_tokens, hit, day_hit, rate, day_rate)| {
            (
                id.into(),
                ModelTally {
                    kind: kind.into(),
                    tally: mock_tally(
                        mock_window(month_usd, month_tokens, hit, rate, 0),
                        mock_window(day_usd, day_tokens, day_hit, day_rate, 0),
                    ),
                },
            )
        },
    )
    .collect();
    stats.by_provider = [
        ("claude", 12_691.4, 555.0, 3_175, 42, 97, 97),
        ("codex", 8_600.0, 330.0, 4_237, 348, 97, 97),
        ("antigravity", 3_059.0, 130.0, 732, 12, 96, 96),
        ("opencode", 140.0, 5.42, 48, 2, 92, 92),
        ("pi", 81.0, 4.0, 25, 1, 90, 90),
    ]
    .into_iter()
    .map(
        |(kind, month, today, sessions, day_sessions, hit, day_hit)| {
            (
                kind.into(),
                mock_tally(
                    mock_window(month, 1_000_000, hit, 0, sessions),
                    mock_window(today, 1_000, day_hit, 0, day_sessions),
                ),
            )
        },
    )
    .collect();
    stats.teams = [
        ("forge", 9_597.0, 420.0, (45 * 86_400 + 16 * 3_600) * 1_000),
        ("recon", 5_648.0, 150.0, (22 * 86_400 + 13 * 3_600) * 1_000),
        ("spot", 954.0, 30.0, (6 * 86_400 + 13 * 3_600) * 1_000),
        ("mill", 284.0, 18.0, (86_400 + 6 * 3_600) * 1_000),
        ("anvil", 140.0, 8.0, 12 * 3_600 * 1_000),
        ("quill", 90.0, 5.0, 4 * 3_600 * 1_000),
    ]
    .into_iter()
    .map(|(name, month_usd, day_usd, active_ms)| {
        let role = effort_role(
            mock_tally(
                mock_window(month_usd, 1_000_000, 0, 0, 1),
                mock_window(day_usd, 100_000, 0, 0, 1),
            ),
            EffortWindow {
                active_ms,
                from_teammates: 10,
                ..Default::default()
            },
        );
        (name.into(), BTreeMap::from([("coder".into(), role)]))
    })
    .collect();
    (stats, assists)
}

pub(super) fn frame(
    stats: &Stats,
    assists: &TabAssists,
    tab: Window,
    cols: usize,
    rows: Option<usize>,
) -> super::super::dashboard::Frame {
    Dashboard {
        stats,
        assists,
        today: TODAY,
        dollars: false,
        glyphs: &panel_glyphs(),
        hold: false,
        color: true,
    }
    .frame(tab, cols, rows)
}

#[test]
fn dashboard_fits_every_tab_without_wrapping_or_a_final_newline() {
    let (stats, assists) = fixture();
    assert!(
        !frame(&stats, &assists, Window::Month, 119, None)
            .text
            .is_empty()
    );
    for cols in [60, 80, 99, 100, 103, 111, 112, 113, 119, 160] {
        for rows in 10..=90 {
            let frames = Window::TABS.map(|tab| frame(&stats, &assists, tab, cols, Some(rows)));
            assert!(frames.iter().all(|frame| frame.step == frames[0].step));
            for frame in frames {
                assert!(frame.text.lines().count() <= rows, "{cols}x{rows}");
                assert!(
                    frame.text.lines().all(|line| display_width(line) <= cols),
                    "{cols}x{rows}"
                );
                assert!(!frame.text.ends_with('\n'));
                assert!(
                    strip_ansi(&frame.text)
                        .lines()
                        .all(|line| line.is_empty() || !line.trim().is_empty())
                );
            }
        }
    }
    let labels = Window::TABS
        .map(|tab| format!("{} {}", tab.label(), fmt_usd(tab.select(&stats.total).usd)));
    let full_width = labels
        .iter()
        .map(|label| display_width(label))
        .sum::<usize>()
        + 3 * display_width("  ·  ")
        + 4;
    for cols in [
        60, 64, 70, 74, 75, 80, 99, 100, 103, 111, 112, 113, 119, 160,
    ] {
        for (tab, active) in Window::TABS.into_iter().zip(&labels) {
            let frame = frame(&stats, &assists, tab, cols, Some(90));
            assert!(
                frame.text.lines().all(|line| display_width(line) <= cols),
                "{cols}"
            );
            let text = strip_ansi(&frame.text);
            let rail = text.lines().find(|line| line.contains("[ ")).expect(&text);
            assert!(
                rail.contains(&format!("[ {active} ]")),
                "{cols} {tab:?}: {rail}"
            );
            for (other, label) in Window::TABS.into_iter().zip(&labels) {
                assert!(rail.contains(other.label()), "{cols}: {rail}");
                if full_width <= cols.min(113) {
                    assert!(rail.contains(label), "{cols}: {rail}");
                } else if other != tab {
                    assert!(!rail.contains(label), "{cols}: {rail}");
                }
            }
        }
    }
    let output = frame(&stats, &assists, Window::Month, 119, Some(40));
    assert_eq!(output.text.lines().count(), 39);
    let mut terminal = Vec::new();
    rimz::tui::replace_frame(&mut terminal, output.text.as_bytes()).unwrap();
    let mut parser = vt100::Parser::new(40.try_into().unwrap(), 119.try_into().unwrap(), 0);
    parser.process(&terminal);
    let screen = parser.screen().contents();
    let first = screen.lines().find(|line| !line.trim().is_empty()).unwrap();
    assert!(
        first.contains(&format!("RimZ · {TAGLINE}")),
        "119x40 keeps the one-line wordmark:\n{screen}"
    );
    assert!(
        screen.lines().last().unwrap().contains("r reload · q quit"),
        "{screen}"
    );
}

#[test]
fn dashboard_mock_heights_and_snapshots() {
    let (stats, assists) = fixture();
    let mut heights = Vec::new();
    for rows in [76, 40] {
        for tab in Window::TABS {
            let output = Dashboard {
                stats: &stats,
                assists: &assists,
                today: TODAY,
                dollars: false,
                glyphs: &panel_glyphs(),
                hold: false,
                color: tab != Window::Today,
            }
            .frame(tab, 119, Some(rows));
            heights.push((rows, tab, output.step, output.text.lines().count()));
            let text = strip_ansi(&output.text)
                .lines()
                .map(str::trim_end)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                text.lines()
                    .find(|line| !line.is_empty())
                    .unwrap()
                    .starts_with("   ")
            );
            let key = serde_json::to_value(tab).unwrap();
            insta::assert_snapshot!(format!("held_{}_{}", key.as_str().unwrap(), rows), text);
        }
    }
    assert_eq!(
        heights,
        [
            (76, Window::Today, 0, 63),
            (76, Window::Week, 0, 66),
            (76, Window::Month, 0, 71),
            (76, Window::Year, 0, 71),
            (40, Window::Today, 10, 37),
            (40, Window::Week, 10, 39),
            (40, Window::Month, 10, 39),
            (40, Window::Year, 10, 39),
        ]
    );
    let (capped, capped_assists) = capped_fixture();
    for tab in Window::TABS {
        let model_sum: f64 = capped
            .by_model
            .values()
            .map(|model| tab.select(&model.tally).usd)
            .sum();
        let provider_sum: f64 = capped
            .by_provider
            .values()
            .map(|tally| tab.select(tally).usd)
            .sum();
        let total = tab.select(&capped.total).usd;
        assert!(
            (model_sum - total).abs() < 1e-6,
            "{tab:?}: model_sum={model_sum} != total={total}"
        );
        assert!(
            (provider_sum - total).abs() < 1e-6,
            "{tab:?}: provider_sum={provider_sum} != total={total}"
        );
    }
    let mut target_heights = Vec::new();
    for tab in Window::TABS {
        let output = Dashboard {
            stats: &capped,
            assists: &capped_assists,
            today: TODAY,
            dollars: false,
            glyphs: &panel_glyphs(),
            hold: true,
            color: tab != Window::Today,
        }
        .frame(tab, 103, Some(56));
        target_heights.push((tab, output.step, output.text.lines().count()));
        let text = strip_ansi(&output.text)
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n");
        let models = text
            .split("Models")
            .nth(1)
            .unwrap()
            .split("\n\n")
            .next()
            .unwrap();
        assert_eq!(
            models.lines().skip(1).count(),
            8,
            "{tab:?} Models must fill cap (7 named + Other):\n{models}"
        );
        let key = serde_json::to_value(tab).unwrap();
        insta::assert_snapshot!(format!("held_{}_103x56", key.as_str().unwrap()), text);
    }
    assert_eq!(
        target_heights,
        [
            (Window::Today, 2, 56),
            (Window::Week, 2, 56),
            (Window::Month, 2, 56),
            (Window::Year, 2, 56),
        ]
    );
}

#[test]
fn dashboard_stacked_snapshots() {
    let (stats, assists) = fixture();
    for tab in Window::TABS {
        let output = Dashboard {
            stats: &stats,
            assists: &assists,
            today: TODAY,
            dollars: false,
            glyphs: &panel_glyphs(),
            hold: false,
            color: false,
        }
        .frame(tab, 96, Some(76));
        let text = strip_ansi(&output.text)
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n");
        let key = serde_json::to_value(tab).unwrap();
        insta::assert_snapshot!(format!("held_{}_96", key.as_str().unwrap()), text);
    }
}

#[test]
fn dashboard_empty_keeps_the_wordmark_and_centres_at_both_widths() {
    let stats = Stats::from_provider(ProviderSpendingCache {
        timezone: "UTC".into(),
        ..Default::default()
    });
    let assists = TabAssists::default();
    for (cols, minimum, maximum) in [(200, 60, 100), (80, 0, 30)] {
        let output = strip_ansi(&frame(&stats, &assists, Window::Today, cols, Some(40)).text);
        assert!(output.contains("No agent sessions recorded on this machine yet."));
        assert!(output.contains("Spend appears here after your first agent session;"));
        let copy = output
            .lines()
            .skip_while(|line| !line.contains("No agent sessions"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(copy.contains("Spend appears here after your first agent session; rimz stats reads it from each agent's own session files."), "{copy}");
        let line = output
            .lines()
            .find(|line| line.contains(TAGLINE))
            .expect("tagline");
        let start = line.find(TAGLINE).unwrap();
        assert!(start > minimum && start < maximum, "{line}");
    }
    insta::assert_snapshot!(
        "held_empty",
        strip_ansi(&frame(&stats, &assists, Window::Today, 119, Some(76)).text)
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn dashboard_folds_dollars_and_keeps_team_effort_and_small_provider_identity() {
    let (mut stats, assists) = fixture();
    let opus = stats.by_model.remove("opus-5.5").unwrap();
    stats.by_model.insert("claude-opus-5-5".into(), opus);
    let output = strip_ansi(&frame(&stats, &assists, Window::Month, 119, None).text);
    assert!(output.contains("Astra 6"), "{output}");
    // The row's kind hides Claude's series on the held dashboard.
    assert!(
        output.contains("Opus 5.5") && !output.contains("Claude Opus"),
        "{output}"
    );
    let models = output
        .split("Models")
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap();
    assert_eq!(models.lines().filter(|line| line.contains('$')).count(), 6);
    assert!(
        models.contains("Small") && models.contains("Unknown model"),
        "{models}"
    );
    assert!(!models.contains("Other"), "{models}");
    let pi = output
        .lines()
        .find(|line| line.contains("█ Pi"))
        .expect(&output);
    assert!(
        pi.contains("<$1") && pi.contains('–') && pi.ends_with(" 1"),
        "{pi}"
    );
    assert!(output.contains("5,995"));
    assert!(!output.contains("agent-time and messages"));
    let short = strip_ansi(&frame(&stats, &assists, Window::Month, 119, Some(40)).text);
    let other = short
        .lines()
        .find(|line| line.contains("● Other") && line.contains("1h40m"))
        .expect(&short);
    assert!(!other.contains('('), "{other}");
    assert!(short.contains("Assists  17 kinds · rimz stats --assists"));
    assert!(!short.contains("for the timeline"), "{short}");
    stats.by_provider.get_mut("pi").unwrap().month.usd = 0.0;
    let unpriced = strip_ansi(&frame(&stats, &assists, Window::Month, 119, None).text);
    let pi = unpriced
        .lines()
        .find(|line| line.contains("█ Pi"))
        .expect(&unpriced);
    assert!(
        pi.contains("$0") && pi.contains('–') && pi.ends_with(" 1"),
        "{pi}"
    );
}

#[test]
fn dashboard_single_tail_keeps_its_name_and_unknown_model_is_named() {
    let (mut stats, assists) = fixture();
    stats.by_model.remove("small");
    let output = strip_ansi(&frame(&stats, &assists, Window::Month, 119, None).text);
    assert!(output.contains("Unknown model"), "{output}");
    let teams = output.split("Teams ").last().unwrap();
    assert!(!teams.contains("coder"));
    stats.by_model = model_map([("unsafe-\x1b[2J".into(), every_window(tally(1, 1.0, 1)))]);
    assert!(
        !frame(&stats, &assists, Window::Month, 119, None)
            .text
            .contains("\x1b[2J")
    );
}

#[test]
fn dashboard_caps_named_models_roles_and_providers_and_folds_small_providers() {
    let (mut stats, assists) = fixture();
    stats.by_model = model_map(std::array::from_fn::<_, 10, _>(|index| {
        (format!("model-{index}"), every_window(tally(100, 10.0, 1)))
    }));
    let roles = (0..7)
        .map(|index| {
            (
                format!("role-{index}"),
                role_tally(every_window(tally(100, 10.0, 1))),
            )
        })
        .collect::<BTreeMap<_, _>>();
    stats.agents = roles.clone();
    stats.subagents = roles.clone();
    stats.teams = roles
        .into_iter()
        .map(|(name, role)| (name, BTreeMap::from([("seat".into(), role)])))
        .collect();
    stats.by_provider = (0..6)
        .map(|index| {
            (
                format!("provider-{index}"),
                every_window(tally(100, 10.0, 1)),
            )
        })
        .collect();
    let full = strip_ansi(&frame(&stats, &assists, Window::Month, 99, None).text);
    for (label, count) in [
        ("Models", 8),
        ("Agents", 5),
        ("Subagents", 5),
        ("Teams", 5),
        ("Providers", 4),
    ] {
        let block = full
            .split("\n\n")
            .find(|block| block.trim_start().starts_with(label))
            .unwrap();
        assert_eq!(block.lines().skip(1).count(), count, "{block}");
        assert!(block.contains("Other"), "{block}");
    }
    stats.by_provider = BTreeMap::from([
        ("claude".into(), every_window(tally(100, 100.0, 1))),
        ("pi".into(), every_window(tally(1, 0.1, 1))),
        ("grok".into(), every_window(tally(1, 0.1, 1))),
    ]);
    let output = strip_ansi(&frame(&stats, &assists, Window::Month, 99, None).text);
    let providers = output
        .split("\n\n")
        .find(|block| block.trim_start().starts_with("Providers"))
        .unwrap();
    assert!(
        providers.contains("Other") && !providers.contains("Pi") && !providers.contains("Grok"),
        "{providers}"
    );
}

#[test]
fn dashboard_charts_use_per_range_publication_cells() {
    let (stats, assists) = fixture();
    assert_eq!(
        stats.chart.days.len(),
        30,
        "chart survives the publication projection"
    );
    let counts = Window::TABS.map(|tab| {
        let text = strip_ansi(&frame(&stats, &assists, tab, 119, None).text);
        let bottom = text.lines().rfind(|line| line.contains('┤')).unwrap();
        bottom.split('┤').nth(1).unwrap().split_whitespace().count()
    });
    // The fixture's Year is sparse; use a complete publication for its bar count below.
    assert_eq!(&counts[..3], &[24, 7, 30]);
    let month = frame(&stats, &assists, Window::Month, 119, None).text;
    assert!(month.contains(&render::paint(render::palette::accent(), "today")));
}

#[test]
fn dashboard_avg_counts_drawn_bars_and_titles_follow_the_active_tab() {
    let (mut stats, assists) = fixture();
    stats.by_day = BTreeMap::from([(TODAY, day(1, 24.0)), (TODAY - 1, day(1, 300.0))]);
    let cells = |usd| BTreeMap::from([("opus-5.5".into(), usd)]);
    stats.chart.days = BTreeMap::from([(TODAY, cells(24.0)), (TODAY - 1, cells(300.0))]);
    stats.chart.weeks = BTreeMap::from([(TODAY, cells(24.0)), (TODAY - 7, cells(300.0))]);
    for (tab, expected) in [
        (Window::Today, "today $1,024 so far · ~"),
        (Window::Week, "$46 ┼"),
        (Window::Month, "$11 ┼"),
        (Window::Year, "$6 ┼"),
    ] {
        let output = strip_ansi(&frame(&stats, &assists, tab, 119, None).text);
        assert!(output.contains(expected), "{tab:?}: {output}");
        assert!(!output.contains("vs prior"));
        if matches!(tab, Window::Week | Window::Month) {
            let lines: Vec<_> = output.lines().collect();
            let average = lines
                .iter()
                .position(|line| line.contains('┼'))
                .expect(&output);
            assert!(
                lines[average + 1].contains("└─"),
                "a mean under half a row sits on the bottom row: {output}"
            );
        } else if tab == Window::Year {
            assert!(output.contains("Spend per week · last 52 weeks"));
            assert!(!output.contains("per active day"));
        } else {
            assert!(output.contains("by midnight · █ yesterday $300"));
            assert!(!output.contains("avg"));
        }
    }
    stats.by_day.insert(TODAY - 8, day(1, 100.0));
    let output = strip_ansi(&frame(&stats, &assists, Window::Week, 119, None).text);
    assert!(output.contains("↑224% vs prior 7 days"), "{output}");
}

#[test]
fn dashboard_assist_suffixes_and_retention_header_use_the_window_start() {
    let now = Timestamp::from_second(TODAY * DAY_SECS + 15 * 3_600).unwrap();
    for (window, days) in Window::TABS.into_iter().zip([0, 6, 29, 363]) {
        assert_eq!(
            window.assist_since(now, "UTC").unwrap().as_second(),
            (TODAY - days) * DAY_SECS
        );
    }
    assert_eq!(Window::Year.span_days(), 364);
    let records = [now - Duration::from_secs(8 * 86_400), now].map(|at| AssistRecord {
        at,
        assist: Assist::CacheKeepalive {
            kind: rimz::ids::AgentKind::new_unchecked("claude"),
            agent_id: rimz::ids::AgentSessionId::from("test"),
            label: Some("fox".into()),
            idle_secs: 60,
            waits: 1,
            horizon_secs: None,
            message_id: "msg_test".into(),
            delivered: true,
            error: None,
            capped: false,
            forced: false,
        },
    });
    let mut assists = TabAssists::from_records(&records, TabAssists::window_starts(now, "UTC"));
    assert_eq!(
        assists
            .tabs
            .iter()
            .map(|tab| tab.keepalives)
            .collect::<Vec<_>>(),
        [1, 1, 2, 2]
    );
    let (mut stats, _) = fixture();
    for (tab, expected) in [
        (Window::Today, false),
        (Window::Week, false),
        (Window::Month, true),
        (Window::Year, true),
    ] {
        let output = strip_ansi(&frame(&stats, &assists, tab, 119, None).text);
        assert_eq!(output.contains("(records since"), expected, "{output}");
    }
    assists.earliest = Window::Month.assist_since(now, "UTC");
    stats.refreshed_at_ms -= 60_000;
    assert!(
        !frame(&stats, &assists, Window::Month, 119, None)
            .text
            .contains("(records since")
    );
}

#[test]
fn dashboard_weekly_chart_survives_a_later_local_day() {
    let (stats, assists) = fixture();
    let output = Dashboard {
        stats: &stats,
        assists: &assists,
        today: TODAY + 1,
        dollars: false,
        glyphs: &panel_glyphs(),
        hold: false,
        color: true,
    }
    .frame(Window::Year, 119, None)
    .text;
    let chart = strip_ansi(&output)
        .split("Spend per week")
        .nth(1)
        .unwrap()
        .split("Token activity")
        .next()
        .unwrap()
        .to_owned();
    assert!(
        chart
            .lines()
            .filter(|line| line.contains('┤'))
            .any(|line| line.contains('█')),
        "weekly cells must survive a midnight repaint: {chart}"
    );
}

#[test]
fn dashboard_model_tones_follow_month_rank_and_stay_distinct_on_every_tab() {
    let (mut stats, assists) = fixture();
    stats.by_model.get_mut("fable-5.1").unwrap().tally.year.usd = 100_000.0;
    let expected = render::paint(
        render::palette::model_styles(&["claude"], |_, _| true).0[0].mark,
        "█",
    );
    let mut previous = BTreeMap::new();
    for tab in Window::TABS {
        let output = frame(&stats, &assists, tab, 119, None).text;
        let models = output
            .split("Models")
            .nth(1)
            .unwrap()
            .split("\n\n")
            .next()
            .unwrap();
        let opus = models
            .lines()
            .find(|line| line.contains("Opus 5.5"))
            .unwrap();
        assert!(opus.contains(&expected), "{opus}");
        let mut styles = Vec::new();
        for row in models
            .lines()
            .filter(|line| line.contains('█') && !line.contains("Other"))
        {
            let (style, rest) = row.split_once('█').unwrap();
            let name = strip_ansi(rest)
                .split('$')
                .next()
                .unwrap()
                .trim()
                .to_owned();
            if let Some(before) = previous.insert(name, style.to_owned()) {
                assert_eq!(style, before, "{tab:?}: {row}");
            }
            assert!(!styles.contains(&style), "{tab:?}: {models}");
            styles.push(style);
        }
    }
}

#[test]
fn dashboard_overflow_model_colours_stay_distinct_together_and_stable_across_tabs() {
    let (mut stats, assists) = fixture();
    stats.by_model = (0..16)
        .map(|index| {
            let mut tally = SpendTally::default();
            let window = |usd| mock_window(usd, 100, 95, 0, 1);
            match index {
                0..=1 => {
                    tally.day = window(1.0);
                    tally.week = window(1.0);
                    tally.month = window(1.0);
                    tally.year = window(1.0);
                }
                2..=3 => {
                    tally.week = window(100.0);
                    tally.month = window(100.0);
                    tally.year = window(100.0);
                }
                4..=9 => {
                    tally.month = window(100_000.0);
                    tally.year = window(100_000.0);
                }
                _ => tally.year = window(1_000_000.0),
            }
            (
                format!("overflow-{index:02}"),
                ModelTally {
                    kind: "claude".into(),
                    tally,
                },
            )
        })
        .collect();
    stats.total = SpendTally::default();
    for model in stats.by_model.values() {
        stats.total.day.merge(&model.tally.day);
        stats.total.week.merge(&model.tally.week);
        stats.total.month.merge(&model.tally.month);
        stats.total.year.merge(&model.tally.year);
    }
    let mut previous = BTreeMap::new();
    for (tab, count) in Window::TABS.into_iter().zip([2, 2, 6, 7]) {
        let output = frame(&stats, &assists, tab, 119, None).text;
        let models = output
            .split("Models")
            .nth(1)
            .unwrap()
            .split("\n\n")
            .next()
            .unwrap();
        let mut styles = Vec::new();
        for row in models
            .lines()
            .filter(|line| line.contains('█') && !line.contains("Other"))
        {
            let (style, rest) = row.split_once('█').unwrap();
            let name = strip_ansi(rest)
                .split('$')
                .next()
                .unwrap()
                .trim()
                .to_owned();
            if let Some(before) = previous.insert(name, style.to_owned()) {
                assert_eq!(style, before, "{tab:?}: {row}");
            }
            assert!(!styles.contains(&style), "{tab:?}: {models}");
            styles.push(style);
        }
        assert_eq!(styles.len(), count);
    }
    assert_eq!(previous.len(), 16);
}

#[test]
fn dashboard_chart_folds_the_same_models_as_the_table() {
    let (mut stats, assists) = fixture();
    for model in stats.by_model.values_mut() {
        model.tally.day.usd = 0.0;
        model.tally.day.tokens = 0;
    }
    stats.by_model.get_mut("opus-5.5").unwrap().tally.day.usd = 100.0;
    stats.by_model.get_mut("fable-5.1").unwrap().tally.day.usd = 0.1;
    stats.by_model.get_mut("small").unwrap().tally.day.usd = 0.1;
    stats.chart.hours = BTreeMap::from([(
        TODAY * 24,
        BTreeMap::from([("fable-5.1".into(), 50.0), ("small".into(), 50.0)]),
    )]);
    let output = frame(&stats, &assists, Window::Today, 119, None).text;
    let models = output
        .split("Models")
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap();
    assert!(!models.contains("Fable 5.1"), "{models}");
    assert!(models.contains("Other"), "{models}");
    for row in output.lines().filter(|line| line.contains('┤')) {
        assert!(
            row.contains(&render::paint(render::palette::muted(), "███")),
            "{row}"
        );
    }
    let axis = output.lines().find(|line| line.contains("└─")).unwrap();
    assert!(
        !axis.contains(&render::palette::accent().to_string()),
        "{axis}"
    );
}

#[test]
fn dashboard_weekly_chart_uses_the_published_history_anchor() {
    let (stats, assists) = fixture();
    let output = strip_ansi(&frame(&stats, &assists, Window::Year, 119, None).text);
    let chart = output
        .split("Spend per week")
        .nth(1)
        .unwrap()
        .split("Token activity")
        .next()
        .unwrap();
    assert!(
        chart
            .lines()
            .any(|line| line.contains('┤') && line.contains('█')),
        "{chart}"
    );
}

#[test]
fn dashboard_empty_roles_have_unsigned_zero_shares() {
    let (mut stats, assists) = fixture();
    stats.agents.clear();
    stats.teams.clear();
    stats.subagents.clear();
    let output = strip_ansi(&frame(&stats, &assists, Window::Today, 119, None).text);
    assert!(!output.contains("-0%"), "{output}");
}

#[test]
fn dashboard_avg_ignores_undrawn_history_and_has_no_line_without_spend() {
    let (mut stats, assists) = fixture();
    stats.by_day = BTreeMap::from([(TODAY - 30, day(1, 300_000.0))]);
    stats.chart.days = BTreeMap::from([
        (TODAY - 7, BTreeMap::from([("opus-5.5".into(), 300_000.0)])),
        (TODAY, BTreeMap::from([("opus-5.5".into(), 14.0)])),
    ]);
    let output = strip_ansi(&frame(&stats, &assists, Window::Week, 119, None).text);
    assert!(output.contains("$2 ┼"), "{output}");
    stats.chart.days.clear();
    stats.chart.weeks.clear();
    for tab in [Window::Week, Window::Month, Window::Year] {
        let output = strip_ansi(&frame(&stats, &assists, tab, 119, None).text);
        assert!(!output.contains('┼'), "{output}");
    }
}

#[test]
fn dashboard_hit_cells_keep_cache_health_tones() {
    let (mut stats, assists) = fixture();
    for (hit, style) in [
        (68, render::palette::alarm()),
        (70, render::palette::warn()),
        (90, render::palette::good()),
    ] {
        let spend = mock_window(100.0, 1_000, hit, 0, 1);
        stats.by_model.get_mut("opus-5.5").unwrap().tally.day = spend.clone();
        stats.by_provider.get_mut("claude").unwrap().day = spend;
        let output = frame(&stats, &assists, Window::Today, 119, None).text;
        let painted = render::paint(style, &format!("{hit}%"));
        assert!(painted.contains('\x1b'));
        for name in ["Opus 5.5", "Claude"] {
            let row = output
                .lines()
                .find(|line| line.contains(name) && line.contains('$'))
                .unwrap();
            assert!(row.contains(&painted), "{row:?}");
        }
    }
}

#[test]
fn dashboard_single_day_streak_is_singular() {
    let (mut stats, assists) = fixture();
    stats.by_day = BTreeMap::from([(TODAY, day(1, 1.0))]);
    let output = strip_ansi(&frame(&stats, &assists, Window::Today, 119, None).text);
    assert!(output.contains("streak 1 day ·"), "{output}");
}

#[test]
fn dashboard_caps_extreme_trend_labels() {
    let (mut stats, assists) = fixture();
    stats.by_day = BTreeMap::from([(TODAY, day(1, 1_000.0)), (TODAY - 7, day(1, 1.0))]);
    let output = strip_ansi(&frame(&stats, &assists, Window::Week, 119, None).text);
    assert!(output.contains("↑999%+ vs prior 7 days"), "{output}");
}

#[test]
fn dashboard_avg_keeps_a_compact_axis_label_when_narrow() {
    let (mut stats, assists) = fixture();
    stats.chart.days = (0..30)
        .map(|ago| {
            (
                TODAY - ago,
                BTreeMap::from([("opus-5.5".into(), 999_000_000.0)]),
            )
        })
        .collect();
    let narrow = strip_ansi(&frame(&stats, &assists, Window::Month, 60, None).text);
    assert!(
        narrow.lines().any(|line| line.contains("$999M ┼")),
        "{narrow}"
    );
}

#[test]
fn dashboard_narrow_weekly_chart_keeps_the_newest_weeks_and_now() {
    let (mut stats, assists) = fixture();
    stats.chart.weeks = BTreeMap::from([
        (TODAY, BTreeMap::from([("newest".into(), 100.0)])),
        (TODAY - 50 * 7, BTreeMap::from([("oldest".into(), 100.0)])),
    ]);
    let output = strip_ansi(&frame(&stats, &assists, Window::Year, 58, None).text);
    let chart = output
        .split("Spend per week")
        .nth(1)
        .unwrap()
        .split("Token activity")
        .next()
        .unwrap();
    assert!(chart.contains("last 50 weeks"), "{chart}");
    let axis = chart.lines().find(|line| line.contains("└─")).unwrap();
    assert!(axis.ends_with("now"), "{axis}");
    assert!(
        chart
            .lines()
            .any(|line| line.contains('┤') && line.ends_with('█')),
        "{chart}"
    );
    for row in chart.lines().filter(|line| line.contains('┤')) {
        assert!(
            row.split_once('┤')
                .unwrap()
                .1
                .chars()
                .filter(|glyph| "▁▂▃▄▅▆▇█".contains(*glyph))
                .count()
                <= 1,
            "the older week is outside the drawn span: {row}"
        );
    }
}

#[test]
fn dashboard_wide_dollars_keep_complete_shares() {
    let (mut stats, assists) = fixture();
    stats.total.year.usd = 123_456.0;
    stats.by_model = model_map([("large".into(), every_window(tally(1, 123_456.0, 1)))]);
    stats.agents = BTreeMap::from([(
        "large".into(),
        role_tally(every_window(tally(1, 123_456.0, 1))),
    )]);
    stats.subagents.clear();
    stats.teams.clear();
    let output = strip_ansi(&frame(&stats, &assists, Window::Year, 119, None).text);
    for row in output.lines().filter(|line| line.contains("large")) {
        assert!(row.contains("$123,456") && row.contains("100%"), "{row}");
        assert!(display_width(row) <= 119, "{row}");
    }
    stats.total.year.usd = 1_234_567.0;
    for cols in [103, 119] {
        let output = strip_ansi(&frame(&stats, &assists, Window::Year, cols, None).text);
        let agents = output
            .lines()
            .find(|line| line.trim_start().starts_with("Agents "))
            .expect(&output);
        assert!(
            agents.contains("Agents $123,456 · no owner $1,111,111"),
            "{cols}: {agents}"
        );
        assert!(display_width(agents) <= cols, "{cols}: {agents}");
    }
    stats.total.year.usd = 123_456.0;
    stats.agents.clear();
    let output = strip_ansi(&frame(&stats, &assists, Window::Year, 119, None).text);
    let agents = output
        .lines()
        .find(|line| line.trim_start().starts_with("Agents "))
        .expect(&output);
    assert!(
        agents.contains("Agents $0 · no owner $123,456 · roles since Oct 15"),
        "{agents}"
    );
    assert!(display_width(agents) <= 119, "{agents}");
}

#[test]
fn dashboard_roles_since_and_no_owner_clauses() {
    let (mut stats, assists) = fixture();
    let raw = frame(&stats, &assists, Window::Month, 103, None).text;
    let plain = strip_ansi(&raw);
    let teams_hdr = plain
        .lines()
        .find(|line| line.starts_with("Teams $"))
        .expect(&plain);
    assert!(teams_hdr.contains("· roles since Oct 15"), "{teams_hdr}");
    let agents_hdr = plain
        .lines()
        .find(|line| line.starts_with("Agents $"))
        .expect(&plain);
    assert!(agents_hdr.contains("· no owner $20,520"), "{agents_hdr}");
    assert!(!agents_hdr.contains("roles since"), "{agents_hdr}");
    assert!(raw.contains(&render::paint(
        render::palette::muted(),
        " · no owner $20,520"
    )));
    assert!(raw.contains(&render::paint(
        render::palette::muted(),
        " · roles since Oct 15"
    )));

    stats.teams.clear();
    let wide = strip_ansi(&frame(&stats, &assists, Window::Month, 119, None).text);
    let wide_agents = wide
        .lines()
        .find(|line| line.trim_start().starts_with("Agents $"))
        .expect(&wide);
    assert!(
        wide_agents.contains("· no owner $23,668 · roles since Oct 15"),
        "{wide_agents}"
    );
    let tight = strip_ansi(&frame(&stats, &assists, Window::Month, 103, None).text);
    let tight_agents = tight
        .lines()
        .find(|line| line.starts_with("Agents $"))
        .expect(&tight);
    assert!(
        tight_agents.contains("· no owner $23,668"),
        "{tight_agents}"
    );
    assert!(!tight_agents.contains("roles since"), "{tight_agents}");

    let agents_total: f64 = stats.agents.values().map(|role| role.tally.month.usd).sum();
    let gate_cases = [
        (0.0, false),
        (0.009, false),
        (0.02, true),
        (0.40, true),
        (0.60, true),
    ];
    let observed = gate_cases.map(|(remainder, _)| {
        stats.total.month.usd = agents_total + remainder;
        let out = strip_ansi(&frame(&stats, &assists, Window::Month, 103, None).text);
        let hdr = out
            .lines()
            .find(|line| line.starts_with("Agents $"))
            .expect(&out);
        assert!(
            hdr.contains("· roles since Oct 15"),
            "remainder={remainder}: {hdr}"
        );
        hdr.contains("· no owner <$1")
    });
    assert_eq!(observed, gate_cases.map(|(_, shown)| shown));

    stats.agents.clear();
    let boundary = [0.0, 0.009, 0.01, 50.0].map(|usd| {
        stats.total.month.usd = usd;
        let out = strip_ansi(&frame(&stats, &assists, Window::Month, 119, None).text);
        out.lines()
            .find(|line| line.trim_start().starts_with("Agents $"))
            .map(str::trim)
            .map(str::to_owned)
    });
    assert_eq!(boundary[0], None);
    assert_eq!(boundary[1], None);
    assert!(
        boundary[2]
            .as_deref()
            .is_some_and(|hdr| hdr.contains("Agents $0 · no owner <$1 · roles since Oct 15")),
        "{boundary:?}"
    );
    assert!(
        boundary[3]
            .as_deref()
            .is_some_and(|hdr| hdr.contains("Agents $0 · no owner $50 · roles since Oct 15")),
        "{boundary:?}"
    );
    let empty_agents_with_remainder =
        strip_ansi(&frame(&stats, &assists, Window::Month, 119, None).text);
    let subagents_hdr = empty_agents_with_remainder
        .lines()
        .find(|line| line.contains("Subagents $"))
        .expect(&empty_agents_with_remainder);
    assert!(
        !subagents_hdr.contains("Subagents $1,681 · roles since"),
        "header-only Agents claims roles since before Subagents: {subagents_hdr}"
    );

    stats.total.month.usd = 0.0;
    let empty_agents_no_remainder =
        strip_ansi(&frame(&stats, &assists, Window::Month, 119, None).text);
    assert!(
        !empty_agents_no_remainder.contains("Agents $"),
        "{empty_agents_no_remainder}"
    );
    assert!(
        empty_agents_no_remainder.contains("Subagents $1,681 · roles since Oct 15"),
        "{empty_agents_no_remainder}"
    );

    let short_raw = frame(&stats, &assists, Window::Month, 119, Some(40)).text;
    assert!(short_raw.contains(&render::paint(
        render::palette::logo(),
        &format!("RimZ · {TAGLINE}")
    )));
}

#[test]
fn dashboard_lone_band_side_uses_full_frame_width() {
    // Providers alone (no Teams) at 103 cols gets full width instead of 50-col half.
    let (base, assists) = fixture();
    let (mut providers_only, _) = fixture();
    providers_only.teams.clear();
    let paired = strip_ansi(&frame(&base, &assists, Window::Month, 103, None).text);
    let lone_providers =
        strip_ansi(&frame(&providers_only, &assists, Window::Month, 103, None).text);
    let paired_claude = paired
        .lines()
        .find(|line| line.contains("█ Claude"))
        .expect(&paired);
    let lone_claude = lone_providers
        .lines()
        .find(|line| line.contains("█ Claude"))
        .expect(&lone_providers);
    assert!(
        lone_claude.matches('━').count()
            > paired_claude
                .split("█ Claude")
                .nth(1)
                .unwrap()
                .matches('━')
                .count(),
        "paired={paired_claude}\nlone={lone_claude}"
    );
    assert_eq!(lone_claude.matches('━').count(), 24, "{lone_claude}");

    // Teams alone (no Providers) at 103 cols gets full width instead of 50-col half.
    let (mut teams_only, _) = fixture();
    teams_only.by_provider.clear();
    let lone_teams = strip_ansi(&frame(&teams_only, &assists, Window::Month, 103, None).text);
    let lone_recon = lone_teams
        .lines()
        .find(|line| line.contains("● recon"))
        .expect(&lone_teams);
    assert!(
        display_width(lone_recon) > 50,
        "Teams alone should expand past half width: {lone_recon}"
    );
    assert_eq!(lone_recon.matches('━').count(), 48, "{lone_recon}");

    // Agents alone (no Teams, no Subagents) at 103 cols keeps the 51-col roles-since header.
    let (mut agents_only, _) = fixture();
    agents_only.teams.clear();
    agents_only.subagents.clear();
    let lone_agents = strip_ansi(&frame(&agents_only, &assists, Window::Month, 103, None).text);
    let agents_hdr = lone_agents
        .lines()
        .find(|line| line.starts_with("Agents $"))
        .expect(&lone_agents);
    assert!(
        agents_hdr.contains("Agents $904 · no owner $23,668 · roles since Oct 15"),
        "{agents_hdr}"
    );
    let lone_agent_row = lone_agents
        .lines()
        .find(|line| line.contains("brainstormer"))
        .expect(&lone_agents);
    assert_eq!(lone_agent_row.matches('━').count(), 24, "{lone_agent_row}");

    // Subagents alone (no Teams, no Agents, no remainder) at 103 cols uses full width.
    let (mut subagents_only, _) = fixture();
    subagents_only.teams.clear();
    subagents_only.agents.clear();
    subagents_only.total.month.usd = 0.0;
    let lone_subagents =
        strip_ansi(&frame(&subagents_only, &assists, Window::Month, 103, None).text);
    let lone_sub_row = lone_subagents
        .lines()
        .find(|line| line.contains("implementer"))
        .expect(&lone_subagents);
    assert_eq!(lone_sub_row.matches('━').count(), 24, "{lone_sub_row}");
}

#[test]
fn dashboard_two_cell_bar_glyph_keeps_columns_within_width() {
    let (stats, assists) = capped_fixture();
    let theme: ThemeConfig = toml::from_str("[glyphs.unicode.meter]\nbar_filled = \"━ \"\n")
        .expect("two-cell bar_filled admitted by validate_glyph_cells");
    let wide_glyphs = resolve_panel_glyphs(&theme);
    let narrow_glyphs = panel_glyphs();
    assert_eq!(
        ratatui::text::Span::raw(wide_glyphs.bar_filled.as_str()).width(),
        2
    );

    for cols in [96, 100, 103, 119] {
        let render_with = |glyphs: &PanelGlyphs| {
            strip_ansi(
                &Dashboard {
                    stats: &stats,
                    assists: &assists,
                    today: TODAY,
                    dollars: false,
                    glyphs,
                    hold: false,
                    color: true,
                }
                .frame(Window::Month, cols, None)
                .text,
            )
        };
        let narrow = render_with(&narrow_glyphs);
        let wide = render_with(&wide_glyphs);
        for line in wide.lines() {
            assert!(
                display_width(line) <= cols,
                "{cols}: line overflowed ({} > {cols}): {line}",
                display_width(line)
            );
        }
        // Shares, AGENT-TIME, HIT, SESSIONS, and TOKENS keep exact column positions.
        for (needle, tail) in [
            ("Opus 5.5", "15.4B"),
            ("forge", "45d16h"),
            ("Claude", "3,175"),
            ("brainstormer", "29%"),
            ("implementer", "63%"),
        ] {
            let narrow_row = narrow
                .lines()
                .find(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("missing {needle} in narrow at {cols}:\n{narrow}"));
            let wide_row = wide
                .lines()
                .find(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("missing {needle} in wide at {cols}:\n{wide}"));
            assert!(
                wide_row.contains(tail),
                "{cols} {needle} lost tail {tail}:\nwide:   {wide_row}\nnarrow: {narrow_row}"
            );
            let narrow_col = display_width(&narrow_row[..narrow_row.find(tail).unwrap()]);
            let wide_col = display_width(&wide_row[..wide_row.find(tail).unwrap()]);
            assert_eq!(
                wide_col, narrow_col,
                "{cols} {needle} shifted tail {tail}:\nwide:   {wide_row}\nnarrow: {narrow_row}"
            );
        }
    }
}

fn keepalive_record(at: Timestamp) -> AssistRecord {
    AssistRecord {
        at,
        assist: Assist::CacheKeepalive {
            kind: rimz::ids::AgentKind::new_unchecked("claude"),
            agent_id: rimz::ids::AgentSessionId::from("session-1"),
            label: Some("@fox".into()),
            idle_secs: 60,
            waits: 1,
            horizon_secs: None,
            message_id: "msg_1".into(),
            delivered: true,
            error: None,
            capped: false,
            forced: false,
        },
    }
}

fn append_assist_line(path: &Path, record: &AssistRecord) {
    use std::io::Write as _;

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{}", serde_json::to_string(record).unwrap()).unwrap();
}

fn strip_csi(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.next() == Some('[') {
                for e in chars.by_ref() {
                    if ('@'..='~').contains(&e) {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[test]
fn held_repaint_reads_no_assist_log_and_refreshes_incrementally_on_ok_and_err() {
    let dir = tempfile::tempdir().unwrap();
    let active = rimz::harness::assist_log::log_path(dir.path());
    let rotated = dir.path().join("assists.log.1.jsonl");
    let now = Timestamp::now();
    append_assist_line(&rotated, &keepalive_record(now));
    append_assist_line(&active, &keepalive_record(now));

    let mut state = HeldStats::new(false, panel_glyphs(), false, Window::Week, dir.path());
    let mut out = Vec::new();
    let before_init = rimz::testkit::rotating_log_opens();
    state.accept_refresh(Ok(fixture().0), &mut out).unwrap();
    let init_opens = rimz::testkit::rotating_log_opens() - before_init;
    assert_eq!(init_opens, 2, "initial refresh opens rotated and active");
    let initial = strip_csi(std::str::from_utf8(&out).unwrap());
    assert!(initial.contains("Keepalive: 2"), "{initial}");

    append_assist_line(
        &active,
        &AssistRecord {
            at: now,
            assist: Assist::ModelAlias {
                kind: rimz::ids::AgentKind::new_unchecked("codex"),
                login: "codex@default".parse().unwrap(),
                alias: "sol".into(),
                from: "gpt-6-sol".into(),
                to: "gpt-6.1-sol".into(),
            },
        },
    );

    out.clear();
    let before_tab = rimz::testkit::rotating_log_opens();
    state
        .apply_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &mut out)
        .unwrap();
    let tab_opens = rimz::testkit::rotating_log_opens() - before_tab;
    let tab_frame = strip_csi(std::str::from_utf8(&out).unwrap());

    out.clear();
    let before_resize = rimz::testkit::rotating_log_opens();
    state.repaint(&mut out).unwrap();
    let resize_opens = rimz::testkit::rotating_log_opens() - before_resize;
    let resize_frame = strip_csi(std::str::from_utf8(&out).unwrap());

    assert_eq!(
        (tab_opens, resize_opens),
        (0, 0),
        "repaints must open no assist log (tab={tab_opens}, resize={resize_opens})"
    );
    assert!(
        !tab_frame.contains("Model aliases:") && !resize_frame.contains("Model aliases:"),
        "repaints must not surface records appended since the last refresh:\n{tab_frame}\n---\n{resize_frame}"
    );

    out.clear();
    let before_err_refresh = rimz::testkit::rotating_log_opens();
    state
        .accept_refresh(Err(anyhow!("spending service unavailable")), &mut out)
        .unwrap();
    let err_refresh_opens = rimz::testkit::rotating_log_opens() - before_err_refresh;
    let err_frame = strip_csi(std::str::from_utf8(&out).unwrap());
    assert_eq!(
        err_refresh_opens, 1,
        "steady-state Err refresh after active append opens only active"
    );
    assert!(
        err_frame.contains("Model aliases: 1"),
        "Err refresh while holding a frame must surface appended assists:\n{err_frame}"
    );

    out.clear();
    let before_unchanged = rimz::testkit::rotating_log_opens();
    state.accept_refresh(Ok(fixture().0), &mut out).unwrap();
    let unchanged_opens = rimz::testkit::rotating_log_opens() - before_unchanged;
    assert_eq!(
        unchanged_opens, 0,
        "steady-state refresh on an unchanged log opens no files"
    );

    append_assist_line(
        &active,
        &AssistRecord {
            at: now,
            assist: Assist::PortForward {
                host: "dev-box".into(),
                remote: 3000,
                local: Some(3001),
                error: None,
            },
        },
    );
    out.clear();
    let before_ok_refresh = rimz::testkit::rotating_log_opens();
    state.accept_refresh(Ok(fixture().0), &mut out).unwrap();
    let ok_refresh_opens = rimz::testkit::rotating_log_opens() - before_ok_refresh;
    let ok_frame = strip_csi(std::str::from_utf8(&out).unwrap());
    assert_eq!(
        ok_refresh_opens, 1,
        "steady-state Ok refresh after active append opens only active"
    );
    assert!(
        ok_frame.contains("Port forwards: 1"),
        "Ok refresh must surface appended assists:\n{ok_frame}"
    );
}

#[test]
fn held_assists_rebuild_without_log_reads_when_window_starts_change() {
    let now = Timestamp::now();
    let mut zones: Vec<(&str, Timestamp)> = ["Etc/GMT+8", "UTC", "Etc/GMT-8"]
        .into_iter()
        .filter_map(|zone| {
            let start = Window::Today.assist_since(now, zone)?;
            let age = now.as_second() - start.as_second();
            ((4 * 3_600)..=(20 * 3_600))
                .contains(&age)
                .then_some((zone, start))
        })
        .collect();
    zones.sort_by_key(|(_, start)| *start);
    assert!(
        zones.len() >= 2,
        "at least two 8h-spaced fixed zones must be >=4h away from midnight: {zones:?}"
    );
    let (early_zone, early_start) = zones[0];
    let (late_zone, late_start) = zones[1];
    let record_at =
        Timestamp::from_second((early_start.as_second() + late_start.as_second()) / 2).unwrap();
    assert!(record_at >= early_start && record_at < late_start);

    let dir = tempfile::tempdir().unwrap();
    let active = rimz::harness::assist_log::log_path(dir.path());
    append_assist_line(&active, &keepalive_record(record_at));

    let stats_in = |zone: &str| {
        let mut stats = fixture().0;
        stats.timezone = zone.to_owned();
        stats
    };

    let mut state = HeldStats::new(false, panel_glyphs(), false, Window::Today, dir.path());
    let mut out = Vec::new();
    state
        .accept_refresh(Ok(stats_in(early_zone)), &mut out)
        .unwrap();
    let early_frame = strip_csi(std::str::from_utf8(&out).unwrap());
    assert!(
        early_frame.contains("Keepalive: 1"),
        "record must appear in Today under {early_zone}:\n{early_frame}"
    );

    out.clear();
    let before = rimz::testkit::rotating_log_opens();
    state
        .accept_refresh(Ok(stats_in(late_zone)), &mut out)
        .unwrap();
    let opens = rimz::testkit::rotating_log_opens() - before;
    let late_frame = strip_csi(std::str::from_utf8(&out).unwrap());
    assert_eq!(
        opens, 0,
        "window-start change on an unchanged log must rebuild rollups without reading the log"
    );
    assert!(
        !late_frame.contains("Keepalive:"),
        "record must leave Today under {late_zone}:\n{late_frame}"
    );

    out.clear();
    let before_tab = rimz::testkit::rotating_log_opens();
    state
        .apply_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &mut out)
        .unwrap();
    assert_eq!(rimz::testkit::rotating_log_opens() - before_tab, 0);
    let week_frame = strip_csi(std::str::from_utf8(&out).unwrap());
    assert!(
        week_frame.contains("Keepalive: 1"),
        "record must remain in 7 days under {late_zone}:\n{week_frame}"
    );
}

#[test]
fn tab_assists_rollup_matches_assist_stats_including_hibernate_hold_ties() {
    let now = Timestamp::from_second(TODAY * DAY_SECS + 15 * 3_600).unwrap();
    let hibernate = |at: Timestamp, hold: &str| AssistRecord {
        at,
        assist: Assist::Hibernate {
            kind: rimz::ids::AgentKind::new_unchecked("claude"),
            agent_id: rimz::ids::AgentSessionId::from("session-1"),
            label: "@coder".into(),
            idle_secs: 600,
            legacy_stage: false,
            hibernated: false,
            reclaimed_bytes: None,
            hold: Some(hold.to_owned()),
            error: None,
        },
    };
    let records = [
        hibernate(now - Duration::from_secs(10 * 86_400), "TenDaysAgo"),
        hibernate(now - Duration::from_secs(60), "EarlierToday"),
        hibernate(now, "TieFirst"),
        hibernate(now, "TieSecond"),
    ];
    let starts = TabAssists::window_starts(now, "UTC");
    let tab_assists = TabAssists::from_records(&records, starts);
    for (index, window) in Window::TABS.into_iter().enumerate() {
        let start = starts[index];
        let suffix: Vec<_> = records
            .iter()
            .filter(|record| start.is_none_or(|start| record.at >= start))
            .cloned()
            .collect();
        let expected = AssistStats::from_records(window.label(), suffix).rollup;
        assert_eq!(tab_assists.tabs[index], expected, "{window:?}");
        assert_eq!(
            tab_assists.tabs[index]
                .hibernate_holds
                .get("claude/session-1")
                .map(String::as_str),
            Some("TieSecond"),
            "{window:?}"
        );
    }
}
