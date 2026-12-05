use super::*;

fn lines(active: Window) -> Vec<String> {
    lines_at(active, None)
}

fn lines_at(active: Window, rows: Option<usize>) -> Vec<String> {
    let (stats, assists) = fixture();
    strip_ansi(&frame(&stats, &assists, active, 119, rows).text)
        .lines()
        .map(|line| line.strip_prefix("   ").unwrap_or(line).to_owned())
        .collect()
}

#[test]
fn spend_columns_match_the_mock() {
    let (stats, assists) = fixture();
    for cols in [
        60, 64, 70, 74, 75, 80, 99, 100, 103, 111, 112, 113, 119, 160,
    ] {
        for tab in Window::TABS {
            let output = frame(&stats, &assists, tab, cols, None).text;
            let text = strip_ansi(&output);
            assert!(
                text.lines().any(|line| line.contains("Subagents $")),
                "{cols} {tab:?}: {text}"
            );
            assert!(
                text.lines().any(|line| line.contains("Teams $")),
                "{cols} {tab:?}: {text}"
            );
            assert!(
                text.lines().any(|line| line.contains("Agents $")),
                "{cols} {tab:?}: {text}"
            );
            assert!(!text.contains("already counted"), "{cols} {tab:?}: {text}");
            assert!(!text.contains("Where it went"), "{cols} {tab:?}: {text}");
        }
    }
    let month = lines(Window::Month);
    for expected in [
        "Models                                                                                  HIT       TOK/S  TOKENS",
        "█ Opus 5.5       $9,371  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━  38%          96%          85   15.4B",
        "Teams $3,148 · roles since Oct 15            AGENT-TIME   Providers                                 HIT  SESSIONS",
        "● recon     $2,621  ━━━━━━━━━━━━━━━━━━━━━  83%   18h10m   █ Claude   $13,232  ━━━━━━━━━━━━━━━━━━━   96%       877",
        "Agents $904 · no owner $20,520                            Subagents $1,681",
        "● brainstormer     $266  ━━━━━━━━━━━━━━━━━━━━━━━━  29%    ● implementer    $1,060  ━━━━━━━━━━━━━━━━━━━━━━━━  63%",
    ] {
        assert!(
            month.iter().any(|line| line == expected),
            "missing mock row: {expected}\n{}",
            month.join("\n")
        );
    }
    let today = lines(Window::Today);
    assert!(today.iter().any(|line| line == "█ Opus 5.5         $688  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━  67%          97%          88    1.3B"));
}

#[test]
fn provider_and_role_columns_match_the_mock() {
    let month = lines(Window::Month);
    assert!(
        !month.iter().any(|line| line.contains("Where it went")),
        "{}",
        month.join("\n")
    );
    let band1_start = month
        .iter()
        .position(|line| line.starts_with("Teams $"))
        .unwrap();
    assert_eq!(
        month[band1_start..]
            .iter()
            .take_while(|line| !line.is_empty())
            .count(),
        5,
        "header plus 4 teams beside 3 providers:\n{}",
        month.join("\n")
    );
    for expected in [
        "Teams $3,148 · roles since Oct 15            AGENT-TIME   Providers                                 HIT  SESSIONS",
        "● recon     $2,621  ━━━━━━━━━━━━━━━━━━━━━  83%   18h10m   █ Claude   $13,232  ━━━━━━━━━━━━━━━━━━━   96%       877",
        "● forge       $414  ━━━                    13%    2h40m   █ Codex    $11,340  ━━━━━━━━━━━━━━━━      97%     5,995",
        "● spot         $69  ━                       2%      29m   █ Pi           <$1                          –         1",
        "● mill         $44                          1%    1h11m",
    ] {
        assert!(
            month.iter().any(|line| line == expected),
            "missing band1 row: {expected}\n{}",
            month.join("\n")
        );
    }
    let today = lines(Window::Today);
    let today_teams = today
        .iter()
        .find(|line| line.starts_with("Teams $"))
        .unwrap();
    assert!(!today_teams.contains("roles since"), "{today_teams}");
    assert!(today.iter().any(|line| line.contains("█ Claude")
        && line.contains("$691")
        && line.contains("97%")
        && line.ends_with("42")));
    assert!(today.iter().any(|line| line.contains("█ Codex")
        && line.contains("$334")
        && line.contains("97%")
        && line.ends_with("348")));
}

