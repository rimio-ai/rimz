use super::*;
use crate::agents::AgentUsageSummary;
use crate::agents::context::reading::ContextFill;
use crate::config::GlyphRole;
use crate::sidebar_pane::pixel::meter::MeterRaster;
use crate::sidebar_pane::render::PresentationToggles;
use crate::sidebar_pane::render::theme::Component;
use crate::store::snapshot::CacheClock;
use ratatui::text::Span;

fn cache_meter_snapshot(quiet_secs: u64, cache: Option<CacheClock>) -> SidebarSnapshot {
    cache_meter_snapshot_with_gap(quiet_secs, cache, false)
}

fn cache_meter_snapshot_with_gap(
    quiet_secs: u64,
    cache: Option<CacheClock>,
    compacted: bool,
) -> SidebarSnapshot {
    let mut parent = agent(
        "parent",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("index docs"),
    );
    let mut context = claude_context(fixed_now());
    context.tokens = Some(
        AgentTokenUsage::from_call_split(Some(5_000), Some(15_000), Some(20_000), None)
            .with_context_window(Some(100_000)),
    );
    parent.context = Some(context);
    parent.last_activity = fixed_now() - Duration::from_secs(quiet_secs);
    parent.last_seen = parent.last_activity;
    parent.compacted_awaiting_prompt = compacted.then_some(parent.last_activity);
    let mut snapshot = snapshot_with(vec![parent]);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap()
    .cache = cache;
    snapshot
}

fn half_hour_cache() -> CacheClock {
    CacheClock {
        ceiling_secs: 1800,
        last_request_at: None,
        warm_until: None,
        rewarm_cost_usd: None,
        recorded: false,
        assumed: false,
    }
}

fn empty_cache_snapshot(
    quiet_secs: u64,
    cache: Option<CacheClock>,
    measured: bool,
) -> SidebarSnapshot {
    let mut snapshot = cache_meter_snapshot(quiet_secs, cache);
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.context.as_mut().unwrap().tokens =
        measured.then_some(AgentTokenUsage::from_tokens(0).with_context_window(Some(100_000)));
    snapshot
}

#[test]
fn compaction_gap_hides_cache_guidance_at_every_density_and_tier() {
    let theme = Theme::fixed(false);
    for density in [
        crate::config::CardDensityMode::Auto,
        crate::config::CardDensityMode::Expanded,
        crate::config::CardDensityMode::Compact,
    ] {
        for (quiet, notice) in [(40 * 60, "expired"), (20 * 60, "expires in")] {
            let cache = Some(CacheClock {
                rewarm_cost_usd: Some(0.45),
                ..half_hour_cache()
            });
            let mut ordinary = cache_meter_snapshot(quiet, cache);
            ordinary.theme.display.card_density = density;
            let mut gap = cache_meter_snapshot_with_gap(quiet, cache, true);
            gap.theme.display.card_density = density;
            for width in [32, 45, 46, 47, 58] {
                let ordinary =
                    line_texts(&group_lines_at_width(&ordinary, &theme, 0, width)).join("\n");
                assert!(ordinary.contains(notice), "width {width}: {ordinary}");
                let gap = line_texts(&group_lines_at_width(&gap, &theme, 0, width)).join("\n");
                assert!(!gap.contains("expire"), "width {width}: {gap}");
                assert!(!gap.contains("$0.45"), "width {width}: {gap}");
            }
        }
    }
}

#[test]
fn compaction_gap_hides_age_even_during_a_hold() {
    let theme = Theme::fixed(false);
    for unmeasured in [false, true] {
        for held in [false, true] {
            let mut snapshot = cache_meter_snapshot_with_gap(
                40 * 60,
                Some(CacheClock {
                    warm_until: held.then_some(fixed_now() + Duration::from_secs(600)),
                    ..half_hour_cache()
                }),
                true,
            );
            let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
            card.compacted_unmeasured = unmeasured;
            if unmeasured {
                let tokens = card.context.as_mut().unwrap().tokens.as_mut().unwrap();
                *tokens = AgentTokenUsage::default()
                    .with_context_window(tokens.context_window_size)
                    .with_session_usage(tokens.session_usage.clone());
                card.usage.write_reading(
                    crate::agents::context::reading::ContextReading::occupancy_only(
                        crate::agents::context::reading::Occupancy::tokens(40_000),
                        crate::agents::context::reading::OccupancyMeasure::ProviderFigure,
                        fixed_now(),
                    )
                    .with_companion_percent(40.0),
                );
            }
            for width in [32, 45, 46, 47, 58] {
                let lines = group_lines_at_width(&snapshot, &theme, 0, width);
                let text = line_texts(&lines).join("\n");
                assert!(!text.contains("40m"), "width {width}, held {held}: {text}");
                if unmeasured && width < 46 {
                    let meter = lines
                        .iter()
                        .find(|line| {
                            line.to_string()
                                .contains(theme.glyph(GlyphRole::MeterCompacted))
                        })
                        .unwrap();
                    let reference = cache_meter_snapshot(40 * 60, None);
                    let reference = group_lines_at_width(&reference, &theme, 0, width);
                    let reference = reference
                        .iter()
                        .find(|line| {
                            line.to_string()
                                .contains(theme.glyph(GlyphRole::MeterContextFull))
                        })
                        .unwrap();
                    let percent_column = |line: &Line<'_>| {
                        line.to_string().chars().position(|ch| ch == '%').unwrap()
                    };
                    assert_eq!(
                        percent_column(meter),
                        percent_column(reference),
                        "a no-cache gap gives the age slot back to the bar"
                    );
                }
            }
        }
    }
}

#[test]
fn compaction_gap_mutes_the_stale_identity_age() {
    let theme = Theme::fixed(false);
    for minutes in [20, 40, 80] {
        let mut snapshot = cache_meter_snapshot_with_gap(
            80 * 60,
            Some(CacheClock {
                last_request_at: Some(fixed_now() - Duration::from_secs(minutes * 60)),
                ..half_hour_cache()
            }),
            true,
        );
        snapshot.theme.display.stale_after_secs = 600;
        for width in [32, 45, 46, 47, 58] {
            let lines = group_lines_at_width(&snapshot, &theme, usize::MAX, width);
            let age = if minutes == 80 {
                "1h".to_owned()
            } else {
                format!("{minutes}m")
            };
            let identity_age = lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content.trim() == age)
                .expect("the stale identity age keeps the later cache-request anchor");
            assert_eq!(identity_age.style.fg, theme.muted().fg, "width {width}");
        }
    }
}

#[test]
fn measured_compaction_gap_keeps_its_segmented_fill_past_the_cache_ceiling() {
    let theme = Theme::fixed(false);
    let snapshot = cache_meter_snapshot_with_gap(40 * 60, Some(half_hour_cache()), true);
    assert!(
        !snapshot
            .rows()
            .next()
            .unwrap()
            .as_agent()
            .unwrap()
            .compacted_unmeasured
    );
    let meter = cache_meter_line(&snapshot, &theme);
    assert!(
        meter
            .spans
            .iter()
            .all(|span| span.style.fg != Some(theme.component(Component::CacheExpired))),
        "{meter:?}"
    );
    let reference = cache_meter_line(&cache_meter_snapshot(40 * 60, None), &theme);
    assert_eq!(meter_fill(&meter), meter_fill(&reference));
}

#[test]
fn long_cache_lifetime_warns_only_in_the_last_hour() {
    let theme = Theme::fixed(false);
    let twelve_hours = CacheClock {
        ceiling_secs: 43_200,
        ..half_hour_cache()
    };
    for (remaining, notice) in [
        (6 * 3_600 - 1, None),
        (3_600, None),
        (3_599, Some("expires in 60m")),
        (8 * 60, Some("expires in 8m")),
    ] {
        let snapshot = cache_meter_snapshot(43_200 - remaining, Some(twelve_hours));
        let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 47)).join("\n");
        match notice {
            Some(notice) => assert!(text.contains(notice), "{remaining}s left: {text}"),
            None => assert!(!text.contains("expires in"), "{remaining}s left: {text}"),
        }
    }
}

#[test]
fn selected_cache_line_counts_down_and_estimates_expiry_at_the_tier_boundary() {
    let theme = Theme::fixed(false);
    for width in [45, 46, 47] {
        let wide = width >= 46;
        for (quiet, minutes) in [(15 * 60 + 1, 15), (22 * 60 + 1, 8), (29 * 60 + 59, 1)] {
            let snapshot = cache_meter_snapshot(quiet, Some(half_hour_cache()));
            let lines = group_lines_at_width(&snapshot, &theme, 0, width);
            let cache = lines
                .iter()
                .find(|line| line.to_string().contains("expires in"))
                .expect("selected closing cache line");
            let expected = if wide {
                format!("◷ cache expires in {minutes}m")
            } else {
                format!("◷ expires in {minutes}m")
            };
            assert!(cache.to_string().contains(&expected), "{cache}");
            let clock_style = lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| {
                    span.content.contains("15m")
                        || span.content.contains("29m")
                        || span.content.contains("22m")
                })
                .unwrap()
                .style;
            assert_eq!(
                cache
                    .spans
                    .iter()
                    .find(|span| span.content.contains("expires"))
                    .unwrap()
                    .style,
                clock_style
            );
        }
        for estimate in [Some(1.44), Some(0.0049), None] {
            let cache: CacheClock = serde_json::from_value(
                serde_json::json!({"ceiling_secs": 1800, "rewarm_cost_usd": estimate}),
            )
            .unwrap();
            let snapshot = cache_meter_snapshot(1800, Some(cache));
            let lines = group_lines_at_width(&snapshot, &theme, 0, width);
            let cache_line = lines
                .iter()
                .find(|line| line.to_string().contains("expired"))
                .expect("selected expired cache line");
            assert_eq!(
                cache_line
                    .spans
                    .iter()
                    .find(|span| span.content.contains("expired"))
                    .unwrap()
                    .style
                    .fg,
                Some(theme.component(Component::CacheExpired))
            );
            if estimate == Some(1.44) {
                assert_eq!(
                    cache_line
                        .spans
                        .iter()
                        .find(|span| span.content.contains("~$"))
                        .unwrap()
                        .style
                        .fg,
                    Some(theme.component(Component::CacheWrite))
                );
                assert_eq!(
                    cache_line
                        .spans
                        .iter()
                        .find(|span| span.content.contains('·'))
                        .unwrap()
                        .style
                        .fg,
                    theme.muted().fg
                );
            }
            let stats_at = lines
                .iter()
                .position(|line| line.to_string().contains('▤'))
                .unwrap();
            let cache_at = lines
                .iter()
                .position(|line| line.to_string().contains("expired"))
                .unwrap();
            assert!(stats_at < cache_at, "cache guidance follows stats");
            let text = cache_line.to_string();
            let expected = if wide {
                "◉ cache expired"
            } else {
                "◉ expired"
            };
            assert!(text.contains(expected), "{text}");
            assert_eq!(text.contains("◍ ~$1.40"), estimate == Some(1.44), "{text}");
            assert_eq!(
                text.contains("to re-warm"),
                wide && estimate == Some(1.44),
                "{text}"
            );
        }
    }
}

#[test]
fn assumed_cache_clock_stays_muted_inside_the_hour_then_expires_with_rewarm_cost() {
    let theme = truecolor_sidebar_theme();
    let assumed = CacheClock {
        ceiling_secs: 3600,
        rewarm_cost_usd: Some(1.44),
        assumed: true,
        ..half_hour_cache()
    };
    let warm_reference = cache_meter_line(&cache_meter_snapshot(20 * 60, None), &theme);

    // Inside the hour (including inside what would be the closing band): muted pin,
    // normal meter composition, and no cache line at any width.
    for quiet in [10 * 60, 40 * 60, 3599] {
        let snapshot = cache_meter_snapshot(quiet, Some(assumed));
        let meter = cache_meter_line(&snapshot, &theme);
        assert_eq!(meter_fill(&meter), meter_fill(&warm_reference), "{quiet}s");
        let pin = meter
            .spans
            .iter()
            .find(|span| {
                ['◔', '◑', '◕', '●']
                    .iter()
                    .any(|face| span.content.contains(*face))
            })
            .unwrap();
        assert_eq!(pin.style, theme.muted(), "{quiet}s");
        for width in [45, 46, 54] {
            let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width)).join("\n");
            assert!(!text.contains("expire"), "{quiet}s width {width}: {text}");
            assert!(!text.contains("re-warm"), "{quiet}s width {width}: {text}");
        }
    }

    // Even a recorded assumed clock in its last minute (or carrying warm_until) never
    // counts seconds or draws a countdown line.
    let at = |stamp: &str| stamp.parse::<Timestamp>().unwrap();
    let request = at("2026-11-11T15:44:52.830Z");
    let mut recorded_assumed = cache_meter_snapshot(
        0,
        Some(CacheClock {
            ceiling_secs: 3600,
            last_request_at: Some(request),
            warm_until: Some(at("2026-11-11T17:00:00Z")),
            rewarm_cost_usd: Some(1.44),
            recorded: true,
            assumed: true,
        }),
    );
    recorded_assumed.now = at("2026-11-11T16:44:10Z");
    let text = line_texts(&group_lines_at_width(&recorded_assumed, &theme, 0, 54)).join("\n");
    assert!(
        !text.contains("expires in") && !text.contains("43s") && !text.contains("expired"),
        "recorded assumed clock inside its last minute draws no countdown: {text}"
    );

    // At and past the hour: expired meter, expired pin, and expired cache line with
    // re-warm cost wherever the cache line shows; compact/stale cards change tone only.
    for width in [45, 46, 54] {
        let wide = width >= 46;
        let snapshot = cache_meter_snapshot(3600, Some(assumed));
        let lines = group_lines_at_width(&snapshot, &theme, 0, width);
        let text = line_texts(&lines).join("\n");
        let expected_line = if wide {
            "◉ cache expired · ◍ ~$1.40 to re-warm"
        } else {
            "◉ expired · ◍ ~$1.40"
        };
        assert!(text.contains(expected_line), "width {width}: {text}");
        let meter = cache_meter_line(&snapshot, &theme);
        assert_expired_meter(&meter, &theme);
    }

    // Compact unselected and stale cards show tone only, no cache line.
    let mut stale = cache_meter_snapshot(25 * 3600, Some(assumed));
    stale.theme.display.stale_after_secs = 600;
    let row = stale.rows_mut().next().unwrap();
    row.unread = false;
    let stale_lines = group_lines_at_width(&stale, &theme, usize::MAX, 54);
    let stale_text = line_texts(&stale_lines).join("\n");
    assert!(!stale_text.contains("cache expired"), "{stale_text}");
    let stale_age = stale_lines
        .iter()
        .flat_map(|line| &line.spans)
        .find(|span| span.content.trim() == "1d")
        .expect("stale age span");
    assert_eq!(
        stale_age.style.fg,
        Some(theme.component(Component::CacheExpired))
    );

    // NoCache (compaction gap) keeps precedence over an assumed clock past the hour.
    let gap = cache_meter_snapshot_with_gap(4000, Some(assumed), true);
    let gap_text = line_texts(&group_lines_at_width(&gap, &theme, 0, 54)).join("\n");
    assert!(!gap_text.contains("expired"), "{gap_text}");
    assert!(!gap_text.contains("$1.40"), "{gap_text}");
}

#[test]
fn incident_cache_line_counts_seconds_only_from_a_recorded_request() {
    let theme = Theme::fixed(false);
    let at = |stamp: &str| stamp.parse::<Timestamp>().unwrap();
    let request = at("2026-11-11T15:44:52.830Z");
    let turn_end = at("2026-11-11T15:45:27.992Z");
    for (recorded, held) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut snapshot = cache_meter_snapshot(
            0,
            Some(CacheClock {
                ceiling_secs: 3600,
                last_request_at: Some(request),
                warm_until: held.then(|| at("2026-11-11T17:00:00Z")),
                recorded,
                ..half_hour_cache()
            }),
        );
        let row = snapshot.rows_mut().next().unwrap();
        row.last_activity = turn_end;
        row.as_agent_mut().unwrap().own_last_activity = Some(turn_end);
        for (now, expected) in [
            (
                "2026-11-11T16:44:10Z",
                if recorded {
                    Some("expires in 43s")
                } else if held {
                    None
                } else {
                    Some("expires in 1m")
                },
            ),
            (
                "2026-11-11T16:44:52.829Z",
                if recorded {
                    Some("expires in 1s")
                } else if held {
                    None
                } else {
                    Some("expires in 1m")
                },
            ),
            ("2026-11-11T16:44:53Z", (!held).then_some("cache expired")),
        ] {
            snapshot.now = at(now);
            let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 47)).join("\n");
            match expected {
                Some(expected) => {
                    assert!(
                        text.contains(expected),
                        "{recorded}/{held} at {now}: {text}"
                    );
                }
                None => assert!(
                    !text.contains("expire"),
                    "{recorded}/{held} at {now}: {text}"
                ),
            }
        }
    }
}