#[test]
fn heatmap_columns_match_the_mock() {
    let month = lines(Window::Month);
    assert!(
        month.iter().any(|line| line.starts_with("   Mon ")),
        "weekday label and cells must retain the mock gutter"
    );
    let key = month
        .iter()
        .find(|line| line.contains("active days since"))
        .unwrap();
    assert_eq!(display_width(&key[..key.find("66 active").unwrap()]), 40);
    assert!(
        key.ends_with("66 active days since Oct 27 2025 · streak 65 days · busiest Oct 22"),
        "{key}"
    );
    let months = month
        .iter()
        .find(|line| line.contains("Nov") && line.contains("Dec"))
        .unwrap();
    assert_eq!(display_width(&months[..months.find("Nov").unwrap()]), 9);
}

#[test]
fn avg_line_matches_the_mock_row() {
    let (stats, assists) = fixture();
    assert!(
        frame(&stats, &assists, Window::Month, 119, None)
            .text
            .contains(&render::paint(render::palette::faint(), " $819 ┼ "))
    );
    for (rows, offset, height) in [(None, 2, 7), (Some(54), 1, 7)] {
        let month = lines_at(Window::Month, rows);
        let start = month
            .iter()
            .position(|line| line.starts_with("Spend per day"))
            .unwrap();
        let plot = &month[start + offset..start + offset + height];
        assert!(plot[0].contains("$1.5k"), "{}", month.join("\n"));
        assert!(plot[3].contains("$819 ┼"), "{}", month.join("\n"));
        assert!(!plot.iter().any(|line| line.contains("$750")));
    }
    let short = lines_at(Window::Month, Some(40));
    let start = short
        .iter()
        .position(|line| line.starts_with("Spend per day"))
        .unwrap();
    let plot = &short[start + 1..start + 3];
    assert!(
        plot.iter().any(|line| line.contains("$819 ┼")),
        "{}",
        short.join("\n")
    );
}

#[test]
fn week_avg_axis_keeps_its_label() {
    let captions = [None, Some(40)].map(|rows| {
        lines_at(Window::Week, rows)
            .iter()
            .find(|line| line.contains("$748"))
            .unwrap()
            .split_once('┼')
            .unwrap()
            .0
            .trim()
            .to_owned()
    });
    assert_eq!(captions, ["$748"; 2]);
}

#[test]
fn dashboard_order_footer_and_vertical_center_are_tab_independent() {
    let (stats, assists) = fixture();
    let full = Window::TABS.map(|tab| strip_ansi(&frame(&stats, &assists, tab, 119, None).text));
    let tallest = full.iter().map(|text| text.lines().count()).max().unwrap();
    let padded = Window::TABS
        .map(|tab| strip_ansi(&frame(&stats, &assists, tab, 119, Some(tallest + 12)).text));
    assert_eq!(
        padded
            .each_ref()
            .map(|text| text.lines().take_while(|line| line.is_empty()).count()),
        [6; 4]
    );
    let summaries = full
        .each_ref()
        .map(|text| text.lines().find(|line| line.contains("Less")).unwrap());
    assert!(summaries.iter().all(|line| *line == summaries[0]));
    for text in full {
        assert!(!text.starts_with('\n'), "unknown rows must not pad: {text}");
        assert!(
            text.find("Token activity").unwrap() < text.find("[ ").unwrap(),
            "{text}"
        );
        assert!(
            text.find("[ ").unwrap() < text.find("Spend per").unwrap(),
            "{text}"
        );
        let teams = text
            .lines()
            .position(|line| line.trim_start().starts_with("Teams "))
            .unwrap();
        let agents = text
            .lines()
            .position(|line| line.trim_start().starts_with("Agents "))
            .unwrap();
        assert!(teams < agents, "{text}");
    }
}

#[test]
fn dashboard_heatmap_footer_counts_only_the_drawn_span_on_narrow_frames() {
    let (mut stats, assists) = fixture();
    let january = "2026-01-17T00:00:00Z"
        .parse::<Timestamp>()
        .unwrap()
        .as_second()
        / DAY_SECS;
    let summaries = [january, TODAY].map(|today| {
        let start = panel::week_start(today) - (weeks_for_terminal(62) as i64 - 1) * 7;
        stats.by_day = BTreeMap::from([
            (start - 1, day(100, 1.0)),
            (start, day(2, 1.0)),
            (today, day(1, 1.0)),
        ]);
        Window::TABS.map(|tab| {
            let output = strip_ansi(
                &Dashboard {
                    stats: &stats,
                    assists: &assists,
                    today,
                    dollars: false,
                    glyphs: &panel_glyphs(),
                    hold: false,
                    color: true,
                }
                .frame(tab, 62, None)
                .text,
            );
            output
                .lines()
                .skip_while(|line| !line.contains("active days since"))
                .take_while(|line| !line.trim().is_empty())
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(" ")
        })
    });
    assert_eq!(
        summaries,
        [
            Window::TABS.map(|_| {
                "2 active days since Jul 7 2025 · streak 1 day · busiest Jul 7 2025".to_owned()
            }),
            Window::TABS
                .map(|_| "2 active days since Apr 13 · streak 1 day · busiest Apr 13".to_owned()),
        ]
    );
}

#[test]
fn dashboard_hint_survives_body_truncation_and_respects_hold() {
    let (stats, assists) = fixture();
    let outputs = [false, true].map(|hold| {
        (1..=12)
            .map(|rows| {
                let output = Dashboard {
                    stats: &stats,
                    assists: &assists,
                    today: TODAY,
                    dollars: false,
                    glyphs: &panel_glyphs(),
                    hold,
                    color: true,
                }
                .frame(Window::Today, 119, Some(rows))
                .text;
                strip_ansi(&output)
                    .lines()
                    .last()
                    .unwrap_or("")
                    .trim()
                    .to_owned()
            })
            .collect::<Vec<_>>()
    });
    for (hold, lines) in [false, true].into_iter().zip(outputs) {
        let expected = if hold {
            "←/→ range · t/w/m/y jump · r reload"
        } else {
            "←/→ range · t/w/m/y jump · r reload · q quit"
        };
        assert!(
            lines
                .iter()
                .all(|line| line.ends_with(expected) && (!hold || !line.contains("q quit"))),
            "{hold}: {lines:?}"
        );
    }
    let empty_assists = TabAssists::default();
    let plain_hint = strip_ansi(&frame(&stats, &empty_assists, Window::Today, 119, Some(6)).text)
        .lines()
        .last()
        .unwrap_or("")
        .trim()
        .to_owned();
    assert_eq!(plain_hint, "←/→ range · t/w/m/y jump · r reload · q quit");
}

#[test]
fn dashboard_ladder_sheds_assists_blanks_lists_plot_wordmark_heatmap_then_bands() {
    let (stats, assists) = capped_fixture();
    let mut previous = [true; 13];
    let mut lost = Vec::new();
    for rows in (10..=90).rev() {
        let output = strip_ansi(&frame(&stats, &assists, Window::Month, 103, Some(rows)).text);
        let lines: Vec<_> = output.lines().collect();
        let title_blank = lines
            .iter()
            .position(|line| line.starts_with("Spend per"))
            .is_some_and(|index| lines.get(index + 1).is_some_and(|line| line.is_empty()));
        let plot_rows = lines
            .iter()
            .filter(|line| line.contains(['┤', '┼']))
            .count();
        let current = [
            output.contains("Stall notice:"),
            title_blank,
            output.contains("prompter"),
            output.contains("mill"),
            output.contains("sweeper"),
            output.contains("Antigravity"),
            output.contains("Sol 6.1"),
            plot_rows >= 7,
            plot_rows >= 4,
            output.contains("██████╗"),
            output.contains("Token activity"),
            lines
                .iter()
                .any(|line| line.trim_start().starts_with("Agents $")),
            output.contains("AGENT-TIME"),
        ];
        for index in 0..current.len() {
            if previous[index] && !current[index] {
                lost.push((index, rows));
            }
        }
        if rows >= 17 {
            assert!(
                output.contains(TAGLINE),
                "wordmark (big or one-line) never drops at {rows}:\n{output}"
            );
            assert!(output.contains("[ "), "rail never drops at {rows}");
            assert!(output.contains("Spend per"), "chart never drops at {rows}");
            assert!(output.contains("Models"), "Models never drops at {rows}");
            assert!(
                output.contains("r reload · q quit"),
                "hint never drops at {rows}"
            );
        }
        previous = current;
    }
    let indices: Vec<_> = lost.iter().map(|(index, _)| *index).collect();
    assert_eq!(
        indices,
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
        "{lost:?}"
    );
    assert!(
        lost.windows(2).all(|pair| pair[0].1 > pair[1].1),
        "each ladder step must drop at a distinct height: {lost:?}"
    );
}