#[test]
fn cache_line_follows_held_stats_and_stays_absent_outside_expiry() {
    let theme = Theme::fixed(false);
    let held = CacheClock {
        warm_until: Some(fixed_now() + Duration::from_secs(600)),
        ..half_hour_cache()
    };
    for cache in [None, Some(held), Some(half_hour_cache())] {
        let snapshot = cache_meter_snapshot(600, cache);
        let text = line_texts(&group_lines(&snapshot, &theme, 0)).join("\n");
        assert!(
            !text.contains("expired") && !text.contains("expires in"),
            "{text}"
        );
    }
    for density in [
        crate::config::CardDensityMode::Auto,
        crate::config::CardDensityMode::Expanded,
        crate::config::CardDensityMode::Compact,
    ] {
        for (quiet, notice) in [(22 * 60 + 1, "expires in 8m"), (1801, "expired")] {
            let mut snapshot = cache_meter_snapshot(quiet, Some(half_hour_cache()));
            snapshot.theme.display.card_density = density;
            let rolls = CostRolls::default();
            let mut ctx = test_row_ctx(&snapshot, &theme, 54, usize::MAX, 0, &rolls);
            let held = [snapshot.rows().next().unwrap().id.clone()].into();
            ctx.held_expansions = &held;
            let text = line_texts(
                &worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None).lines,
            )
            .join("\n");
            assert!(text.contains('▤'), "held cards still have stats");
            assert!(
                text.contains(notice),
                "held cards keep cache guidance: {text}"
            );
            let text = line_texts(&group_lines(&snapshot, &theme, usize::MAX)).join("\n");
            assert_eq!(
                text.contains(notice),
                density == crate::config::CardDensityMode::Expanded,
                "unselected: {text}"
            );
        }
    }
}

#[test]
fn cache_line_follows_teammate_stats_at_expanded_density() {
    let theme = Theme::fixed(false);
    for density in [
        crate::config::CardDensityMode::Auto,
        crate::config::CardDensityMode::Expanded,
        crate::config::CardDensityMode::Compact,
    ] {
        for (quiet, notice) in [(22 * 60 + 1, "expires in 8m"), (1801, "expired")] {
            let mut snapshot = cache_meter_snapshot(quiet, Some(half_hour_cache()));
            snapshot.theme.display.card_density = density;
            let row = snapshot.rows_mut().next().unwrap();
            row.as_agent_mut().unwrap().team = Some("crew".into());
            let mut teammate = row.clone();
            teammate.id = "teammate".into();
            teammate.as_agent_mut().unwrap().cache = None;
            std::sync::Arc::make_mut(
                &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
            )
            .push(teammate);
            let text = line_texts(&group_lines(&snapshot, &theme, 1)).join("\n");
            assert_eq!(
                text.contains(notice),
                density == crate::config::CardDensityMode::Expanded,
                "teammate cache guidance follows stats: {text}"
            );
        }
    }
}

fn cache_meter_line(snapshot: &SidebarSnapshot, theme: &Theme) -> Line<'static> {
    group_lines(snapshot, theme, usize::MAX)
        .into_iter()
        .find(|line| {
            line.to_string()
                .contains(theme.glyph(GlyphRole::MeterContextFull))
                || line
                    .to_string()
                    .contains(theme.glyph(GlyphRole::MeterContextEmpty))
        })
        .expect("the card's context meter")
}

#[test]
fn resting_meters_reserve_one_age_slot_at_the_wide_tier() {
    let agents = (0..3)
        .map(|i| {
            let mut card = agent(
                &format!("card-{i}"),
                "claude",
                AgentStatus::Running,
                Some("/repo/main"),
                Some("main"),
                Some("work"),
            );
            card.context = Some(claude_context(fixed_now()));
            card
        })
        .collect();
    let mut snapshot = snapshot_with(agents);
    for (i, row) in snapshot.rows_mut().enumerate() {
        row.as_agent_mut().unwrap().own_last_activity =
            Some(fixed_now() - Duration::from_secs(if i < 2 { 420 } else { 0 }));
    }
    let theme = Theme::fixed(false);
    let rolls = CostRolls::default();
    for width in [45, 46, 47, 63] {
        let ctx = test_row_ctx(&snapshot, &theme, width, 0, 0, &rolls);
        let lines = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None).lines;
        let meters = lines
            .iter()
            .filter(|line| line.to_string().contains('▣'))
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert_eq!(meters.len(), 3);
        for meter in &meters[1..] {
            let percent = meter.chars().position(|ch| ch == '%').unwrap();
            assert_eq!(percent, width - if width >= 46 { 8 } else { 2 }, "{meter}");
            let bar_start = meter.chars().position(|ch| ch == '▣').unwrap() + 2;
            assert_eq!(
                percent - 5 - bar_start,
                width - 2 - if width >= 46 { 16 } else { 10 }
            );
        }
        let stats = lines
            .iter()
            .map(ToString::to_string)
            .filter(|line| line.contains('▤'))
            .collect::<Vec<_>>();
        assert_eq!(stats.len(), 1, "only the selected card has stats");
        assert_eq!(
            stats[0].contains("◔  7m"),
            width < 46,
            "below the wide tier the stats line pins the age: {}",
            stats[0]
        );
        assert_eq!(meters[0].contains("◔  7m"), width >= 46, "{}", meters[0]);
        if width >= 46 {
            assert!(meters[1].contains(" ◔  7m"), "{}", meters[1]);
            assert!(meters[2].ends_with("      🮇"), "{}", meters[2]);
        } else {
            assert!(!meters[1].contains('◔'));
        }
    }
}

fn assert_expired_meter(line: &Line<'_>, theme: &Theme) {
    let filled = line
        .spans
        .iter()
        .filter(|span| {
            span.content
                .contains(theme.glyph(GlyphRole::MeterBarFilled))
        })
        .collect::<Vec<_>>();
    assert_eq!(filled.len(), 1, "expired fill is one run: {line:?}");
    assert_eq!(
        filled[0].style.fg,
        Some(theme.component(Component::CacheExpired))
    );
    assert!(
        !line
            .to_string()
            .contains(theme.glyph(GlyphRole::MeterBarCap))
    );
    let glyph = line
        .spans
        .iter()
        .find(|span| {
            span.content
                .contains(theme.glyph(GlyphRole::MeterContextFull))
        })
        .unwrap();
    assert_eq!(
        glyph.style.fg,
        Some(theme.component(Component::CacheExpired)),
        "glyph shares the expired fill tone"
    );
    assert_eq!(
        line.spans
            .iter()
            .find(|span| span.content.contains('%'))
            .unwrap()
            .content
            .trim(),
        "40.0%"
    );
}

fn meter_fill(line: &Line<'static>) -> Vec<Span<'static>> {
    line.spans
        .iter()
        .take_while(|span| !span.content.contains('%'))
        .cloned()
        .collect()
}

#[test]
fn expired_context_meter_drops_segments_but_keeps_percent_and_glyph() {
    for theme in [Theme::fixed(false), truecolor_sidebar_theme()] {
        let expired = cache_meter_snapshot(40 * 60, Some(half_hour_cache()));
        let warm = cache_meter_snapshot(20 * 60, Some(half_hour_cache()));
        let expired_line = cache_meter_line(&expired, &theme);
        let warm_line = cache_meter_line(&warm, &theme);
        assert_expired_meter(&expired_line, &theme);
        let percent = |line: &Line<'_>| {
            let span = line
                .spans
                .iter()
                .find(|span| span.content.contains('%'))
                .unwrap();
            (span.content.to_string(), span.style)
        };
        assert_eq!(
            percent(&expired_line),
            percent(&warm_line),
            "percent unchanged"
        );
        let track = expired_line
            .spans
            .iter()
            .find(|span| span.content.contains(theme.glyph(GlyphRole::MeterBarTrack)))
            .unwrap();
        assert_eq!(track.style.fg, theme.faint().fg);
    }
}

#[test]
fn warm_held_and_unknown_lifetime_context_meters_keep_composition() {
    let theme = Theme::fixed(false);
    let held = CacheClock {
        warm_until: Some(fixed_now() + Duration::from_secs(70 * 60)),
        ..half_hour_cache()
    };
    let reference = cache_meter_line(&cache_meter_snapshot(20 * 60, None), &theme);
    for (quiet_secs, cache) in [
        (20 * 60, Some(half_hour_cache())),
        (50 * 60, Some(held)),
        (120 * 60, None),
        // One second short of the lifetime; at it the meter is expired.
        (30 * 60 - 1, Some(half_hour_cache())),
    ] {
        assert_eq!(
            meter_fill(&cache_meter_line(
                &cache_meter_snapshot(quiet_secs, cache),
                &theme
            )),
            meter_fill(&reference)
        );
    }
    let fills = reference
        .spans
        .iter()
        .filter(|span| {
            span.content
                .contains(theme.glyph(GlyphRole::MeterBarFilled))
        })
        .map(|span| span.style.fg)
        .collect::<Vec<_>>();
    assert_eq!(
        fills,
        vec![
            Some(theme.heat_tone(0.0)),
            Some(theme.component(Component::CacheWrite)),
            Some(theme.component(Component::Input)),
        ]
    );
    let unknown = cache_meter_snapshot(120 * 60, None);
    assert!(
        group_lines(&unknown, &theme, usize::MAX)
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.content == "●  2h" && span.style.fg == theme.muted().fg)
    );
}

#[test]
fn cache_clock_heat_starts_halfway_through_the_ttl() {
    let theme = truecolor_sidebar_theme();
    let style = |age, ttl: Option<u32>| {
        let snapshot = cache_meter_snapshot(
            age,
            ttl.map(|ceiling_secs| CacheClock {
                ceiling_secs,
                ..half_hour_cache()
            }),
        );
        cache_meter_line(&snapshot, &theme)
            .spans
            .into_iter()
            .find(|span| {
                ['◔', '◑', '◕', '●', '◉']
                    .iter()
                    .any(|face| span.content.contains(*face))
            })
            .unwrap()
            .style
    };
    for (ttl, start, midpoint) in [(3600, 1800, 2700), (1800, 900, 1350)] {
        assert_eq!(style(start - 1, Some(ttl)), theme.muted());
        assert_eq!(style(start, Some(ttl)), theme.muted());
        assert_ne!(style(start + 1, Some(ttl)), theme.muted());
        assert_eq!(
            style(midpoint, Some(ttl)),
            theme.style(theme.warm_heat_tone(0.5), Modifier::empty())
        );
    }
    assert_eq!(
        style(1800, Some(1800)),
        theme.style(theme.component(Component::CacheExpired), Modifier::empty())
    );
    for age in [300, 900, 1201, 1800, 3599, 3600, 3601] {
        assert_eq!(
            style(age, None),
            theme.muted(),
            "unknown TTL never heats at {age}"
        );
    }
}

#[test]
fn lapsed_hold_uses_the_latest_cache_request_and_live_hold_needs_only_its_horizon() {
    let theme = Theme::fixed(false);
    let lapsed = CacheClock {
        warm_until: Some(fixed_now() - Duration::from_secs(1)),
        last_request_at: Some(fixed_now() - Duration::from_secs(40 * 60)),
        ..half_hour_cache()
    };
    assert_expired_meter(
        &cache_meter_line(&cache_meter_snapshot(50 * 60, Some(lapsed)), &theme),
        &theme,
    );
    let pinged = CacheClock {
        last_request_at: Some(fixed_now() - Duration::from_secs(20 * 60)),
        ..lapsed
    };
    assert_eq!(
        cache_meter_line(&cache_meter_snapshot(50 * 60, Some(pinged)), &theme),
        cache_meter_line(
            &cache_meter_snapshot(20 * 60, Some(half_hour_cache())),
            &theme
        ),
    );
    let incomplete = CacheClock {
        warm_until: Some(fixed_now() + Duration::from_secs(70 * 60)),
        ..half_hour_cache()
    };
    let held = cache_meter_snapshot(50 * 60, Some(incomplete));
    let text = line_texts(&group_lines(&held, &theme, 0)).join("\n");
    assert!(!text.contains("expired"), "{text}");
    let meter = cache_meter_line(&held, &theme);
    let pin = meter
        .spans
        .iter()
        .find(|span| span.content.contains("50m"))
        .unwrap();
    assert_eq!(pin.style, theme.good(Modifier::empty()));
}

#[test]
fn empty_context_meter_has_no_cache_clock() {
    let theme = Theme::fixed(false);
    for measured in [true, false] {
        for minutes in [20, 40] {
            for cache in [
                Some(half_hour_cache()),
                Some(CacheClock {
                    warm_until: Some(fixed_now() + Duration::from_secs(600)),
                    ..half_hour_cache()
                }),
                None,
            ] {
                let mut snapshot = empty_cache_snapshot(minutes * 60, cache, measured);
                for density in [
                    crate::config::CardDensityMode::Auto,
                    crate::config::CardDensityMode::Expanded,
                    crate::config::CardDensityMode::Compact,
                ] {
                    snapshot.theme.display.card_density = density;
                    for width in [32, 45, 46, 47, 58] {
                        let lines = group_lines_at_width(&snapshot, &theme, 0, width);
                        let text = line_texts(&lines).join("\n");
                        assert!(
                            !text.contains(&format!("{minutes}m")),
                            "width {width}: {text}"
                        );
                        assert!(!text.contains("expire"), "width {width}: {text}");
                        let meter = lines
                            .iter()
                            .find(|line| {
                                line.to_string()
                                    .contains(theme.glyph(GlyphRole::MeterContextEmpty))
                            })
                            .unwrap();
                        assert!(
                            meter.spans.iter().all(|span| span.style.fg
                                != Some(theme.component(Component::CacheExpired))),
                            "{meter:?}"
                        );
                        let meter = meter.to_string();
                        let percent = meter.chars().position(|ch| ch == '%').unwrap();
                        assert_eq!(percent, width - if width >= 46 { 8 } else { 2 }, "{meter}");
                        if width >= 46 {
                            assert!(
                                meter
                                    .chars()
                                    .skip(percent + 1)
                                    .take(6)
                                    .all(char::is_whitespace),
                                "the wide age slot stays blank: {meter}"
                            );
                        }
                        assert!(
                            !meter.contains(theme.glyph(GlyphRole::MeterBarFilled)),
                            "{meter}"
                        );
                        assert!(
                            !meter.contains(theme.glyph(GlyphRole::MeterBarHalf)),
                            "{meter}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn empty_context_mutes_the_stale_identity_age() {
    let theme = Theme::fixed(false);
    for measured in [true, false] {
        let mut snapshot = empty_cache_snapshot(40 * 60, Some(half_hour_cache()), measured);
        snapshot.theme.display.stale_after_secs = 600;
        for width in [32, 45, 46, 47, 58] {
            let lines = group_lines_at_width(&snapshot, &theme, usize::MAX, width);
            let age = lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content.trim() == "40m")
                .unwrap();
            assert_eq!(age.style.fg, theme.muted().fg, "width {width}");
        }
    }
}

#[test]
fn empty_glyph_and_cache_pin_follow_the_same_meter_scale() {
    let theme = Theme::fixed(false);
    for used in [None, Some(0), Some(1)] {
        for window in [None, Some(100_000)] {
            let mut snapshot = cache_meter_snapshot(40 * 60, Some(half_hour_cache()));
            let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
            card.context.as_mut().unwrap().tokens = Some(match used {
                Some(tokens) => AgentTokenUsage::from_tokens(tokens).with_context_window(window),
                None => AgentTokenUsage::default().with_context_window(window),
            });
            for scale in [
                crate::config::ContextMeterScale::Window,
                crate::config::ContextMeterScale::Compaction,
            ] {
                snapshot.theme.display.context_meter.scale = scale;
                for width in [32, 45, 46, 47, 58] {
                    let lines = group_lines_at_width(&snapshot, &theme, 0, width);
                    let text = line_texts(&lines).join("\n");
                    let empty = text.contains(theme.glyph(GlyphRole::MeterContextEmpty));
                    assert_eq!(
                        empty,
                        !text.contains("40m"),
                        "{scale:?}, {used:?}, {window:?}: {text}"
                    );
                    if !empty {
                        assert!(text.contains("<0.1%"), "{text}");
                        let head = lines
                            .iter()
                            .flat_map(|line| &line.spans)
                            .find(|span| {
                                span.content
                                    .contains(theme.glyph(GlyphRole::MeterContextFull))
                            })
                            .unwrap();
                        assert_eq!(
                            head.style.fg,
                            Some(theme.component(Component::CacheExpired))
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn cache_off_with_tokens_keeps_a_muted_age_pin() {
    let theme = Theme::fixed(false);
    let snapshot = cache_meter_snapshot(40 * 60, None);
    for width in [32, 45, 46, 47, 58] {
        let lines = group_lines_at_width(&snapshot, &theme, 0, width);
        let pin = lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content.contains("40m"))
            .unwrap();
        assert_eq!(pin.style.fg, theme.muted().fg);
        assert!(!line_texts(&lines).join("\n").contains("expire"));
    }
}

#[test]
fn expired_parent_context_meter_ages_while_children_work() {
    let theme = Theme::fixed(false);
    let source = cache_meter_snapshot(40 * 60, None);
    let mut parent = source.agents[0].clone();
    parent.status = AgentStatus::Running;
    let mut child = agent(
        "child",
        "claude",
        AgentStatus::Running,
        None,
        None,
        Some("task"),
    );
    child.parent_agent_id = Some("parent".into());
    child.registered_at = Some(fixed_now() - Duration::from_secs(120));
    child.last_activity = fixed_now() - Duration::from_secs(5);
    child.last_seen = child.last_activity;
    let mut snapshot = snapshot_with(vec![parent, child]);
    let row = &mut std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0];
    assert_eq!(row.last_activity, fixed_now() - Duration::from_secs(5));
    row.as_agent_mut().unwrap().cache = Some(half_hour_cache());
    assert_expired_meter(&cache_meter_line(&snapshot, &theme), &theme);
    assert!(
        group_lines(&snapshot, &theme, usize::MAX)
            .iter()
            .any(|line| line.to_string().contains(
                &crate::sidebar_pane::render::labels::role_glyph(
                    &theme,
                    crate::config::AnimationRole::Delegating,
                    0
                )
            ))
    );
}

#[test]
fn expired_truecolor_context_meter_interns_one_flat_raster() {
    let theme = truecolor_sidebar_theme();
    let snapshot = cache_meter_snapshot(40 * 60, Some(half_hour_cache()));
    let cost_rolls = CostRolls::default();
    let ctx = test_row_ctx(&snapshot, &theme, 46, 0, 0, &cost_rolls);
    let mut pixels = MeterPixels::new(0x120000);
    pixels.begin_frame();
    let mut lines =
        worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, Some(&mut pixels)).lines;
    pixels.observe_frame(&mut lines, 46, u16::MAX);
    let rasters = pixels.visible_rasters().collect::<Vec<_>>();
    assert_eq!(rasters.len(), 1);
    let raster = rasters[0].1;
    assert_eq!(
        raster.width_cells, 28,
        "the pixel bar reserves the age slot too"
    );
    let health = theme
        .pixel_rgb(theme.component(Component::CacheExpired))
        .unwrap();
    assert_eq!(raster.health, health);
    assert_eq!(
        *raster,
        MeterRaster::new(
            raster.width_cells,
            0.4,
            health,
            Vec::new(),
            raster.track,
            None
        ),
        "expired raster has no composition runs and keeps fill geometry"
    );
}

#[test]
fn droid_waiting_card_renders_native_ask_and_last_call_context_fill() {
    let mut droid = agent(
        "droid-1",
        "droid",
        AgentStatus::Waiting,
        Some("/repo/main"),
        Some("main"),
        Some("ask me a question"),
    );
    let mut context = claude_context(fixed_now());
    context.source = "droid".to_owned();
    context.session_name = None;
    context.model_id = Some("deepseek-v4-pro".to_owned());
    context.model_display_name = Some("DeepSeek V4 Pro".to_owned());
    context.effort = Some("high".to_owned());
    context.tokens = Some(
        AgentTokenUsage::from_call_split(Some(1_166), None, Some(17_920), Some(162))
            .with_context_window(Some(1_000_000)),
    );
    context.rate_limits = None;
    droid.context = Some(context);

    let rendered = snapshot_to_screen(&snapshot_with(vec![droid]), 58, 17);

    assert!(
        rendered.contains("? droid"),
        "the native ask raises the waiting glyph:\n{rendered}"
    );
    assert!(
        rendered.contains("1.9%"),
        "the last call fills the context gauge:\n{rendered}"
    );
    assert!(
        rendered.contains("▤ 19k · ◌ 17k ↘ 1k ↗ 162"),
        "the gauge and composition share Droid's last-call numerator:\n{rendered}"
    );
}

#[test]
fn droid_card_renders_resolved_custom_model_session_usage_and_plain_cost() {
    let mut droid = agent(
        "droid-1",
        "droid",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("build telemetry"),
    );
    droid.model = Some("custom:DeepSeek-V4-Pro-0".to_owned());
    let mut context = claude_context(fixed_now());
    context.source = "droid".to_owned();
    context.session_name = None;
    context.model_id = Some("custom:DeepSeek-V4-Pro-0".to_owned());
    context.model_display_name = Some("DeepSeek V4 Pro".to_owned());
    context.effort = Some("high".to_owned());
    context.cost = Some(AgentCost {
        total_cost_usd: Some(0.42),
        coverage: crate::agents::CostCoverage::CurrentUsage,
        ..Default::default()
    });
    context.tokens = Some(
        AgentTokenUsage::default()
            .with_context_window(Some(200_000))
            .with_session_usage(Some(AgentSessionUsage {
                input_tokens: Some(12_000),
                output_tokens: Some(4_000),
                cache_creation_input_tokens: Some(3_000),
                cache_read_input_tokens: Some(30_000),
                thinking_tokens: Some(1_000),
            })),
    );
    context.rate_limits = None;
    droid.context = Some(context);

    let rendered = snapshot_to_screen(&snapshot_with(vec![droid.clone()]), 58, 17);

    assert!(
        rendered.contains("DeepSeek V4 Pro · high · 200k"),
        "the resolved identity and configured capacity render together:\n{rendered}"
    );
    assert!(
        rendered.contains("◇ 20k ↘ 15k ↗ 5k ◌ 30k · 67%"),
        "session-lifetime categories use the shared token grammar:\n{rendered}"
    );
    assert!(
        rendered.contains("$0.42") && !rendered.contains('≈'),
        "current-usage costs render as plain dollars:\n{rendered}"
    );
    droid
        .context
        .as_mut()
        .and_then(|context| context.cost.as_mut())
        .unwrap()
        .coverage = crate::agents::CostCoverage::Session;
    let session = snapshot_to_screen(&snapshot_with(vec![droid]), 58, 17);
    assert!(
        session.contains("$0.42") && !session.contains('≈'),
        "session costs render as plain dollars:\n{session}"
    );
    assert!(
        !rendered.contains("custom:DeepSeek-V4-Pro-0")
            && !rendered.contains('▣')
            && rendered.contains('▢')
            && rendered.contains("0%")
            && !rendered.contains('▤')
            && rendered.contains('◇'),
        "a cumulative-only Droid reading keeps the placeholder meter without claiming context fill:\n{rendered}"
    );
}

#[test]
fn session_cache_hit_percent_uses_health_tone_and_hides_without_input_data() {
    let theme = Theme::fixed(false);
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("warm cache"),
    );
    let mut context = codex_context(fixed_now());
    context.tokens = Some(
        AgentTokenUsage::from_tokens(10_000).with_session_usage(Some(AgentSessionUsage {
            input_tokens: Some(10),
            cache_read_input_tokens: Some(90),
            ..Default::default()
        })),
    );
    codex.context = Some(context);

    let snapshot = snapshot_with(vec![codex.clone()]);
    let cost_rolls = CostRolls::default();
    let row_ctx = test_row_ctx(&snapshot, &theme, 52, 0, 0, &cost_rolls);
    let lines = worktree_group_block(&row_ctx, &snapshot.worktree_groups[0], false, None).lines;
    let percent = lines
        .iter()
        .flat_map(|line| &line.spans)
        .find(|span| span.content == "90%")
        .expect("cache hit percentage span");
    assert_eq!(percent.style.fg, theme.good(Modifier::empty()).fg);

    codex
        .context
        .as_mut()
        .and_then(|context| context.tokens.as_mut())
        .unwrap()
        .session_usage = None;
    let rendered = snapshot_to_screen(&snapshot_with(vec![codex]), 52, 17);
    assert!(!rendered.contains("· 90%"), "{rendered}");
}

#[test]
fn unresolved_droid_selector_is_friendly_without_claiming_capacity_or_cost() {
    let mut droid = agent(
        "droid-1",
        "droid",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("build telemetry"),
    );
    droid.model = Some("custom:DeepSeek-V4-Pro-0".to_owned());

    let rendered = snapshot_to_screen(&snapshot_with(vec![droid]), 52, 17);

    assert!(rendered.contains("DeepSeek V4 Pro"), "{rendered}");
    let identity = rendered
        .lines()
        .find(|line| line.contains("droid"))
        .unwrap_or_else(|| panic!("Droid identity line:\n{rendered}"));
    assert!(
        !rendered.contains("custom:")
            && !rendered.contains("-0")
            && !rendered.contains('▣')
            && rendered.contains('▢')
            && rendered.contains("0%")
            && rendered.contains("▤ 0")
            && !identity.contains('$')
            && !identity.contains("200k"),
        "presentation-only fallback keeps zeroed placeholders without claiming capacity or dollars:\n{rendered}"
    );
}

#[test]
fn agent_context_line_renders_compaction_markers() {
    for (count, expected) in [
        (0, None),
        (1, Some("▤ 76k · ◌ 68k ◍ 6k ↘ 1k ↗ 2k · ↻ 1")),
        (2, Some("▤ 76k · ◌ 68k ◍ 6k ↘ 1k ↗ 2k · ↻ 2")),
    ] {
        let mut claude = agent(
            "claude-1",
            "claude",
            AgentStatus::Running,
            Some("/repo/main"),
            Some("main"),
            Some("db migrate"),
        );
        claude.context = Some(claude_context(fixed_now()));
        claude.compaction_count = count;
        let snapshot = snapshot_with(vec![claude]);
        let rendered = snapshot_to_screen(&snapshot, 56, 17);

        if let Some(expected) = expected {
            assert!(
                rendered.contains(expected),
                "compaction {count} trails the context composition:\n{rendered}"
            );
        } else {
            assert!(
                !rendered.contains('↻'),
                "an uncompacted session shows no compaction marker:\n{rendered}"
            );
        }
    }
}
#[test]
fn render_agent_card_context_line_pins_age_not_resource_stats() {
    // Resource stats are process-row vocabulary: even when the agent's
    // stamped pane carries a full `/proc` sample, none of it reaches the
    // card. The meter, not the stats line, carries the age clock.
    let mut claude = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("db migrate"),
    );
    claude.context = Some(claude_context(fixed_now()));
    claude.last_activity = fixed_now() - Duration::from_secs(7 * 60);
    let stamped = pane("%1", "claude", "/repo/main");
    claude.pane = Some(stamped.clone());
    let live = stamped;
    let snapshot = snapshot_with(vec![claude]).with_live_panes(vec![live], None);
    let row = &snapshot.worktree_groups[0].rows[0];
    assert!(row.as_process().is_none());

    let rendered = snapshot_to_screen(&snapshot, 56, 17);

    assert!(
        rendered.contains("▤ 76k · ◌ 68k ◍ 6k ↘ 1k ↗ 2k"),
        "the token breakdown keeps the line's left side:\n{rendered}"
    );
    assert!(
        !rendered.contains("C 11%"),
        "the pane's resource stats stay off the card:\n{rendered}"
    );
    let meter = rendered.lines().find(|line| line.contains('▣')).unwrap();
    let stats = rendered.lines().find(|line| line.contains('▤')).unwrap();
    assert!(!stats.contains('◔'), "{stats}");
    assert!(
        meter.contains("◔  7m"),
        "the age clock keeps the right pin once a five-minute gap opens:\n{rendered}"
    );
    assert_snapshot("agent_card_context_age", rendered);
}
#[test]
fn codex_line_two_walks_the_descriptor_precedence_ladder() {
    // Codex's line-two definition follows a precedence ladder: thread name >
    // thread preview > task.
    let codex_with = |session_name: Option<&str>, session_preview: Option<&str>| {
        let mut codex = agent(
            "codex-1",
            "codex",
            AgentStatus::Running,
            Some("/repo/main"),
            Some("main"),
            Some("db migrate"),
        );
        let mut context = codex_context(fixed_now());
        context.session_name = session_name.map(str::to_owned);
        context.session_preview = session_preview.map(str::to_owned);
        codex.context = Some(context);
        let snapshot = snapshot_with(vec![codex]);
        snapshot_to_screen(&snapshot, 44, 15)
    };

    // The generated name wins over the preview and task.
    let rendered = codex_with(Some("TUI prototype"), Some("Create a TUI"));
    assert!(rendered.contains("TUI prototype"));
    assert!(!rendered.contains("Create a TUI"));
    assert!(!rendered.contains("db migrate"));

    // Without a name, the preview still beats the task fall-through.
    let rendered = codex_with(None, Some("Create a TUI"));
    assert!(rendered.contains("Create a TUI"));
    assert!(!rendered.contains("db migrate"));
}
#[test]
fn selected_agent_without_context_keeps_bare_token_total() {
    // An agent with no context sidecar yet (a Codex session before its first
    // app-server refresh, or any agent that publishes none) degrades to the
    // bare ▤ rollup total standing in for the filled window — no cost, no
    // usage windows.
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("add tests"),
    );
    codex.model = Some("GPT-5.5".to_owned());
    codex.usage.set_tokens(5_000);
    assert!(codex.context.is_none());
    let snapshot = snapshot_with(vec![codex]);
    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState {
            selected_index: Some(0),
            animation_phase: 0,
            toggles: PresentationToggles {
                help_visible: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &UiState::default(),
        44,
        17,
    );

    let token_line = rendered
        .lines()
        .find(|line| line.contains("▤ 5k"))
        .unwrap_or_else(|| panic!("bare token total rendered:\n{rendered}"));
    // No split fields, so no composition columns trail the bare total.
    for marker in ['◌', '◍', '↘', '↗'] {
        assert!(
            !token_line.contains(marker),
            "a splitless row keeps the bare total alone:\n{rendered}"
        );
    }
    assert!(!token_line.contains('↻'));
    assert!(!token_line.contains('$'));
}
#[test]
fn codex_card_renders_the_per_call_composition() {
    // A Codex row carries the per-call split from its rollout's
    // `last_token_usage` on the lifecycle rail — no rich context blob. The
    // context line legends it: `▤` the window numerator (cache reads + fresh
    // input, exactly what the `▣` percent scales — not the call total, which
    // includes output), then `◌`/`↘`/`↗`. No `◍` column: this pre-0.145 shape
    // omits per-call cache-write, so it drops rather than reading a false zero.
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("add tests"),
    );
    codex.model = Some("GPT-5.5".to_owned());
    codex.usage.context_window = Some(258_400);
    codex
        .usage
        .set_call_split(Some(9_200), None, Some(120_000), Some(800));
    assert!(codex.context.is_none());
    let snapshot = snapshot_with(vec![codex]);
    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState {
            selected_index: Some(0),
            animation_phase: 0,
            toggles: PresentationToggles {
                help_visible: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &UiState::default(),
        44,
        17,
    );

    assert!(
        rendered.contains("▤ 129k · ◌ 120k ↘ 9k ↗ 800"),
        "the context line legends the split:\n{rendered}"
    );
    assert!(
        !rendered.contains('◍'),
        "an unreported per-call cache-write drops the column:\n{rendered}"
    );
    assert_snapshot("codex_card_context_composition", rendered);
}

#[test]
fn qwen_card_combines_live_gauge_with_correlated_call_split() {
    let mut qwen = agent(
        "qwen-1",
        "qwen",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("inspect adapter"),
    );
    qwen.model = Some("[DeepSeek] deepseek-v4-pro".to_owned());
    qwen.usage.context_window = Some(1_000_000);
    qwen.usage
        .set_call_split(Some(71), None, Some(38_656), Some(85));
    let mut context = codex_context(fixed_now());
    context.source = "qwen".to_owned();
    context.model_id = None;
    context.model_display_name = Some("DeepSeek V4 Pro".to_owned());
    context.effort = None;
    context.agent_version = Some("0.19.10".to_owned());
    context.rate_limits = None;
    context.cost = Some(AgentCost {
        total_cost_usd: Some(0.0153),
        coverage: crate::agents::CostCoverage::Session,
        ..Default::default()
    });
    context.tokens = Some(
        AgentTokenUsage::from_tokens(38_727)
            .with_context_window(Some(1_000_000))
            .with_session_usage(Some(AgentSessionUsage {
                input_tokens: Some(12_000),
                output_tokens: Some(1_500),
                cache_creation_input_tokens: None,
                cache_read_input_tokens: Some(7_000),
                thinking_tokens: Some(500),
            })),
    );
    qwen.context = Some(context);

    let render = |agent| {
        snapshot_to_screen_with_alert_and_ui(
            &snapshot_with(vec![agent]),
            None,
            &ViewState {
                selected_index: Some(0),
                ..Default::default()
            },
            &UiState::default(),
            52,
            17,
        )
    };
    let first = render(qwen.clone());
    assert!(first.contains("DeepSeek V4 Pro · 1M"), "{first}");
    assert!(first.contains("3.9%"), "{first}");
    assert!(first.contains("▤ 38k · ◌ 38k ↘ 71 ↗ 85"), "{first}");
    assert!(first.contains("$0.02"), "{first}");
    assert!(!first.contains("◇ 14k"), "{first}");
    assert!(!first.contains("[DeepSeek]"), "{first}");
    assert!(!first.contains("↘ 38k"), "{first}");
    assert!(!first.contains('◍'), "{first}");

    let tokens = qwen
        .context
        .as_mut()
        .and_then(|context| context.tokens.as_mut())
        .unwrap();
    tokens.set_tokens(40_000);
    let second = render(qwen);
    assert!(second.contains("4.0%"), "{second}");
    assert!(second.contains("▤ 40k"), "{second}");
    assert!(!second.contains("◇ 14k"), "{second}");
    assert!(!second.contains("◌ 38k"), "{second}");
    assert!(!second.contains("↘ 71"), "{second}");
    assert_ne!(first, second);
}

#[test]
fn codex_card_fills_bar_from_rich_context_usage_without_reported_percentage() {
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("add tests"),
    );
    codex.model = Some("GPT-5.5".to_owned());
    // This matches Codex app-server context: the sidecar carries current usage
    // and its window, while `used_percentage` is absent. A stale rollout scalar
    // of 0 must not make the bar look empty when the token line is filled.
    codex.usage.set_percent(0);
    let mut context = codex_context(fixed_now());
    context.tokens = Some(
        AgentTokenUsage::from_call_split(Some(6_700), None, Some(56_900), Some(825))
            .with_context_window(Some(258_400)),
    );
    codex.context = Some(context);
    let snapshot = snapshot_with(vec![codex]);
    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState {
            selected_index: Some(0),
            animation_phase: 0,
            toggles: PresentationToggles {
                help_visible: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &UiState::default(),
        44,
        17,
    );

    let meter = rendered
        .lines()
        .find(|line| line.contains("26.0%"))
        .unwrap_or_else(|| panic!("the context meter shows the precise fill:\n{rendered}"));
    assert!(
        meter.contains('━'),
        "the precise 26.0% compaction fill overrides the stale integer 0% scalar:\n{meter}"
    );
    assert!(
        rendered.contains("▤ 63k · ◌ 56k ↘ 6k ↗ 825"),
        "the token line and bar read from the same rich usage:\n{rendered}"
    );
}

#[test]
fn context_meter_can_restore_linear_fill_geometry() {
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("use the large window"),
    );
    codex.usage.context_window = Some(1_000_000);
    codex.usage.set_tokens(400_000);
    let mut snapshot = snapshot_with(vec![codex]);
    snapshot.theme.display.context_meter.scale = crate::config::ContextMeterScale::Window;
    let theme = Theme::fixed(false);
    let meter_geometry = |snapshot: &SidebarSnapshot| {
        let meter = group_lines(snapshot, &theme, usize::MAX)
            .into_iter()
            .find(|line| line.to_string().contains("40.0%"))
            .unwrap_or_else(|| panic!("context meter renders"))
            .to_string();
        let bar_cells = meter
            .chars()
            .filter(|glyph| matches!(glyph, '━' | '╸' | '─'))
            .count();
        let ink_halves = meter.chars().fold(0, |halves, glyph| {
            halves
                + match glyph {
                    '━' => 2,
                    '╸' => 1,
                    _ => 0,
                }
        });
        (bar_cells, ink_halves)
    };

    let (_, scaled_halves) = meter_geometry(&snapshot);
    let mut linear = snapshot;
    linear.theme.display.context_meter.log_scale = false;
    let (bar_cells, linear_halves) = meter_geometry(&linear);

    assert_eq!(
        linear_halves,
        (0.4 * bar_cells as f64 * 2.0).round() as usize,
        "disabling log scale restores the raw 40% fill"
    );
    assert!(
        scaled_halves > linear_halves,
        "the default log curve gives the working range more room"
    );
}

#[test]
fn copilot_token_only_context_shows_composition_with_placeholder_gauge() {
    let mut copilot = agent(
        "copilot-1",
        "copilot",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("review telemetry"),
    );
    copilot.model = Some("auto".to_owned());
    copilot.usage.set_percent(0);
    let mut context = codex_context(fixed_now());
    context.source = "copilot".to_owned();
    context.model_id = Some("gpt-5-mini".to_owned());
    context.model_display_name = None;
    context.effort = None;
    context.agent_version = None;
    context.rate_limits = None;
    context.tokens = Some(AgentTokenUsage::from_call_split(
        Some(10),
        None,
        Some(80),
        Some(3),
    ));
    copilot.context = Some(context);
    let snapshot = snapshot_with(vec![copilot.clone()]);
    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState {
            selected_index: Some(0),
            ..Default::default()
        },
        &UiState::default(),
        48,
        17,
    );

    assert!(
        rendered.contains("GPT 5 Mini"),
        "resolved model wins:\n{rendered}"
    );
    assert!(
        !rendered.contains("Auto"),
        "lifecycle fallback stays hidden:\n{rendered}"
    );
    assert!(
        rendered.contains("▤ 90 · ◌ 80 ↘ 10 ↗ 3"),
        "the latest call remains visible:\n{rendered}"
    );
    assert!(
        rendered
            .lines()
            .any(|line| line.contains("▌  ▢") && line.contains("0%")),
        "no denominator keeps the stage-fixed placeholder gauge:\n{rendered}"
    );
    assert!(
        rendered
            .lines()
            .filter(|line| line.contains('▌'))
            .all(|line| !line.contains('$')),
        "the Copilot card carries no dollars:\n{rendered}"
    );

    copilot.status = AgentStatus::Idle;
    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot_with(vec![copilot.clone()]),
        None,
        &ViewState {
            selected_index: Some(0),
            ..Default::default()
        },
        &UiState::default(),
        48,
        17,
    );
    assert!(rendered.contains("GPT 5 Mini"));
    assert!(rendered.contains("▤ 90 · ◌ 80 ↘ 10 ↗ 3"));
    assert!(
        rendered
            .lines()
            .any(|line| line.contains("▌  ▢") && line.contains("0%")),
        "selected idle token-only cards keep the placeholder gauge:\n{rendered}",
    );

    let selected = agent(
        "other",
        "claude",
        AgentStatus::Idle,
        Some("/repo/other"),
        Some("other"),
        Some("selected"),
    );
    let mut compact = snapshot_with(vec![copilot, selected]);
    compact.theme.display.card_density = crate::config::CardDensityMode::Compact;
    let rendered = snapshot_to_screen_with_alert_and_ui(
        &compact,
        None,
        &ViewState {
            selected_index: Some(1),
            ..Default::default()
        },
        &UiState::default(),
        48,
        19,
    );
    assert!(rendered.contains("GPT 5 Mini"));
    assert!(
        !rendered.contains("▤ 90"),
        "unselected idle compact cards retain compact density:\n{rendered}"
    );
}

#[test]
fn truecolor_context_bar_collects_pixel_spec_and_other_themes_fall_back() {
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("add tests"),
    );
    codex.usage.context_window = Some(258_400);
    codex
        .usage
        .set_call_split(Some(9_200), None, Some(120_000), None);
    let snapshot = snapshot_with(vec![codex]);

    let render = |theme: &Theme, pixels: &mut MeterPixels| {
        let cost_rolls = CostRolls::default();
        let ctx = test_row_ctx(&snapshot, theme, 44, 0, 0, &cost_rolls);
        worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, Some(pixels)).lines
    };

    let mut pixels = MeterPixels::new(0x120000);
    pixels.begin_frame();
    let mut lines = render(&truecolor_sidebar_theme(), &mut pixels);
    pixels.observe_frame(&mut lines, 44, u16::MAX);
    let first_id = pixels
        .visible_rasters()
        .map(|(image_id, _)| image_id)
        .next()
        .expect("one visible meter raster");
    assert!(lines.iter().any(|line| {
        line.spans
            .iter()
            .any(|span| span.content.contains('\u{10eeee}'))
    }));

    pixels.begin_frame();
    let earlier_id = pixels
        .intern(MeterRaster::new(
            3,
            0.25,
            [9, 8, 7],
            Vec::new(),
            [4, 5, 6],
            None,
        ))
        .expect("an earlier visible meter id");
    let mut repeated = vec![Line::from(Span::styled(
        crate::sidebar_pane::pixel::placeholder_cluster(0, 0),
        Style::default().fg(crate::sidebar_pane::pixel::image_id_color(earlier_id)),
    ))];
    repeated.extend(render(&truecolor_sidebar_theme(), &mut pixels));
    pixels.observe_frame(&mut repeated, 44, u16::MAX);
    assert_eq!(
        pixels
            .visible_rasters()
            .map(|(image_id, _)| image_id)
            .collect::<std::collections::BTreeSet<_>>(),
        std::collections::BTreeSet::from([first_id, earlier_id]),
        "the same raster keeps its id when scrolling changes visible draw order"
    );

    for theme in [Theme::fixed(false), Theme::fixed(true)] {
        let mut pixels = MeterPixels::new(0x120000);
        pixels.begin_frame();
        let mut lines = render(&theme, &mut pixels);
        pixels.observe_frame(&mut lines, 44, u16::MAX);
        assert!(pixels.visible_rasters().next().is_none());
        assert!(lines.iter().any(|line| line.to_string().contains('━')));
        assert!(
            !lines
                .iter()
                .any(|line| line.to_string().contains('\u{10eeee}'))
        );
    }
}

/// A closing card draws its context meter as the bare track across the whole bar, with no
/// image, fill, or compaction wall, on a pixel terminal and a cell one alike. Its glyph and
/// percentage stay, and the meter takes the closing tone with the card's text.
#[test]
fn a_closing_card_draws_its_meter_as_an_empty_track() {
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("add tests"),
    );
    codex.usage.context_window = Some(258_400);
    codex
        .usage
        .set_call_split(Some(9_200), None, Some(120_000), None);
    let snapshot = snapshot_with(vec![codex]);
    let group = &snapshot.worktree_groups[0];
    let pane = snapshot
        .rows()
        .next()
        .unwrap()
        .pane
        .clone()
        .unwrap()
        .pane_id;
    let closing = std::collections::HashMap::from([(pane, 0)]);
    let theme = truecolor_sidebar_theme();
    let rolls = CostRolls::default();
    let mut ctx = test_row_ctx(&snapshot, &theme, 44, 0, 0, &rolls);
    let placeholder = |line: &Line<'_>| {
        line.spans
            .iter()
            .any(|span| span.content.contains('\u{10eeee}'))
    };
    let mut pixels = MeterPixels::new(0x120000);
    pixels.begin_frame();
    let calm = worktree_group_block(&ctx, group, false, Some(&mut pixels)).lines;
    assert!(calm.iter().any(placeholder), "{calm:?}");
    assert_eq!(
        line_texts(&worktree_group_block(&ctx, group, false, None).lines)[3],
        "▌  ▣ ━━━━━━━━━━━━━━╺━───────────────┤ 52.8%▐"
    );
    ctx.closing = &closing;
    let tone = theme.component(Component::CardClosing);
    for pixel_terminal in [true, false] {
        pixels.begin_frame();
        let marked =
            worktree_group_block(&ctx, group, false, pixel_terminal.then_some(&mut pixels)).lines;
        assert!(!marked.iter().any(placeholder), "{marked:?}");
        assert_eq!(
            line_texts(&marked)[3],
            format!("▌  ▣ {} 52.8%▐", "─".repeat(32))
        );
        let meter = &marked[3].spans;
        assert!(
            meter[1..meter.len() - 1]
                .iter()
                .filter(|span| !span.content.trim().is_empty())
                .all(|span| span.style.fg == Some(tone)),
            "{meter:?}"
        );
        assert!(
            marked
                .iter()
                .flat_map(|line| &line.spans)
                .any(|span| span.content.contains("add tests") && span.style.fg == Some(tone))
        );
    }
}