#[test]
fn dashboard_titles_and_role_marks_use_content_and_group_tones() {
    let (stats, assists) = fixture();
    let output = frame(&stats, &assists, Window::Month, 119, None).text;
    for title in [
        "Token activity",
        "Spend per day · last 30 days",
        "Models",
        "Providers",
        "Teams",
        "Agents",
        "Subagents",
        "Assists",
    ] {
        assert!(
            output.contains(&format!("{}{title}", render::palette::body().bold())),
            "{title}: {output}"
        );
    }
    assert!(
        !output.contains(&render::palette::header().to_string()),
        "{output}"
    );
    for (name, style) in [
        ("recon", render::palette::accent()),
        ("brainstormer", render::palette::meta()),
        ("implementer", render::palette::cool()),
    ] {
        let row = output.lines().find(|line| line.contains(name)).unwrap();
        assert!(row.contains(&render::paint(style, "●")), "{row}");
        assert!(
            row.contains(&render::paint(render::palette::body(), name)),
            "{row}"
        );
        assert!(row.contains(&style.to_string()), "{row}");
    }
}

#[test]
fn dashboard_teams_keep_agent_time_gutters_and_omit_msgs_and_tokens() {
    let (mut stats, assists) = fixture();
    for (active_secs, label) in [
        (45 * 86_400 + 16 * 3_600, "45d16h"),
        (1_234 * 86_400 + 2 * 3_600, "1234d02h"),
        (0, "0s"),
    ] {
        let role = stats
            .teams
            .get_mut("recon")
            .unwrap()
            .values_mut()
            .next()
            .unwrap();
        role.effort.month.active_ms = active_secs * 1_000;
        role.effort.month.from_user = 62;
        role.effort.month.from_teammates = 489;
        let output = strip_ansi(&frame(&stats, &assists, Window::Month, 103, None).text);
        let row = output.lines().find(|line| line.contains("recon")).unwrap();
        assert!(row.contains(&format!("  {label}")), "{row}");
        assert!(
            !row.contains("551"),
            "MSGS dropped from dashboard Teams: {row}"
        );
        let header = output
            .lines()
            .find(|line| line.contains("AGENT-TIME"))
            .unwrap();
        assert!(!header.contains("MSGS"), "{header}");
        assert!(!header.contains("TOKENS"), "{header}");
    }
}

#[test]
fn chart_labels_match_the_mock_columns() {
    let month = lines(Window::Month);
    let axis = month.iter().find(|line| line.contains("└─")).unwrap();
    assert_eq!(display_width(&axis[..axis.find("today").unwrap()]), 92);
    let average = month.iter().find(|line| line.contains("$819 ┼")).unwrap();
    assert_eq!(display_width(&average[..average.find('$').unwrap()]), 1);
    assert_eq!(display_width(&average[..average.find('┼').unwrap()]), 6);
    assert!(average.ends_with("██"), "{average}");
    assert_eq!(display_width(average), 97);
    let week = lines(Window::Week);
    let axis_row = week.iter().position(|line| line.contains("└─")).unwrap();
    let bottom = &week[axis_row - 1];
    let last_bar = display_width(&bottom[..bottom.rfind(" █").unwrap() + 1]);
    let axis = &week[axis_row];
    assert_eq!(
        display_width(&axis[..axis.find("today").unwrap()]),
        last_bar,
        "a label narrower than its bar sits under that bar: {axis}"
    );
    assert!(axis.contains("Oct 22"), "{axis}");
}

#[test]
fn narrow_week_axis_separates_dates_and_keeps_today_under_its_bar() {
    let (stats, assists) = fixture();
    let axes = [62, 70].map(|width| {
        let output = strip_ansi(&frame(&stats, &assists, Window::Week, width, None).text);
        let lines: Vec<_> = output.lines().collect();
        let row = lines.iter().position(|line| line.contains("└─")).unwrap();
        let bottom = lines[row - 1];
        let axis = lines[row];
        let today = display_width(&axis[..axis.find("today").unwrap()]);
        let bar_start = display_width(&bottom[..bottom.rfind(" █").unwrap() + 1]);
        let bar_end = display_width(bottom);
        (
            axis.split_once("└─").unwrap().1.to_owned(),
            today < bar_end && today + "today".len() > bar_start,
        )
    });
    assert_eq!(
        axes,
        [
            (
                "Oct 17 Oct 18 Oct 19 Oct 20 Oct 21        today".to_owned(),
                true
            ),
            (
                "Oct 17   Oct 18   Oct 19   Oct 20   Oct 21   Oct 22   today".to_owned(),
                true
            ),
        ]
    );
}