#[test]
fn pi_card_renders_cache_write_in_the_per_call_composition() {
    let mut pi = agent(
        "pi-1",
        "pi",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("add tests"),
    );
    pi.usage.context_window = Some(258_400);
    pi.usage
        .set_call_split(Some(9_200), Some(10_000), Some(120_000), Some(800));
    let snapshot = snapshot_with(vec![pi]);
    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState {
            selected_index: Some(0),
            animation_phase: 0,
            toggles: PresentationToggles {
                help_visible: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &UiState::default(),
        48,
        17,
    );

    assert!(
        rendered.contains("▤ 139k · ◌ 120k ◍ 10k ↘ 9k ↗ 800"),
        "the context line legends the four-way split:\n{rendered}"
    );
}

/// The context bar reads left to right like the context line, segment order
/// driven by the row-level split. Style-level, since text goldens cannot see
/// the segment colors. Cache-write-only and cache-write-plus-input cases prove
/// that an absent cache-read run contributes no health tone. Codex and Claude
/// cases with cache reads prove that common two- and three-bucket compositions
/// retain their existing order and colors.
#[test]
fn calm_context_bar_orders_segments_left_to_right() {
    let theme = Theme::fixed(false);
    let bar_styles_for = |agent: crate::agents::AgentState| {
        let snapshot = snapshot_with(vec![agent]);
        let cost_rolls = CostRolls::default();
        let ctx = test_row_ctx(&snapshot, &theme, 44, 0, 0, &cost_rolls);
        let lines = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None).lines;
        // Identify segments by foreground: the selected card's band lays a bg
        // behind every span, orthogonal to which composition accent the segment
        // paints.
        lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .filter(|span| {
                span.content
                    .contains(theme.glyph(GlyphRole::MeterBarFilled))
                    || span.content.contains(theme.glyph(GlyphRole::MeterBarCap))
            })
            .map(|span| span.style.fg)
            .collect::<Vec<_>>()
    };
    let input = theme
        .style(theme.component(Component::Input), Modifier::empty())
        .fg;
    let cache_write = theme
        .style(theme.component(Component::CacheWrite), Modifier::empty())
        .fg;
    let health = theme.style(theme.heat_tone(0.0), Modifier::empty()).fg;

    let context_agent = |name: &str, percent: u8, reads: u64, writes: u64, input: u64| {
        let mut agent = agent(
            name,
            "claude",
            AgentStatus::Running,
            Some("/repo/main"),
            Some("main"),
            Some("index docs"),
        );
        let mut context = claude_context(fixed_now());
        context.tokens = Some(
            AgentTokenUsage::from_reading(
                crate::agents::context::reading::ContextReading::from_call(
                    crate::agents::context::reading::CallSplit::new(
                        Some(input),
                        Some(writes),
                        Some(reads),
                        Some(0),
                    )
                    .unwrap(),
                    fixed_now(),
                )
                .with_companion_percent(f64::from(percent)),
            )
            .with_context_window(Some(100_000)),
        );
        agent.context = Some(context);
        agent
    };

    let write_only = bar_styles_for(context_agent("claude-write", 26, 0, 26_000, 0));
    assert!(
        write_only.contains(&cache_write),
        "a cache-write-only fill uses the cache-write tone: {write_only:?}"
    );
    assert!(
        write_only.iter().all(|style| *style != health),
        "a cache-write-only fill does not inherit the absent cache-read health tone: {write_only:?}"
    );

    let write_and_input = bar_styles_for(context_agent("claude-mixed", 26, 0, 20_000, 6_000));
    let write_at = write_and_input
        .iter()
        .position(|style| *style == cache_write)
        .expect("the cache-write lead");
    let input_at = write_and_input
        .iter()
        .position(|style| *style == input)
        .expect("the fresh-input accent");
    assert!(
        write_at < input_at,
        "cache-write leads fresh input when cache-read is absent: {write_and_input:?}"
    );
    assert!(
        write_and_input.iter().all(|style| *style != health),
        "a mixed fill without cache reads has no health-colored run: {write_and_input:?}"
    );

    let hot_health = theme
        .style(theme.heat_tone(2.0 / 3.0), Modifier::empty())
        .fg;
    let flat_read = theme
        .style(theme.component(Component::CacheRead), Modifier::empty())
        .fg;
    assert_ne!(
        hot_health, flat_read,
        "the fixture must distinguish health from the flat cache-read tone"
    );
    let hot_reads = bar_styles_for(context_agent("claude-hot", 80, 80_000, 0, 0));
    assert!(
        hot_reads.iter().all(|style| *style == hot_health),
        "an amber cache-read run carries the source-seeded health tone: {hot_reads:?}"
    );

    // Two-bucket Codex fill from the row-level split: cache-read run then the
    // fresh-input accent, with no cache-write segment to paint.
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("add tests"),
    );
    codex.usage.context_window = Some(258_400);
    codex
        .usage
        .set_call_split(Some(9_200), None, Some(120_000), Some(800));
    let bar_styles = bar_styles_for(codex);
    assert!(
        bar_styles.contains(&input),
        "the fresh-input accent colors the bar tail"
    );
    assert!(
        !bar_styles.contains(&cache_write),
        "no cache-write segment exists to paint"
    );
    let input_at = bar_styles
        .iter()
        .position(|style| *style == input)
        .expect("the fresh-input accent");
    assert!(
        input_at >= 1 && bar_styles[..input_at].iter().all(|style| *style != input),
        "the cache-read health run leads the bar before fresh input: {bar_styles:?}"
    );

    // Three-bucket Claude fill: the cache-write accent slots between the
    // cache-read run and the fresh-input tail.
    let mut claude = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("index docs"),
    );
    let mut context = claude_context(fixed_now());
    context.tokens = Some(
        AgentTokenUsage::from_call_split(Some(10_000), Some(10_000), Some(10_000), Some(0))
            .with_context_window(Some(100_000)),
    );
    claude.context = Some(context);
    let bar_styles = bar_styles_for(claude);
    let write_at = bar_styles
        .iter()
        .position(|style| *style == cache_write)
        .expect("the cache-write accent");
    let input_at = bar_styles
        .iter()
        .position(|style| *style == input)
        .expect("the fresh-input accent");
    assert!(
        write_at < input_at,
        "cache-write precedes fresh input along the bar: {bar_styles:?}"
    );
    assert!(
        write_at >= 1
            && bar_styles[..write_at]
                .iter()
                .all(|style| *style != cache_write && *style != input),
        "the cache-read health run leads the bar before the accents: {bar_styles:?}"
    );
}
/// The card's age cluster pairs a clock-fill glyph with a continuous
/// warn-to-alarm tone after half the TTL, or in the last ten minutes if
/// earlier, never before the last hour. Before that band the pin stays
/// muted, and past the ceiling it wears the expired-cache tone.
#[test]
fn context_line_age_tone_slides_with_the_clock_age() {
    let theme = Theme::fixed(false);
    let age_style = |status, idle_secs: u64, clock: char| {
        let mut codex = agent(
            "codex-1",
            "codex",
            status,
            Some("/repo/main"),
            Some("main"),
            Some("add tests"),
        );
        codex.usage.context_window = Some(24_000);
        codex.usage.set_tokens(5_000);
        codex.last_activity = fixed_now() - Duration::from_secs(idle_secs);
        let mut snapshot = snapshot_with(vec![codex]);
        for row in snapshot.rows_mut() {
            row.as_agent_mut().unwrap().cache = Some(CacheClock {
                ceiling_secs: 3600,
                ..half_hour_cache()
            });
        }
        cache_meter_line(&snapshot, &theme)
            .spans
            .iter()
            .find(|span| span.content.contains(clock))
            .map(|span| span.style)
            .unwrap_or_else(|| panic!("the context line carries the {clock} age"))
    };
    let heat = |age_secs: i64| {
        theme.style(
            theme.warm_heat_tone((age_secs - 1800) as f32 / 1800.0),
            Modifier::empty(),
        )
    };
    let expired = theme.style(theme.component(Component::CacheExpired), Modifier::empty());
    assert_eq!(
        age_style(AgentStatus::Idle, 7 * 60, '◔'),
        theme.muted(),
        "warm cache rests at the dim weight once the clock shows past five minutes"
    );
    assert_eq!(
        age_style(AgentStatus::Idle, 25 * 60, '◔'),
        theme.muted(),
        "the cache is outside the expiry band at twenty-five minutes"
    );
    assert_eq!(
        age_style(AgentStatus::Idle, 40 * 60, '◑'),
        heat(40 * 60),
        "the expiry band has started at forty minutes"
    );
    assert_eq!(
        age_style(AgentStatus::Idle, 3_599, '◕'),
        heat(3_599),
        "the pin heats until the cache ceiling"
    );
    assert_eq!(
        age_style(AgentStatus::Idle, 10 * 60 * 60, '●'),
        expired,
        "past the ceiling no action can save the cache"
    );
    assert_eq!(
        age_style(AgentStatus::Success, 10 * 60 * 60, '●'),
        expired,
        "a finished-success context also wears the expired tone"
    );
}

/// The face reads quiet time on the hour scale; the cache lifetime and hold
/// still decide its tone, but expiry never replaces the hour face with a ring.
#[test]
fn context_line_age_pin_reads_the_card_cache_clock() {
    let age_span = |theme: &Theme, cache: Option<CacheClock>, idle_secs: u64| {
        let mut codex = agent(
            "codex-1",
            "codex",
            AgentStatus::Idle,
            Some("/repo/main"),
            Some("main"),
            Some("add tests"),
        );
        codex.usage.context_window = Some(24_000);
        codex.usage.set_tokens(5_000);
        codex.last_activity = fixed_now() - Duration::from_secs(idle_secs);
        let mut snapshot = snapshot_with(vec![codex]);
        for row in snapshot.rows_mut() {
            if let Some(card) = row.as_agent_mut() {
                card.cache = cache;
            }
        }
        cache_meter_line(&snapshot, theme)
            .spans
            .iter()
            .find(|span| {
                [
                    '◔',
                    '◑',
                    '◕',
                    '●',
                    '◉',
                    '\u{f0a9e}',
                    '\u{f0a9f}',
                    '\u{f0aa0}',
                    '\u{f0aa1}',
                    '\u{f0aa2}',
                    '\u{f0aa3}',
                    '\u{f0aa4}',
                    '\u{f0aa5}',
                ]
                .iter()
                .any(|c| span.content.contains(*c))
            })
            .map(|span| (span.content.to_string(), span.style))
    };
    let ttl = |ceiling_secs| {
        Some(CacheClock {
            ceiling_secs,
            last_request_at: None,
            warm_until: None,
            rewarm_cost_usd: None,
            recorded: false,
            assumed: false,
        })
    };
    let held = |quiet_minutes: u64, remaining_minutes: u64| {
        Some(CacheClock {
            ceiling_secs: 1800,
            last_request_at: Some(fixed_now() - Duration::from_secs(quiet_minutes * 60)),
            warm_until: Some(fixed_now() + Duration::from_secs(remaining_minutes * 60)),
            rewarm_cost_usd: None,
            recorded: false,
            assumed: false,
        })
    };
    let expired = Some(CacheClock {
        warm_until: Some(fixed_now() - Duration::from_secs(1)),
        ..held(50, 0).unwrap()
    });
    let pinged = Some(CacheClock {
        last_request_at: Some(fixed_now() - Duration::from_secs(20 * 60)),
        ..ttl(1800).unwrap()
    });
    for modern in [false, true] {
        let config = crate::config::ThemeConfig {
            style: modern.then_some(crate::config::ThemeStyle::Modern),
            ..Default::default()
        };
        let theme = Theme::fixed_for_theme(false, &config);
        let heat = |amount| theme.style(theme.warm_heat_tone(amount), Modifier::empty());
        let cold = theme.style(theme.component(Component::CacheExpired), Modifier::empty());
        for (cache, quiet, unicode, nerd, style) in [
            (ttl(3600), 25 * 60, "◔ 25m", "\u{f0aa0} 25m", theme.muted()),
            (
                ttl(1800),
                25 * 60,
                "◔ 25m",
                "\u{f0aa0} 25m",
                heat(2.0 / 3.0),
            ),
            (ttl(3600), 45 * 60, "◕ 45m", "\u{f0aa3} 45m", heat(0.5)),
            (ttl(3600), 80 * 60, "●  1h", "\u{f0aa5}  1h", cold),
            (
                ttl(43_200),
                5 * 3600,
                "●  5h",
                "\u{f0aa5}  5h",
                theme.muted(),
            ),
            (ttl(43_200), 690 * 60, "● 11h", "\u{f0aa5} 11h", heat(0.5)),
            (
                ttl(1800),
                20 * 60,
                "◔ 20m",
                "\u{f0a9f} 20m",
                heat(1.0 / 3.0),
            ),
            // Expired once the age equals the lifetime.
            (ttl(1800), 30 * 60, "◑ 30m", "\u{f0aa1} 30m", cold),
            (ttl(1800), 35 * 60, "◑ 35m", "\u{f0aa1} 35m", cold),
            (ttl(300), 301, "◔  5m", "\u{f0a9e}  5m", cold),
            (None, 2 * 3600, "●  2h", "\u{f0aa5}  2h", theme.muted()),
            (
                held(10, 4),
                50 * 60,
                "◔ 10m",
                "\u{f0a9e} 10m",
                theme.good(Modifier::empty()),
            ),
            (
                held(5, 4),
                50 * 60,
                "◔  5m",
                "\u{f0a9e}  5m",
                theme.good(Modifier::empty()),
            ),
            (
                held(40, 80),
                50 * 60,
                "◑ 40m",
                "\u{f0aa2} 40m",
                theme.good(Modifier::empty()),
            ),
            (
                held(50, 80),
                50 * 60,
                "◕ 50m",
                "\u{f0aa3} 50m",
                theme.good(Modifier::empty()),
            ),
            // A lapsed hold resumes from the last request, not the later turn end.
            (expired, 20 * 60, "◕ 50m", "\u{f0aa3} 50m", cold),
        ] {
            let face = if modern { nerd } else { unicode };
            assert_eq!(
                age_span(&theme, cache, quiet),
                Some((face.to_owned(), style)),
                "modern={modern}, quiet={quiet}, cache={cache:?}"
            );
        }
        for minutes in [0, 2, 4] {
            assert_eq!(
                age_span(&theme, held(minutes, 4), 50 * 60),
                None,
                "a held cache keeps the five-minute pin hide, modern={modern}"
            );
        }
        assert_eq!(
            age_span(&theme, pinged, 50 * 60),
            age_span(&theme, ttl(1800), 20 * 60),
            "a ping restarts the cache clock without counting as activity"
        );
    }
}
#[test]
fn codex_app_server_context_links_to_rich_card() {
    // Codex's split enrichment rides the same `AgentContext` field as Claude's
    // statusline, so it lights up the rich card with no renderer change: the
    // official display name, actual configured effort, and both usage windows in
    // the selected detail block. Token usage and cost are absent in this
    // fixture, so the gauge and detail fall back to the rollout scalars.
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("add tests"),
    );
    // Rollout scalars are the coarse fallback the app-server context upgrades.
    codex.model = Some("gpt-5.5-codex".to_owned());
    codex.usage.write_reading(
        crate::agents::context::reading::ContextReading::occupancy_only(
            crate::agents::context::reading::Occupancy::tokens(48_000),
            crate::agents::context::reading::OccupancyMeasure::ProviderFigure,
            fixed_now(),
        )
        .with_companion_percent(21.0),
    );
    codex.context = Some(codex_context(fixed_now()));
    let snapshot = snapshot_with(vec![codex]);
    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState {
            selected_index: Some(0),
            animation_phase: 0,
            toggles: PresentationToggles {
                help_visible: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &UiState::default(),
        54,
        17,
    );

    // The app-server display name supersedes the raw catalog id (its hyphen
    // traded for a space, matching `Opus 4.8`), and locally sourced effort
    // surfaces — neither was on the rollout-only row.
    assert!(rendered.contains("GPT 5.5 Codex"));
    assert!(!rendered.contains("gpt-5.5-codex"));
    assert!(rendered.contains("xhigh"));
    // The 5h/7d windows are account-scoped now: they leave the row for the
    // provider dashboard, so no reset mark rides a row.
    assert!(!rendered.contains('↻'));
    assert!(!rendered.contains("5h"));
    assert!(!rendered.contains("7d"));
    // No read-only token usage or cost: the bare rollout total (`▤ 48k`,
    // integer form) stands in for the context line, and no cost pins to the
    // row.
    let token_line = rendered
        .lines()
        .find(|line| line.contains("▤ 48k"))
        .unwrap_or_else(|| panic!("bare token total rendered:\n{rendered}"));
    assert!(!token_line.contains('↗'));
    assert!(!token_line.contains('$'));
}

#[test]
fn render_agent_card_age_pin_holds_the_parent_own_clock_while_children_work() {
    // The pin is a cache-age clock, so it reads the parent's own quiet time: a
    // parent blocked on its children's reports makes no model call while their
    // activity keeps the row clock — and the stall check — fresh.
    let screen_with_parent_quiet_for = |secs: u64| {
        let mut parent = agent(
            "parent",
            "claude",
            AgentStatus::Running,
            Some("/repo/main"),
            Some("main"),
            Some("delegate"),
        );
        parent.context = Some(claude_context(fixed_now()));
        parent.last_activity = fixed_now() - Duration::from_secs(secs);
        parent.last_seen = parent.last_activity;
        let mut child = agent(
            "child-0",
            "claude",
            AgentStatus::Running,
            None,
            None,
            Some("task-0"),
        );
        child.parent_agent_id = Some("parent".into());
        child.registered_at = Some(fixed_now() - Duration::from_secs(120));
        child.last_activity = fixed_now() - Duration::from_secs(5);
        child.last_seen = child.last_activity;

        let snapshot = snapshot_with(vec![parent, child]);
        let row = &snapshot.worktree_groups[0].rows[0];
        assert_eq!(
            row.last_activity,
            fixed_now() - Duration::from_secs(5),
            "the child's activity still holds the row clock"
        );
        assert_eq!(
            row.own_last_activity(),
            fixed_now() - Duration::from_secs(secs),
            "the parent's own clock survives the fold"
        );
        let rendered = snapshot_to_screen(&snapshot, 56, 24);
        // The pin rides the meter; the child entry below carries its own
        // elapsed clock in the same glyph vocabulary.
        let context_line = rendered
            .lines()
            .find(|line| line.contains('▣'))
            .unwrap_or_else(|| panic!("the card draws its context line:\n{rendered}"))
            .to_owned();
        (context_line, rendered)
    };

    let (context_line, rendered) = screen_with_parent_quiet_for(12 * 60);
    assert!(
        context_line.contains("◔ 12m"),
        "a parent quiet for twelve minutes wears its own age pin:\n{rendered}"
    );

    let (context_line, rendered) = screen_with_parent_quiet_for(120);
    assert!(
        !context_line.contains('◔'),
        "under five minutes the card stays quiet, children or not:\n{rendered}"
    );
}

#[test]
fn post_compaction_sidecar_estimate_renders_the_same_frame_as_a_fold_estimate() {
    let mut claude = agent(
        "claude-1",
        "claude",
        AgentStatus::Idle,
        Some("/repo/main"),
        Some("main"),
        Some("compact the context"),
    );
    claude.compacted_unmeasured = true;
    for (tokens, window) in [(45_786, 200_000), (45_786, 1_000_000), (6_092, 1_000_000)] {
        let mut context = claude_context(fixed_now());
        context.post_compaction_estimate = Some(AgentTokenUsage::from_reading(
            crate::agents::context::reading::ContextReading::post_compaction_estimate(
                crate::agents::context::reading::Occupancy::tokens(tokens),
                fixed_now(),
            ),
        ));
        context.tokens = Some(AgentTokenUsage::default().with_context_window(Some(window)));
        claude.attach_context(Some(context));
        let sidecar = snapshot_with(vec![claude.clone()]);
        let mut fold = claude.clone();
        fold.context.as_mut().unwrap().post_compaction_estimate = None;
        fold.usage = crate::agents::AgentUsageSummary::from_tokens(tokens)
            .with_context_window(Some(window))
            .merge(None, None);
        let fold = snapshot_with(vec![fold]);
        for set in ["unicode", "nerd_font"] {
            let theme = Theme::fixed_for_theme(
                false,
                &crate::config::ThemeConfig {
                    glyphs: toml::from_str(&format!("set = '{set}'")).unwrap(),
                    ..Default::default()
                },
            );
            for width in [32, 45, 46, 47, 58] {
                let actual = group_lines_at_width(&sidecar, &theme, 0, width);
                let expected = group_lines_at_width(&fold, &theme, 0, width);
                let rendered = line_texts(&actual).join("\n");
                let value = format!("{:.1}%", tokens as f64 * 100.0 / window as f64);
                assert!(
                    actual
                        .iter()
                        .flat_map(|line| &line.spans)
                        .any(|span| span.content == format!("{value:>5}")),
                    "{rendered}"
                );
                assert!(
                    rendered.contains(theme.glyph(GlyphRole::MeterBarFilled))
                        || rendered.contains(theme.glyph(GlyphRole::MeterBarHalf)),
                    "a flat estimate: {rendered}"
                );
                assert!(!rendered.contains('╺'), "no call split: {rendered}");
                assert!(
                    rendered.contains(theme.glyph(GlyphRole::MeterCompacted)),
                    "{rendered}"
                );
                assert!(
                    !rendered.contains(theme.glyph(GlyphRole::TokensFilled)),
                    "{rendered}"
                );
                assert_eq!(actual, expected, "{set}, {width}, {tokens}/{window}");
            }
        }
        assert_eq!(
            snapshot_to_screen(&sidecar, 58, 17),
            snapshot_to_screen(&fold, 58, 17)
        );
    }
}

fn compacted_estimate_snapshot(tokens: Option<u64>, window: u64, percent: u8) -> SidebarSnapshot {
    let mut claude = agent(
        "claude-1",
        "claude",
        AgentStatus::Idle,
        Some("/repo/main"),
        Some("main"),
        Some("compact the context"),
    );
    claude.compacted_unmeasured = true;
    claude.usage = match tokens {
        Some(tokens) => crate::agents::AgentUsageSummary::from_reading(
            crate::agents::context::reading::ContextReading::occupancy_only(
                crate::agents::context::reading::Occupancy::tokens(tokens),
                crate::agents::context::reading::OccupancyMeasure::ProviderFigure,
                fixed_now(),
            )
            .with_companion_percent(f64::from(percent)),
        )
        .with_context_window(Some(window)),
        None => crate::agents::AgentUsageSummary::from_percent(percent)
            .with_context_window(Some(window)),
    };
    snapshot_with(vec![claude])
}

#[test]
fn small_post_compaction_estimates_draw_one_half_cell() {
    for set in ["unicode", "nerd_font"] {
        let theme = Theme::fixed_for_theme(
            false,
            &crate::config::ThemeConfig {
                glyphs: toml::from_str(&format!("set = '{set}'")).unwrap(),
                ..Default::default()
            },
        );
        for (window, value) in [(200_000, " 0.1%"), (1_000_000, "<0.1%")] {
            let snapshot = compacted_estimate_snapshot(Some(300), window, 0);
            for width in [32, 46, 58] {
                let lines = group_lines_at_width(&snapshot, &theme, 0, width);
                let rendered = line_texts(&lines).join("\n");
                assert_eq!(
                    rendered
                        .matches(theme.glyph(GlyphRole::MeterBarHalf))
                        .count(),
                    1,
                    "{set}, {width}, {window}: {rendered}"
                );
                assert!(
                    !rendered.contains(theme.glyph(GlyphRole::MeterBarFilled)),
                    "{rendered}"
                );
                assert!(rendered.contains(value), "{rendered}");
            }
        }
    }
}

#[test]
fn post_compaction_estimates_use_fractional_pixel_fill() {
    for set in ["unicode", "nerd_font"] {
        let theme = Theme::fixed_for_theme(
            false,
            &crate::config::ThemeConfig {
                mode: crate::config::ThemeMode::Truecolor,
                glyphs: toml::from_str(&format!("set = '{set}'")).unwrap(),
                ..Default::default()
            },
        );
        for (tokens, window, fill) in [
            (300, 200_000, f64::MIN_POSITIVE),
            (300, 1_000_000, f64::MIN_POSITIVE),
            (
                6_092,
                1_000_000,
                (1.0 + 4.0 * 0.006092_f64).ln() / 5.0_f64.ln(),
            ),
            (45_786, 200_000, 0.22893),
            (
                45_786,
                1_000_000,
                (1.0 + 4.0 * 0.045786_f64).ln() / 5.0_f64.ln(),
            ),
        ] {
            let snapshot =
                compacted_estimate_snapshot(Some(tokens), window, (tokens * 100 / window) as u8);
            for width in [32, 46, 58] {
                let cost_rolls = CostRolls::default();
                let ctx = test_row_ctx(&snapshot, &theme, width, 0, 0, &cost_rolls);
                let mut pixels = MeterPixels::new(0x120000);
                pixels.begin_frame();
                let mut lines = worktree_group_block(
                    &ctx,
                    &snapshot.worktree_groups[0],
                    false,
                    Some(&mut pixels),
                )
                .lines;
                pixels.observe_frame(&mut lines, width as u16, u16::MAX);
                let rasters = pixels.visible_rasters().collect::<Vec<_>>();
                assert_eq!(rasters.len(), 1);
                let raster = rasters[0].1;
                let glyph = lines
                    .iter()
                    .flat_map(|line| &line.spans)
                    .find(|span| span.content == theme.glyph(GlyphRole::MeterCompacted))
                    .unwrap();
                let health = theme.pixel_rgb(glyph.style.fg.unwrap()).unwrap();
                assert_eq!(
                    *raster,
                    MeterRaster::new(
                        raster.width_cells,
                        fill,
                        health,
                        Vec::new(),
                        raster.track,
                        None
                    ),
                    "{set}, {width}, {tokens}/{window}"
                );
                assert_ne!(
                    *raster,
                    MeterRaster::new(
                        raster.width_cells,
                        0.0,
                        health,
                        Vec::new(),
                        raster.track,
                        None
                    )
                );
            }
        }
    }
}

#[test]
fn post_compaction_estimate_fallbacks_follow_context_fill() {
    for set in ["unicode", "nerd_font"] {
        let theme = Theme::fixed_for_theme(
            false,
            &crate::config::ThemeConfig {
                glyphs: toml::from_str(&format!("set = '{set}'")).unwrap(),
                ..Default::default()
            },
        );
        let pct_only = compacted_estimate_snapshot(None, 1_000_000, 3);
        let token_backed = compacted_estimate_snapshot(Some(6_092), 1_000_000, 3);
        let zero_tokens = compacted_estimate_snapshot(Some(0), 1_000_000, 0);
        let zero_pct = compacted_estimate_snapshot(None, 1_000_000, 0);
        let meter = |snapshot: &SidebarSnapshot, width: usize| {
            group_lines_at_width(snapshot, &theme, 0, width)
                .into_iter()
                .find(|line| {
                    line.to_string()
                        .contains(theme.glyph(GlyphRole::MeterCompacted))
                })
                .unwrap()
        };
        for width in [32, 46, 58] {
            let pct_line = meter(&pct_only, width).to_string();
            assert!(pct_line.contains("3.0%"), "{set}, {width}: {pct_line}");

            let token_line = meter(&token_backed, width).to_string();
            assert!(token_line.contains("0.6%"), "{set}, {width}: {token_line}");

            for empty in [&zero_tokens, &zero_pct] {
                let line = meter(empty, width).to_string();
                assert!(!line.contains('%'), "{set}, {width}: {line}");
                assert!(
                    !line.contains(theme.glyph(GlyphRole::MeterBarFilled)),
                    "{line}"
                );
                assert!(
                    !line.contains(theme.glyph(GlyphRole::MeterBarHalf)),
                    "{line}"
                );
            }
        }
    }
}

#[test]
fn measured_sub_percent_context_uses_a_filled_glyph() {
    let mut snapshot = cache_meter_snapshot(60, None);
    let card = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap();
    card.context.as_mut().unwrap().tokens = Some(
        AgentTokenUsage::from_call_split(Some(8_000), None, None, None)
            .with_context_window(Some(1_000_000)),
    );
    for set in ["unicode", "nerd_font"] {
        let theme = Theme::fixed_for_theme(
            false,
            &crate::config::ThemeConfig {
                glyphs: toml::from_str(&format!("set = '{set}'")).unwrap(),
                ..Default::default()
            },
        );
        for width in [32, 46, 58] {
            let lines = group_lines_at_width(&snapshot, &theme, 0, width);
            let rendered = line_texts(&lines).join("\n");
            assert!(
                rendered.contains(theme.glyph(GlyphRole::MeterContextFull)),
                "{set}, {width}: {rendered}"
            );
            assert!(
                !rendered.contains(theme.glyph(GlyphRole::MeterContextEmpty)),
                "{rendered}"
            );
            assert!(rendered.contains("0.8%"), "{rendered}");
            assert!(
                rendered.contains(theme.glyph(GlyphRole::MeterBarHalf))
                    || rendered.contains(theme.glyph(GlyphRole::MeterBarFilled)),
                "{rendered}"
            );
        }
    }
}

#[test]
fn completed_compaction_keeps_its_glyph_until_a_real_reading() {
    let lifecycle = |event_name: &str, signal: serde_json::Value, reading: bool| {
        let mut params = serde_json::json!({
            "event_name": event_name,
            "agent_id": "claude-1",
            "signal": signal,
        });
        if reading {
            params["cache_read_input_tokens"] = 80_000.into();
            params["fresh_input_tokens"] = 5_000.into();
            params["output_tokens"] = 900.into();
        }
        crate::store::event::EventEnvelope::new(
            fixed_workspace(),
            "session",
            "claude",
            "agent-hook",
            "agent.lifecycle",
            params,
        )
    };
    let events = vec![
        lifecycle(
            "UserPromptSubmit",
            serde_json::json!({ "signal": "turn_started" }),
            true,
        ),
        lifecycle(
            "PreCompact",
            serde_json::json!({ "signal": "compacting" }),
            false,
        ),
        lifecycle(
            "PostCompact",
            serde_json::json!({ "signal": "compaction_ended", "auto": false }),
            true,
        ),
    ];
    let folded =
        SidebarSnapshot::build_with_carryover(fixed_workspace(), events, Vec::new(), fixed_now())
            .agents[0]
            .clone();
    let mut claude = agent(
        "claude-1",
        "claude",
        AgentStatus::Idle,
        Some("/repo/main"),
        Some("main"),
        Some("db migrate"),
    );
    claude.usage = folded.usage;
    claude.compaction_count = folded.compaction_count;
    claude.compacted_unmeasured = true;
    let mut context = claude_context(fixed_now());
    context.tokens = Some(AgentTokenUsage::default().with_context_window(Some(200_000)));
    claude.context = Some(context);

    let snapshot = snapshot_with(vec![claude.clone()]);
    for (set, glyph) in [("unicode", "↻"), ("nerd_font", "\u{f0e2}")] {
        let theme = Theme::fixed_for_theme(
            false,
            &crate::config::ThemeConfig {
                glyphs: toml::from_str(&format!("set = '{set}'")).unwrap(),
                ..Default::default()
            },
        );
        for width in [32, 46, 58] {
            let lines = group_lines_at_width(&snapshot, &theme, 0, width);
            let rendered = line_texts(&lines).join("\n");
            assert!(
                rendered.contains(&format!("{glyph} ─")),
                "{set}:\n{rendered}"
            );
            let meter = lines
                .iter()
                .find(|line| line.to_string().contains(glyph))
                .unwrap();
            assert!(!meter.to_string().contains('%'), "{meter}");
            assert!(
                !meter.to_string().contains(&format!("{glyph} 1")),
                "{meter}"
            );
            assert!(
                !rendered.contains(theme.glyph(GlyphRole::TokensFilled)),
                "{rendered}"
            );
            let glyph = meter
                .spans
                .iter()
                .find(|span| span.content.contains(glyph))
                .unwrap();
            assert_eq!(glyph.style.fg, Some(theme.heat_tone(0.0)), "{set}, {width}");
            assert!(
                meter
                    .spans
                    .iter()
                    .filter(|span| span.content.contains('─'))
                    .all(|span| { span.style.fg == theme.muted().fg }),
                "the empty track is muted: {meter:?}"
            );
        }
    }
    assert_snapshot(
        "compacted_unmeasured_empty",
        snapshot_to_screen(&snapshot, 58, 17),
    );

    // With stats hidden, a prompted gap with a cache keeps the age on either side of L2.
    let mut quiet = claude.clone();
    quiet.last_activity = fixed_now() - Duration::from_secs(12 * 60);
    quiet.last_seen = quiet.last_activity;
    let quiet = snapshot_with(vec![quiet]);
    let theme = Theme::fixed_for_theme(false, &crate::config::ThemeConfig::default());
    let glyph = theme.glyph(GlyphRole::MeterCompacted);
    for width in [32, 45, 46, 47, 58] {
        let lines = group_lines_at_width(&quiet, &theme, 0, width);
        let meter = lines
            .iter()
            .map(|line| line.to_string())
            .find(|line| line.contains(glyph))
            .unwrap();
        assert!(meter.contains("12m"), "width {width}: {meter}");
    }

    let tokens = claude.context.as_mut().and_then(|c| c.tokens.as_mut());
    tokens.expect("sidecar tokens").set_percent(3);
    claude.attach_context(claude.context.clone());
    let rendered = snapshot_to_screen(&snapshot_with(vec![claude.clone()]), 58, 17);
    assert!(rendered.contains("↻ ─"), "{rendered}");
    assert!(
        !rendered.contains('▤'),
        "a bare percent is not a call:\n{rendered}"
    );

    let tokens = claude
        .context
        .as_mut()
        .and_then(|c| c.tokens.as_mut())
        .unwrap();
    tokens.set_call_split(Some(6_000), None, None, None);
    claude.attach_context(claude.context.clone());
    let rendered = snapshot_to_screen(&snapshot_with(vec![claude]), 58, 17);
    assert!(
        rendered.contains(" 3.0%      ▐") && rendered.contains("▤ 6k") && rendered.contains("↻ 1"),
        "a real sidecar reading restores the meter and stats:\n{rendered}"
    );

    let fresh = agent(
        "fresh",
        "claude",
        AgentStatus::Idle,
        Some("/repo/main"),
        Some("main"),
        None,
    );
    let rendered = snapshot_to_screen(&snapshot_with(vec![fresh]), 58, 17);
    assert!(
        !rendered.contains('▢') && !rendered.contains(" 0.0%"),
        "{rendered}"
    );
}

#[test]
fn codex_compaction_events_render_an_estimate_until_the_first_real_call() {
    let before = serde_json::json!({
        "context_window": 372_400, "total_tokens": 16_736,
        "fresh_input_tokens": 16_729, "cache_read_input_tokens": 0,
        "cache_write_input_tokens": 0, "output_tokens": 7,
    });
    let estimate = serde_json::json!({
        "context_window": 372_400, "total_tokens": 19_359,
        "fresh_input_tokens": 0, "cache_read_input_tokens": 0,
        "cache_write_input_tokens": 0, "output_tokens": 0,
    });
    let mut events = Vec::new();
    for (name, signal, mut params) in [
        (
            "SessionStart",
            serde_json::json!({"signal": "registered"}),
            serde_json::json!({}),
        ),
        (
            "UserPromptSubmit",
            serde_json::json!({"signal": "turn_started"}),
            serde_json::json!({}),
        ),
        (
            "Stop",
            serde_json::json!({"signal": "turn_ended", "errored": false,
            "parked_on_background": false}),
            before.clone(),
        ),
        (
            "PreCompact",
            serde_json::json!({"signal": "compacting"}),
            before,
        ),
        (
            "PostCompact",
            serde_json::json!({"signal": "compaction_ended", "auto": false}),
            estimate,
        ),
    ] {
        params["event_name"] = name.into();
        params["agent_id"] = "codex-1".into();
        params["signal"] = signal;
        let mut event = crate::store::event::EventEnvelope::new(
            fixed_workspace(),
            "session",
            "codex",
            "agent-hook",
            "agent.lifecycle",
            params,
        );
        event.timestamp = fixed_now();
        events.push(event);
    }
    let project = |events| {
        let folded = SidebarSnapshot::build_with_carryover(
            fixed_workspace(),
            events,
            Vec::new(),
            fixed_now(),
        );
        let mut codex = folded.agents[0].clone();
        codex.worktree_path = Some("/repo/main".to_owned());
        codex.worktree_branch = Some("main".to_owned());
        codex.task = Some("compact the context".to_owned());
        snapshot_with(vec![codex])
    };
    let snapshot = project(events.clone());
    for set in ["unicode", "nerd_font"] {
        let theme = Theme::fixed_for_theme(
            false,
            &crate::config::ThemeConfig {
                glyphs: toml::from_str(&format!("set = '{set}'")).unwrap(),
                ..Default::default()
            },
        );
        for width in [32, 45, 46, 47, 58] {
            let lines = group_lines_at_width(&snapshot, &theme, 0, width);
            let rendered = line_texts(&lines).join("\n");
            let meter = lines
                .iter()
                .find(|line| {
                    line.to_string()
                        .contains(theme.glyph(GlyphRole::MeterCompacted))
                })
                .unwrap_or_else(|| panic!("{set}, {width}:\n{rendered}"));
            assert!(meter.to_string().contains("5.5%"), "{meter}");
            assert!(
                meter.to_string().contains('━'),
                "a filled estimate: {meter}"
            );
            assert!(
                !meter.to_string().contains('╺'),
                "no split in an estimate: {meter}"
            );
            assert!(
                !rendered.contains(theme.glyph(GlyphRole::TokensFilled)),
                "{rendered}"
            );
            let glyph = meter
                .spans
                .iter()
                .find(|span| {
                    span.content
                        .contains(theme.glyph(GlyphRole::MeterCompacted))
                })
                .unwrap();
            let fill = meter
                .spans
                .iter()
                .find(|span| span.content.contains('━'))
                .unwrap();
            assert_eq!(glyph.style.fg, fill.style.fg);
            assert_ne!(glyph.style.fg, theme.muted().fg);
        }
    }
    assert_snapshot(
        "compacted_unmeasured_estimate",
        snapshot_to_screen(&snapshot, 58, 17),
    );

    let mut expired = snapshot.clone();
    let row = expired.rows_mut().next().unwrap();
    row.last_activity = fixed_now() - Duration::from_secs(40 * 60);
    row.as_agent_mut().unwrap().cache = Some(half_hour_cache());
    let theme = Theme::fixed(false);
    for width in [32, 45, 46, 47, 58] {
        let lines = group_lines_at_width(&expired, &theme, 0, width);
        let meter = lines
            .iter()
            .find(|line| {
                line.to_string()
                    .contains(theme.glyph(GlyphRole::MeterCompacted))
            })
            .unwrap();
        assert!(
            meter
                .spans
                .iter()
                .all(|span| span.style.fg != Some(theme.component(Component::CacheExpired))),
            "an estimate in the gap never expires: {meter:?}"
        );
        let glyph = meter
            .spans
            .iter()
            .find(|span| {
                span.content
                    .contains(theme.glyph(GlyphRole::MeterCompacted))
            })
            .unwrap();
        let fill = meter
            .spans
            .iter()
            .find(|span| span.content.contains('━'))
            .unwrap();
        assert_eq!(glyph.style.fg, fill.style.fg);
    }

    let mut reading = crate::store::event::EventEnvelope::new(
        fixed_workspace(),
        "session",
        "codex",
        "agent-hook",
        "agent.lifecycle",
        serde_json::json!({
            "event_name": "Stop", "agent_id": "codex-1",
            "signal": {"signal": "turn_ended", "errored": false, "parked_on_background": false},
            "fresh_input_tokens": 20_000, "cache_read_input_tokens": 10_000,
            "cache_write_input_tokens": 0, "total_tokens": 30_010, "output_tokens": 10,
        }),
    );
    reading.timestamp = fixed_now();
    events.push(reading);
    let rendered = snapshot_to_screen(&project(events), 58, 17);
    assert!(
        rendered.contains('▣') && rendered.contains("▤ 30k"),
        "{rendered}"
    );
    assert!(rendered.contains("↻ 1"), "{rendered}");
    assert!(
        rendered.contains('╺'),
        "the call restores segmented fill:\n{rendered}"
    );
}

#[test]
fn a_correlated_zero_rich_call_stops_the_lifecycle_split_in_bar_and_legend() {
    let theme = Theme::fixed(false);
    let input = theme
        .style(theme.component(Component::Input), Modifier::empty())
        .fg;
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("add tests"),
    );
    codex.usage.context_window = Some(258_400);
    codex
        .usage
        .set_call_split(Some(9_200), None, Some(120_000), Some(800));
    let mut context = codex_context(fixed_now());
    context.tokens = Some(AgentTokenUsage::from_tokens(0));
    codex.context = Some(context);
    let render = |agent: crate::agents::AgentState| {
        let snapshot = snapshot_with(vec![agent]);
        let cost_rolls = CostRolls::default();
        let ctx = test_row_ctx(&snapshot, &theme, 44, 0, 0, &cost_rolls);
        worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None).lines
    };
    let fills = |lines: &[Line<'static>]| {
        lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .filter(|span| {
                span.content
                    .contains(theme.glyph(GlyphRole::MeterBarFilled))
            })
            .map(|span| span.style.fg)
            .collect::<Vec<_>>()
    };
    let text = |lines: &[Line<'static>]| {
        lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    };

    let lines = render(codex.clone());
    let rendered = text(&lines);
    assert!(rendered.contains("▤ 0"), "{rendered}");
    assert!(!rendered.contains("◌ 120k"), "{rendered}");
    assert!(rendered.contains("0.0%"), "{rendered}");
    assert!(fills(&lines).is_empty(), "{rendered}");

    codex.context = None;
    let lines = render(codex);
    assert!(text(&lines).contains("◌ 120k ↘ 9k"), "{}", text(&lines));
    assert!(
        fills(&lines).contains(&input),
        "the lifecycle split alone segments the bar"
    );
}

#[test]
fn antigravity_card_follows_reported_context_fill_over_current_usage_sum() {
    let theme = Theme::fixed(false);
    let sample = crate::agents::samples::load_sample(
        &crate::agents::samples::corpus_dir().join("antigravity/1.5.25/context_fill.json"),
    )
    .expect("checked-in agy 1.5.25 context_fill sample loads");
    let payload = sample
        .statusline_at(4334)
        .expect("agy 1.5.25 context_fill sample has statusline push at offset 4334");
    let captured_tokens = payload["context_window"]["total_input_tokens"]
        .as_u64()
        .expect("captured total_input_tokens");
    let captured_window = payload["context_window"]["context_window_size"]
        .as_u64()
        .expect("captured context_window_size");
    let expected_pct = captured_tokens as f64 / captured_window as f64 * 100.0;
    let definition =
        crate::agents::definition_by_kind("antigravity").expect("antigravity built-in");
    let mut observed = definition
        .observe_context("antigravity", payload)
        .expect("antigravity statusline projects context");
    observed.context.observed_at = fixed_now();
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "antigravity",
        "00000000-0000-4000-8000-000000000004",
        AgentContext::new("antigravity", fixed_now()),
    );
    record.apply_observation(false, "antigravity", &observed, None, |_| true);

    let mut agy = agent(
        "00000000-0000-4000-8000-000000000004",
        "antigravity",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("check context"),
    );
    agy.attach_context(Some(record.context));
    assert_eq!(
        agy.context_fill().and_then(ContextFill::exact_percent),
        Some(expected_pct)
    );

    let snapshot = snapshot_with(vec![agy]);
    let row = snapshot.rows().next().expect("antigravity card row");
    let meter = row.context_meter(crate::config::ContextMeterScale::Window);
    assert_eq!(meter.precise_percent, Some(expected_pct));
    assert_eq!(
        row.context_fill().and_then(ContextFill::tokens),
        Some(14_383)
    );
    assert_eq!(
        row.as_agent().unwrap().call_split().map(|split| (
            split.cache_read(),
            split.cache_write(),
            split.fresh_input(),
            split.output(),
        )),
        Some((8_075, 0, 2_052, 14)),
        "co-arrived ProviderAndCall keeps its call split alongside reported occupancy"
    );

    let lines = group_lines_at_width(&snapshot, &theme, 0, 58);
    let rendered = line_texts(&lines).join("\n");
    assert!(
        rendered.contains("1.4%"),
        "gauge label must paint agy's reported fill, not 1.0%: {rendered}"
    );
    assert!(
        rendered.contains("▤ 14k"),
        "stats line must paint agy's 14383 tokens, not 10k: {rendered}"
    );
    assert!(
        rendered.contains("◌ 8k"),
        "co-arrived current_usage legend appears beside agy's reported total: {rendered}"
    );
}

#[test]
fn percentage_only_reading_draws_gauge_fill_without_token_count() {
    use crate::agents::context::reading::{ContextReading, Occupancy, OccupancyMeasure};

    let theme = Theme::fixed(false);
    let t = fixed_now();
    let mut grok = agent(
        "grok-pct",
        "grok",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("analyze logs"),
    );
    let mut ctx = AgentContext::new("grok", t);
    ctx.tokens = Some(AgentTokenUsage::from_reading(
        ContextReading::occupancy_only(
            Occupancy::percent(82.4).unwrap(),
            OccupancyMeasure::ProviderFigure,
            t,
        ),
    ));
    grok.attach_context(Some(ctx));

    let mut snapshot = snapshot_with(vec![grok.clone()]);
    snapshot.theme.display.card_density = crate::config::CardDensityMode::Expanded;
    let rendered = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 58)).join("\n");
    assert!(rendered.contains("82.4%"), "{rendered}");
    assert!(!rendered.contains('▤'), "{rendered}");

    grok.compaction_count = 2;
    let mut with_compaction = snapshot_with(vec![grok]);
    with_compaction.theme.display.card_density = crate::config::CardDensityMode::Expanded;
    let rendered = line_texts(&group_lines_at_width(&with_compaction, &theme, 0, 58)).join("\n");
    assert!(rendered.contains("82.4%"), "{rendered}");
    assert!(!rendered.contains('▤'), "{rendered}");
    assert!(rendered.contains("↻ 2"), "{rendered}");
    assert!(!rendered.contains("· ↻ 2"), "{rendered}");
}

#[test]
fn occupancy_only_and_provider_and_call_cards_follow_ac10_bar_and_legend() {
    use crate::agents::context::reading::{CallSplit, ContextReading, Occupancy, OccupancyMeasure};

    let theme = Theme::fixed(false);
    let t = fixed_now();

    let mut occ_only = agent(
        "occ-only",
        "antigravity",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("check"),
    );
    let mut occ_tokens = AgentTokenUsage::from_reading(ContextReading::occupancy_only(
        Occupancy::tokens(120_000),
        OccupancyMeasure::ProviderFigure,
        t,
    ));
    occ_tokens.context_window_size = Some(200_000);
    let mut occ_ctx = AgentContext::new("antigravity", t);
    occ_ctx.tokens = Some(occ_tokens);
    occ_only.attach_context(Some(occ_ctx));

    let mut occ_snapshot = snapshot_with(vec![occ_only]);
    occ_snapshot.theme.display.card_density = crate::config::CardDensityMode::Expanded;
    occ_snapshot.theme.display.context_meter.scale = crate::config::ContextMeterScale::Window;
    let occ_rendered = line_texts(&group_lines_at_width(&occ_snapshot, &theme, 0, 58)).join("\n");
    assert!(occ_rendered.contains("60.0%"), "{occ_rendered}");
    assert!(occ_rendered.contains("▤ 120k"), "{occ_rendered}");
    assert!(!occ_rendered.contains('◌'), "{occ_rendered}");
    assert!(!occ_rendered.contains('╺'), "{occ_rendered}");

    let mut paired = agent(
        "paired",
        "antigravity",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("check"),
    );
    let call = CallSplit::new(Some(10_000), Some(20_000), Some(50_000), Some(1_000)).unwrap();
    let mut paired_tokens = AgentTokenUsage::from_reading(ContextReading::provider_and_call(
        Occupancy::tokens(120_000),
        call,
        t,
    ));
    paired_tokens.context_window_size = Some(200_000);
    let mut paired_ctx = AgentContext::new("antigravity", t);
    paired_ctx.tokens = Some(paired_tokens);
    paired.attach_context(Some(paired_ctx));

    let mut paired_snapshot = snapshot_with(vec![paired]);
    paired_snapshot.theme.display.card_density = crate::config::CardDensityMode::Expanded;
    paired_snapshot.theme.display.context_meter.scale = crate::config::ContextMeterScale::Window;
    let paired_rendered =
        line_texts(&group_lines_at_width(&paired_snapshot, &theme, 0, 58)).join("\n");
    assert!(paired_rendered.contains("60.0%"), "{paired_rendered}");
    assert!(
        paired_rendered.contains("▤ 120k · ◌ 50k ◍ 20k ↘ 10k ↗ 1k"),
        "{paired_rendered}"
    );
    assert!(paired_rendered.contains('╺'), "{paired_rendered}");
}

#[test]
fn plugin_tokens_with_provider_percent_and_no_window_renders_count_and_gauge() {
    let theme = Theme::fixed(false);
    let mut row = agent(
        "plugin-1",
        "custom-plugin",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("check"),
    );
    row.usage = crate::agents::AgentUsageSummary::from_reading(
        crate::agents::context::reading::ContextReading::occupancy_only(
            crate::agents::context::reading::Occupancy::tokens(70_000),
            crate::agents::context::reading::OccupancyMeasure::ProviderFigure,
            fixed_now(),
        )
        .with_companion_percent(70.0),
    );

    let mut snapshot = snapshot_with(vec![row]);
    snapshot.theme.display.card_density = crate::config::CardDensityMode::Expanded;
    snapshot.theme.display.context_meter.scale = crate::config::ContextMeterScale::Window;
    let rendered = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 58)).join("\n");
    assert!(rendered.contains("70.0%"), "{rendered}");
    assert!(rendered.contains("▤ 70k"), "{rendered}");

    let mut windowed = agent(
        "plugin-2",
        "custom-plugin",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("check"),
    );
    windowed.usage = crate::agents::AgentUsageSummary::from_reading(
        crate::agents::context::reading::ContextReading::occupancy_only(
            crate::agents::context::reading::Occupancy::tokens(70_000),
            crate::agents::context::reading::OccupancyMeasure::ProviderFigure,
            fixed_now(),
        )
        .with_companion_percent(70.0),
    )
    .with_context_window(Some(200_000));
    let mut windowed_snapshot = snapshot_with(vec![windowed]);
    windowed_snapshot.theme.display.card_density = crate::config::CardDensityMode::Expanded;
    windowed_snapshot.theme.display.context_meter.scale = crate::config::ContextMeterScale::Window;
    let windowed_rendered =
        line_texts(&group_lines_at_width(&windowed_snapshot, &theme, 0, 58)).join("\n");
    assert!(windowed_rendered.contains("35.0%"), "{windowed_rendered}");
    assert!(windowed_rendered.contains("▤ 70k"), "{windowed_rendered}");
}

#[test]
fn unsupported_context_card_draws_dim_dash_without_changing_height() {
    for kind in ["amp", "minimax", "muse", "qoder"] {
        let state = agent(
            &format!("{kind}-1"),
            kind,
            AgentStatus::Running,
            Some("/repo/main"),
            Some("main"),
            Some("implement the fix"),
        );
        let snapshot = snapshot_with(vec![state]);
        for (no_color, glyph_set) in [(false, "unicode"), (true, "unicode"), (false, "nerd_font")] {
            let mut config = crate::config::ThemeConfig::default();
            config.glyphs.set = Some(glyph_set.to_owned());
            let theme = Theme::fixed_for_theme(no_color, &config);
            let lines = group_lines_at_width(&snapshot, &theme, 0, 54);
            let texts = line_texts(&lines);
            assert_eq!(texts.len(), 5, "{kind} {no_color} {glyph_set}:\n{texts:?}");
            let gauge = &lines[3];
            let tokens = &lines[4];
            let expected_style =
                theme.styled(Component::ValueUnsupported, theme.faint().add_modifier);
            let mark = theme.glyph(GlyphRole::ValueUnsupported);
            let empty_glyph = theme.glyph(GlyphRole::MeterContextEmpty);
            let filled_glyph = theme.glyph(GlyphRole::TokensFilled);

            assert!(
                !gauge.to_string().contains("0.0%"),
                "{kind} gauge must not draw 0.0%: {gauge}"
            );
            assert!(
                gauge.to_string().contains(mark),
                "{kind} gauge must draw unsupported mark: {gauge}"
            );
            let gauge_lead = gauge
                .spans
                .iter()
                .find(|span| span.content.as_ref() == empty_glyph)
                .expect("gauge empty lead");
            let gauge_mark = gauge
                .spans
                .iter()
                .find(|span| span.content.contains(mark))
                .expect("gauge unsupported mark");
            assert_eq!(gauge_lead.style.fg, expected_style.fg, "{kind} {no_color}");
            assert_eq!(gauge_mark.style.fg, expected_style.fg, "{kind} {no_color}");
            if no_color {
                assert!(gauge_lead.style.add_modifier.contains(Modifier::DIM));
                assert!(gauge_mark.style.add_modifier.contains(Modifier::DIM));
            }

            assert!(
                tokens
                    .to_string()
                    .contains(&format!("{filled_glyph} {mark}")),
                "{kind} tokens must draw dim dash: {tokens}"
            );
            assert!(
                !tokens.to_string().contains(&format!("{filled_glyph} 0")),
                "{kind} tokens must not draw zero: {tokens}"
            );
            let tokens_lead = tokens
                .spans
                .iter()
                .find(|span| span.content.as_ref() == filled_glyph)
                .expect("tokens lead");
            let tokens_mark = tokens
                .spans
                .iter()
                .find(|span| span.content.contains(mark))
                .expect("tokens unsupported mark");
            assert_eq!(tokens_lead.style.fg, expected_style.fg, "{kind} {no_color}");
            assert_eq!(tokens_mark.style.fg, expected_style.fg, "{kind} {no_color}");
        }

        let theme = truecolor_sidebar_theme();
        let rolls = CostRolls::default();
        let ctx = test_row_ctx(&snapshot, &theme, 54, 0, 0, &rolls);
        let mut pixels = MeterPixels::new(0x120000);
        pixels.begin_frame();
        let mut lines =
            worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, Some(&mut pixels))
                .lines;
        pixels.observe_frame(&mut lines, 54, u16::MAX);
        assert_eq!(
            pixels.visible_rasters().count(),
            0,
            "{kind} unsupported gauge must not intern a pixel bar"
        );
        assert!(
            lines[3]
                .to_string()
                .contains(theme.glyph(GlyphRole::ValueUnsupported)),
            "{kind} pixel-enabled frame keeps unsupported dash"
        );
    }

    let mut reported_amp = agent(
        "amp-reported",
        "amp",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("implement the fix"),
    );
    reported_amp.usage = AgentUsageSummary::from_tokens(50_000).with_context_window(Some(200_000));
    let snapshot = snapshot_with(vec![reported_amp]);
    let theme = Theme::fixed(false);
    let rendered = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 54)).join("\n");
    assert!(rendered.contains("25.0%"), "{rendered}");
    assert!(rendered.contains("▤ 50k"), "{rendered}");
}

#[test]
fn equal_card_inputs_render_alike_across_kinds_and_unsupported_differs_only_in_context() {
    use crate::agents::context::{ModelContextLimits, ResolvedContextLimits};
    use crate::agents::model_display::RenderedModel;
    use crate::agents::{CardValue, LaunchRecord, ValueState};
    use crate::config::ContextMeterScale;

    let theme = Theme::fixed(false);
    let build_snapshot = |kind: &str,
                          model: &str,
                          window: Option<u64>,
                          auto_compact: Option<u64>,
                          codex_limits: bool,
                          with_reading: bool| {
        let mut state = agent(
            &format!("{kind}-parity"),
            kind,
            AgentStatus::Running,
            Some("/repo/main"),
            Some("main"),
            Some("implement the fix"),
        );
        state.role = Some("seat".to_owned());
        state.model = Some(model.to_owned());
        state.effort = Some("high".to_owned());
        if let Some(point) = auto_compact {
            state.record = Some(Box::new(LaunchRecord {
                auto_compact: Some(point),
                ..Default::default()
            }));
        }
        if let Some(window) = window {
            state.usage = state.usage.with_context_window(Some(window));
        }
        if codex_limits || with_reading {
            let mut ctx = AgentContext::new(kind, fixed_now());
            ctx.model_id = Some(model.to_owned());
            if codex_limits {
                ctx.model_context_limits = Some(ModelContextLimits {
                    model: model.to_owned(),
                    max_window: window,
                    usable_percent: Some(100),
                    own_compact_limit: None,
                });
            }
            if with_reading {
                ctx.effort = Some("high".to_owned());
                ctx.cost = Some(AgentCost {
                    total_cost_usd: Some(1.25),
                    ..Default::default()
                });
                ctx.tokens = Some(AgentTokenUsage::from_tokens(50_000).with_context_window(window));
            }
            state.context = Some(ctx);
        }
        snapshot_with(vec![state])
    };
    let normalized = |snapshot: &SidebarSnapshot| {
        let row = snapshot.rows().next().expect("agent row");
        let card = row.as_agent().expect("agent card");
        let context = card.context.as_ref();
        let limits = ResolvedContextLimits::for_kind(
            row.name.as_str(),
            card.context_window(),
            card.auto_compact,
            card.usage.context_capacity,
            context,
        );
        let model = RenderedModel::from_observation(
            row.name.as_str(),
            context.and_then(|context| context.model_display_name.as_deref()),
            context.and_then(|context| context.model_id.as_deref()),
            card.model.as_deref(),
        );
        assert_eq!(model, row.display_model());
        (
            limits.window,
            limits.compaction,
            row.context_meter(ContextMeterScale::Compaction),
            row.context_meter(ContextMeterScale::Window),
            row.context_fill(),
            model,
        )
    };
    let context_states = |snapshot: &SidebarSnapshot| {
        let row = snapshot.rows().next().expect("agent row");
        (
            row.value_state(CardValue::ContextGauge, fixed_now()),
            row.value_state(CardValue::ContextTokens, fixed_now()),
        )
    };
    let render_card = |snapshot: &SidebarSnapshot| {
        line_texts(&group_lines_at_width(snapshot, &theme, 0, 54))
            .into_iter()
            .skip(1)
            .collect::<Vec<_>>()
    };

    for with_reading in [false, true] {
        let expected_state = if with_reading {
            ValueState::Reported
        } else {
            ValueState::Pending
        };

        let claude_compacted = build_snapshot(
            "claude",
            "claude-sonnet-4-6",
            with_reading.then_some(200_000),
            Some(170_000),
            false,
            with_reading,
        );
        let codex_compacted = build_snapshot(
            "codex",
            "Sonnet 4.6",
            Some(200_000),
            Some(170_000),
            true,
            with_reading,
        );
        let opencode_compacted = build_snapshot(
            "opencode",
            "Sonnet 4.6",
            Some(200_000),
            None,
            false,
            with_reading,
        );
        for (label, left, right) in [
            ("claude vs codex", &claude_compacted, &codex_compacted),
            ("codex vs opencode", &codex_compacted, &opencode_compacted),
            ("claude vs opencode", &claude_compacted, &opencode_compacted),
        ] {
            assert_eq!(
                context_states(left),
                (expected_state, expected_state),
                "{label} left with_reading={with_reading}"
            );
            assert_eq!(
                context_states(right),
                (expected_state, expected_state),
                "{label} right with_reading={with_reading}"
            );
            assert_eq!(
                normalized(left),
                normalized(right),
                "{label} normalized inputs with_reading={with_reading}"
            );
            assert_eq!(
                render_card(left),
                render_card(right),
                "{label} card parity with_reading={with_reading}"
            );
        }

        let claude_window_only = build_snapshot(
            "claude",
            "claude-sonnet-4-6",
            with_reading.then_some(200_000),
            None,
            false,
            with_reading,
        );
        let pi_window_only =
            build_snapshot("pi", "Sonnet 4.6", Some(200_000), None, false, with_reading);
        assert_eq!(
            context_states(&claude_window_only),
            (expected_state, expected_state)
        );
        assert_eq!(
            context_states(&pi_window_only),
            (expected_state, expected_state)
        );
        assert_eq!(
            normalized(&claude_window_only),
            normalized(&pi_window_only),
            "claude vs pi normalized inputs with_reading={with_reading}"
        );
        assert_eq!(
            render_card(&claude_window_only),
            render_card(&pi_window_only),
            "claude vs pi window-only parity with_reading={with_reading}"
        );
    }

    let claude_reported = build_snapshot(
        "claude",
        "claude-sonnet-4-6",
        Some(200_000),
        None,
        false,
        true,
    );
    let amp_reported = build_snapshot("amp", "Sonnet 4.6", Some(200_000), None, false, true);
    assert_eq!(
        context_states(&claude_reported),
        (ValueState::Reported, ValueState::Reported)
    );
    assert_eq!(
        context_states(&amp_reported),
        (ValueState::Reported, ValueState::Reported)
    );
    assert_eq!(normalized(&claude_reported), normalized(&amp_reported));
    assert_eq!(
        render_card(&claude_reported),
        render_card(&amp_reported),
        "a stored reading on an unsupported-gauge kind renders like a reads-context kind"
    );

    let codex_pending = build_snapshot("codex", "deepseek-r1", None, None, false, false);
    let opencode_pending = build_snapshot("opencode", "deepseek-r1", None, None, false, false);
    let amp_unsupported = build_snapshot("amp", "deepseek-r1", None, None, false, false);
    let qoder_unsupported = build_snapshot("qoder", "deepseek-r1", None, None, false, false);

    assert_eq!(
        context_states(&codex_pending),
        (ValueState::Pending, ValueState::Pending)
    );
    assert_eq!(
        context_states(&opencode_pending),
        (ValueState::Pending, ValueState::Pending)
    );
    assert_eq!(normalized(&codex_pending), normalized(&opencode_pending));
    assert_eq!(
        render_card(&codex_pending),
        render_card(&opencode_pending),
        "windowless pending codex and opencode cards render alike"
    );

    assert_eq!(
        context_states(&amp_unsupported),
        (ValueState::Unsupported, ValueState::Unsupported)
    );
    assert_eq!(
        context_states(&qoder_unsupported),
        (ValueState::Unsupported, ValueState::Unsupported)
    );
    assert_eq!(normalized(&amp_unsupported), normalized(&qoder_unsupported));
    assert_eq!(
        render_card(&amp_unsupported),
        render_card(&qoder_unsupported),
        "unsupported-gauge kinds with equal inputs render alike apart from identity and art"
    );

    assert_eq!(normalized(&codex_pending), normalized(&amp_unsupported));
    let pending = render_card(&codex_pending);
    let unsupported = render_card(&amp_unsupported);
    assert_eq!(
        pending,
        vec![
            "▌⣾ seat · DeepSeek R1 · high                         ▐",
            "▌  implement the fix                                 ▐",
            "▌  ▢ ────────────────────────────────────  0.0%      ▐",
            "▌  ▤ 0                                               ▐",
        ]
    );
    assert_eq!(
        unsupported,
        vec![
            "▌⣾ seat · DeepSeek R1 · high                         ▐",
            "▌  implement the fix                                 ▐",
            "▌  ▢ ────────────────────────────────────     –      ▐",
            "▌  ▤ –                                               ▐",
        ]
    );
}

#[test]
fn minimal_plugin_card_context_is_pending_then_reported_after_turn_end() {
    use crate::agents::registry::{find_definition, overlay_standard_test_plugins};
    use crate::agents::{CardValue, ValueState};

    let _plugins = overlay_standard_test_plugins();
    let plugin = find_definition("minimalbot").expect("minimalbot plugin");
    assert!(!plugin.spec().capabilities.reads_live_context);
    assert!(!plugin.spec().capabilities.account_login_surface);

    let theme = Theme::fixed(false);
    let pending_state = agent(
        "minimal-root",
        "minimalbot",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("implement the fix"),
    );
    let pending_snapshot = snapshot_with(vec![pending_state.clone()]);
    let pending_row = pending_snapshot.rows().next().expect("minimalbot row");
    assert_eq!(
        pending_row.value_state(CardValue::ContextGauge, fixed_now()),
        ValueState::Pending
    );
    assert_eq!(
        pending_row.value_state(CardValue::ContextTokens, fixed_now()),
        ValueState::Pending
    );
    let pending_text =
        line_texts(&group_lines_at_width(&pending_snapshot, &theme, 0, 54)).join("\n");
    assert!(pending_text.contains("0.0%"), "{pending_text}");
    assert!(pending_text.contains("▤ 0"), "{pending_text}");

    let payload = serde_json::json!({
        "protocol": 1,
        "hook_event_name": "turn_end",
        "session_id": "minimal-root",
        "total_tokens": 70_000,
        "context_window": 100_000
    });
    let obs = plugin
        .decode_hook("turn_end", &payload, &std::collections::BTreeMap::new())
        .expect("minimalbot turn_end decodes")
        .lifecycle()
        .cloned()
        .expect("lifecycle observation");
    let mut reported_state = pending_state;
    reported_state.usage = obs.usage;
    let reported_snapshot = snapshot_with(vec![reported_state]);
    let reported_row = reported_snapshot.rows().next().expect("minimalbot row");
    assert_eq!(
        reported_row.value_state(CardValue::ContextGauge, fixed_now()),
        ValueState::Reported
    );
    assert_eq!(
        reported_row.value_state(CardValue::ContextTokens, fixed_now()),
        ValueState::Reported
    );
    let reported_text =
        line_texts(&group_lines_at_width(&reported_snapshot, &theme, 0, 54)).join("\n");
    assert!(reported_text.contains("70.0%"), "{reported_text}");
    assert!(reported_text.contains("▤ 70k"), "{reported_text}");
}
