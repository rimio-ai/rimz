use super::*;
use crate::sidebar_pane::render::PresentationToggles;
use crate::sidebar_pane::render::ViewportRequest;
use crate::sidebar_pane::render::layout::text_width;
use crate::sidebar_pane::render::theme::Component;

#[test]
fn needs_you_header_names_asks_and_failures_together() {
    let snapshot = make_up_snapshot();
    let view = ViewState {
        toggles: PresentationToggles {
            make_up_filter: BodyFilter::NeedsYou.into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let screen =
        snapshot_to_screen_with_alert_and_ui(&snapshot, None, &view, &UiState::default(), 38, 20);
    assert!(screen.contains("needs-you"), "{screen}");
    assert_snapshot("needs_you_header", screen);
}

#[test]
fn make_up_counts_a_working_team_once_without_its_rest_buckets() {
    let mut members = vec![
        agent(
            "worker",
            "claude",
            AgentStatus::Running,
            Some("/repo/main"),
            Some("main"),
            Some("working"),
        ),
        agent(
            "rest",
            "claude",
            AgentStatus::Idle,
            Some("/repo/main"),
            Some("main"),
            None,
        ),
        agent(
            "done",
            "claude",
            AgentStatus::Success,
            Some("/repo/main"),
            Some("main"),
            None,
        ),
    ];
    for member in &mut members {
        member.team = Some("crew".to_owned());
    }
    let snapshot = snapshot_with(members);
    let screen = snapshot_to_screen(&snapshot, 64, 30);
    let buckets = screen.lines().nth(5).unwrap();
    assert!(
        buckets.contains("⢿ 1") && buckets.contains("○ 0") && buckets.contains("✓ 0"),
        "{screen}"
    );
}

#[test]
fn unread_done_context_does_not_animate_an_empty_success_bucket() {
    let mut members = vec![
        agent(
            "worker",
            "claude",
            AgentStatus::Running,
            Some("/repo/main"),
            Some("main"),
            None,
        ),
        agent(
            "done",
            "claude",
            AgentStatus::Success,
            Some("/repo/main"),
            Some("main"),
            None,
        ),
    ];
    for member in &mut members {
        member.team = Some("crew".to_owned());
    }
    let mut snapshot = snapshot_with(members);
    for row in std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    ) {
        row.unread = row.status() == Some(AgentStatus::Success);
    }
    let theme = Theme::fixed(false);
    let styles: Vec<_> = (0..32)
        .map(|phase| {
            let (lines, _) = fleet_header_lines(
                &theme,
                &snapshot.worktree_groups,
                snapshot.now,
                &BodyLens::default(),
                phase,
                62,
                None,
            );
            lines[0]
                .spans
                .iter()
                .find(|span| span.content.starts_with('✓'))
                .unwrap()
                .style
        })
        .collect();
    let mut read = snapshot.clone();
    for row in
        std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut read.worktree_groups)[0].rows)
    {
        row.unread = false;
    }
    let (lines, _) = fleet_header_lines(
        &theme,
        &read.worktree_groups,
        read.now,
        &BodyLens::default(),
        0,
        62,
        None,
    );
    let rest = lines[0]
        .spans
        .iter()
        .find(|span| span.content.starts_with('✓'))
        .unwrap()
        .style;
    assert!(
        styles.iter().all(|style| *style == rest),
        "zero-count success bucket must stay at rest"
    );
}

#[test]
fn unread_banner_counts_two_actionable_teammates_as_one_unit() {
    let mut snapshot = overflowing_fleet_with_unread_lead();
    let group = std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .find(|group| group.rows.iter().any(|row| row.unread))
        .unwrap();
    let rows = std::sync::Arc::make_mut(&mut group.rows);
    let lead = rows.iter_mut().find(|row| row.unread).unwrap();
    lead.as_agent_mut().unwrap().team = Some("crew".to_owned());
    let mut sibling = lead.clone();
    sibling.id.push_str("-sibling");
    sibling.name.push_str("-sibling");
    rows.insert(1, sibling);
    group.status_counts = crate::sidebar::test_support::status_counts_from_rows(&group.rows);
    let ui = ViewState {
        scroll_offset: 99,
        viewport: ViewportRequest {
            offset_authoritative: true,
            ..(selected_ui()).viewport.clone()
        },
        ..selected_ui()
    };
    let pane_ui = UiState::default();
    let screen = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 38, 20);
    assert!(screen.contains("↑ 1 need you"), "{screen}");
}

#[test]
fn hibernating_fleet_keeps_its_real_status_bucket() {
    let mut sleeper = agent(
        "cold",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("finished work"),
    );
    sleeper.hibernation = Some(crate::agents::state::Hibernation {
        since: fixed_now(),
        reclaimed_bytes: 300,
        wake_error: None,
        next_wake_at: None,
    });
    let screen = snapshot_to_screen(&snapshot_with(vec![sleeper]), 50, 20);
    assert!(screen.lines().nth(5).unwrap().contains("✓ 1"), "{screen}");
    assert!(!screen.lines().nth(5).unwrap().contains('❄'), "{screen}");
    assert_snapshot("hibernating_fleet", screen);
}

fn body_filter_hit(hit: &HitRegion) -> Option<&BodyFilter> {
    match &hit.target {
        HitTarget::BodyFilter(filter) => Some(filter),
        _ => None,
    }
}

/// The cockpit summary leads with today's sessions (`◎ N`, under the name)
/// over the live-agent count (`¤ N`); the cockpit below it splits the
/// make-up at a fixed height — the left cluster (`? ! ⏸ ✓`, each glyph
/// spaced from its count, a zero reading `? 0`) and the live-capacity tail
/// (`⢿ ○`) — so the body never shifts as agents change state.
#[test]
fn fleet_header_is_fixed_and_splits_the_make_up() {
    // Borderless layout: row 0 is the name, row 1 a blank line, row 2 the `◎`
    // summary, row 3 the `¤` summary, row 4 the hairline rule. An empty room
    // reads `◎ 0` on row 2 with no make-up beneath, so the body never moves.
    let empty = snapshot_with(Vec::new());
    let empty_screen = snapshot_to_screen(&empty, 40, 15);
    assert!(
        empty_screen.lines().nth(2).unwrap().contains("◎ 0"),
        "{empty_screen}"
    );
    assert!(
        empty_screen.lines().nth(3).unwrap().contains("¤ 0"),
        "{empty_screen}"
    );

    let working = agent(
        "w",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("a"),
    );
    let mut reasoning = agent(
        "t",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("b"),
    );
    // The thinking head is a per-row animation, never a cockpit bucket: a
    // pre-edit turn still tallies as working.
    reasoning.phase = crate::agents::TurnPhase::Reasoning;
    let snapshot = snapshot_with(vec![working, reasoning]);
    let screen = snapshot_to_screen(&snapshot, 44, 15);
    // Row 2 is the `◎` summary, row 3 the `¤` summary; row 5 is the bucket
    // make-up (row 1 is the blank line, row 4 the hairline rule).
    assert!(screen.lines().nth(3).unwrap().contains("¤ 2"), "{screen}");
    let buckets = screen.lines().nth(5).unwrap();
    // The make-up shows the attention and parked/done buckets first, then the
    // live-capacity tail; both running agents tally into the one working (⢿)
    // bucket.
    assert!(buckets.contains("? 0"), "{buckets}");
    assert!(buckets.contains("! 0"), "{buckets}");
    // The paused glyph carries the U+FE0E text-presentation selector.
    assert!(buckets.contains("⏸\u{FE0E} 0"), "{buckets}");
    assert!(buckets.contains("✓ 0"), "{buckets}");
    assert!(buckets.contains("⢿ 2"), "{buckets}");
    let sleeping_bucket = format!("{} 0", Theme::fixed(false).glyph(GlyphRole::StatusSleeping));
    assert!(buckets.contains(&sleeping_bucket), "{buckets}");
    assert!(!buckets.contains("❄ 0"), "{buckets}");
    assert!(buckets.contains("○ 0"), "{buckets}");
    let bucket_positions = [
        buckets.find("? 0").expect("waiting bucket"),
        buckets.find("! 0").expect("failed bucket"),
        buckets.find("⏸\u{FE0E} 0").expect("paused bucket"),
        buckets.find("✓ 0").expect("success bucket"),
        buckets.find("⢿ 2").expect("running bucket"),
        buckets.find(&sleeping_bucket).expect("sleeping bucket"),
        buckets.find("○ 0").expect("idle bucket"),
    ];
    assert!(
        bucket_positions.windows(2).all(|pair| pair[0] < pair[1]),
        "make-up order is waiting failed paused success | running sleeping idle: {buckets}"
    );
    assert!(!buckets.contains('⠁'), "no thinking bucket: {buckets}");
    // The default selection lands on the first row, so its worktree reads as
    // one lane: the header gains the dotted seal and a `▎` lane spine.
    assert!(
        screen.lines().any(|line| line.contains("main")),
        "fleet header wrapped or shifted:\n{screen}"
    );
    assert!(
        screen.contains('▎'),
        "the selected worktree shows the lane spine:\n{screen}"
    );
}

#[test]
fn cockpit_reads_workspace_tally_while_store_reads_global_tally() {
    let mut snapshot = snapshot_with(Vec::new());
    snapshot.value_tally = Some(bottom_tally().into());
    let headline = crate::SpendWindow {
        usd: 1.23,
        tokens: 30_000,
        input: 20_000,
        output: 10_000,
        cache_read: 5_000,
        sessions: 2,
        ..Default::default()
    };
    snapshot.workspace_value_tally = Some(
        crate::SpendTally {
            headline: headline.clone(),
            week: headline.clone(),
            month: headline.clone(),
            year: headline,
            ..Default::default()
        }
        .into(),
    );

    let rendered = snapshot_to_screen(&snapshot, 60, 14);
    let summary = rendered.lines().nth(2).unwrap();
    let spend = rendered.lines().nth(3).unwrap();

    assert!(summary.contains("◎ 2"), "scoped sessions:\n{rendered}");
    assert!(summary.contains("30k"), "scoped tokens:\n{rendered}");
    assert!(
        spend.contains("$1.23"),
        "scoped headline spend:\n{rendered}"
    );
    assert!(
        rendered.contains("$12.34") && rendered.contains("$56.78"),
        "global store week/month stay visible:\n{rendered}"
    );
}

#[test]
fn cockpit_summary_narrows_its_breakdown_where_the_full_one_stops_fitting() {
    let theme = Theme::fixed(false);
    let headline = crate::SpendWindow {
        sessions: 3,
        tokens: 12_000,
        input: 4_000,
        output: 2_000,
        cache_read: 6_000,
        ..Default::default()
    };
    let summary = |width| {
        let line = crate::sidebar_pane::render::sections::cockpit_summary_line(
            &theme,
            3,
            Some(&headline),
            width,
        );
        line_texts(&[line]).pop().unwrap()
    };
    let full = text_width("◎ 3") + 1 + text_width("◇ 12k ↘ 4k ↗ 2k ◌ 6k");
    for (width, full_detail) in [(full - 1, false), (full, true), (full + 1, true)] {
        let text = summary(width);
        assert_eq!(text_width(&text), width, "{width}: {text:?}");
        assert_eq!(text.contains('↘'), full_detail, "{width}: {text:?}");
        assert!(
            text.starts_with("◎ 3") && text.contains("◇ 12k"),
            "{width}: {text:?}"
        );
        assert!(text.ends_with("◌ 6k"), "{width}: {text:?}");
    }
}

#[test]
fn cockpit_healthy_daily_cap_stays_quiet_on_headline_spend() {
    let mut snapshot = snapshot_with(Vec::new());
    snapshot.today_spend_live_usd = Some(1.25);
    snapshot.today_spend_epoch_secs = Some(10);
    snapshot.fleet_day_spend_usd = Some(41.20);
    snapshot.fleet_day_spend_epoch_secs = Some(20);
    snapshot.fleet_budget = Some(crate::store::snapshot::DailyBudgetView {
        cap_usd: 50.0,
        spend_usd: 41.20,
        parked: false,
    });

    let rendered = snapshot_to_screen(&snapshot, 60, 14);
    let spend = rendered.lines().nth(3).expect("cockpit spend row");
    assert!(spend.contains("$1.25"), "{rendered}");
    assert!(
        !spend.contains(" of "),
        "healthy cap stays quiet: {rendered}"
    );
}

#[test]
fn cockpit_tripped_daily_cap_uses_day_spend_and_names_the_cap() {
    let mut snapshot = snapshot_with(Vec::new());
    snapshot.today_spend_live_usd = Some(1.25);
    snapshot.today_spend_epoch_secs = Some(10);
    snapshot.fleet_day_spend_usd = Some(41.20);
    snapshot.fleet_day_spend_epoch_secs = Some(20);
    snapshot.fleet_budget = Some(crate::store::snapshot::DailyBudgetView {
        cap_usd: 50.0,
        spend_usd: 41.20,
        parked: true,
    });

    let rendered = snapshot_to_screen(&snapshot, 60, 14);
    let spend = rendered.lines().nth(3).expect("cockpit spend row");
    assert!(spend.contains("$41.20 of $50/day"), "{rendered}");
}
/// The read cockpit `?`/`!` buckets hold their fixed semantic tone at rest —
/// `?` yellow — regardless of how old the oldest contributing row is.
#[test]
fn attention_bucket_holds_a_fixed_tone() {
    let theme = Theme::fixed(false);
    let bucket_fg = |idle_secs: u64| {
        let mut waiting = agent(
            "w",
            "claude",
            AgentStatus::Waiting,
            Some("/repo/main"),
            Some("main"),
            Some("a"),
        );
        waiting.last_activity = fixed_now() - Duration::from_secs(idle_secs);
        let snapshot = snapshot_with(vec![waiting]);
        fleet_header_lines(
            &theme,
            &snapshot.worktree_groups,
            snapshot.now,
            &BodyLens::default(),
            0,
            60,
            None,
        )
        .0
        .iter()
        .flat_map(|line| line.spans.iter())
        .find(|span| span.content.contains('?'))
        .map(|span| span.style.fg)
        .expect("the make-up line carries the ? bucket")
    };
    for idle_secs in [5 * 60, 40 * 60, 2 * 60 * 60] {
        assert_eq!(
            bucket_fg(idle_secs),
            theme.warn(Modifier::empty()).fg,
            "the ? bucket holds yellow at {idle_secs}s, no age slide",
        );
    }
}
/// State glyphs keep their cockpit tier. A zero bucket keeps its resting style
/// and rests only its count at the soft stat tier; idle's glyph and count read
/// at that same soft tier, while the colored states keep their semantic tone.
#[test]
fn state_glyphs_keep_their_cockpit_tier() {
    let theme = Theme::fixed(false);
    // A room with one working agent: every bucket but `⢿` is zero.
    let working = agent(
        "w",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("a"),
    );
    let snapshot = snapshot_with(vec![working]);
    let lines = fleet_header_lines(
        &theme,
        &snapshot.worktree_groups,
        snapshot.now,
        &BodyLens::default(),
        0,
        60,
        None,
    )
    .0;
    let spans: Vec<_> = lines.iter().flat_map(|line| line.spans.iter()).collect();
    let glyph_style = |glyph: &str| {
        spans
            .iter()
            .find(|span| span.content.as_ref() == glyph)
            .map(|span| span.style)
            .unwrap_or_else(|| panic!("a zero bucket splits the {glyph} glyph from its count"))
    };
    assert_eq!(
        glyph_style("?"),
        theme.warn(Modifier::empty()),
        "a zero ? bucket rests at its yellow floor, unbolded"
    );
    assert_eq!(
        glyph_style("✓"),
        theme.good(Modifier::empty()),
        "a zero ✓ bucket keeps the quiet success tone at full strength"
    );
    assert_eq!(
        glyph_style("○"),
        theme.body(),
        "a zero idle bucket carries the soft stat gray"
    );
    let zero_counts: Vec<_> = spans
        .iter()
        .filter(|span| span.content.as_ref() == " 0")
        .collect();
    assert!(!zero_counts.is_empty(), "zero buckets render their counts");
    assert!(
        zero_counts.iter().all(|span| span.style == theme.body()),
        "zero counts rest at the soft stat tier"
    );
    assert_eq!(labels::status_style(&theme, AgentStatus::Idle).fg, None);
    assert_eq!(
        glyph_style(theme.glyph(GlyphRole::StatusSleeping)),
        labels::status_style(&theme, AgentStatus::Sleeping),
        "sleeping keeps its cool tone even in an empty bucket"
    );
    let text = line_texts(&lines).join("\n");
    assert!(
        text.find(theme.glyph(GlyphRole::StatusWorking)).unwrap()
            < text.find(theme.glyph(GlyphRole::StatusSleeping)).unwrap()
    );
    assert!(
        text.find(theme.glyph(GlyphRole::StatusSleeping)).unwrap()
            < text.find(theme.glyph(GlyphRole::StatusIdle)).unwrap()
    );
    assert_eq!(
        labels::status_style(&theme, AgentStatus::Success),
        theme.good(Modifier::empty()),
        "success keeps the quiet success tone at full strength"
    );
}
/// With color, a make-up pick changes fill and weight only: whichever bucket
/// is active, the line renders glyph-for-glyph identical text and every hit
/// covers the same `glyph count` footprint, so a filter change moves no cells.
#[test]
fn make_up_filter_keeps_every_glyph_still_across_picks() {
    let theme = Theme::fixed(false);
    let snapshot = make_up_snapshot();
    let compose = |filter| {
        fleet_header_lines(
            &theme,
            &snapshot.worktree_groups,
            snapshot.now,
            &BodyLens {
                filter,
                ..Default::default()
            },
            0,
            38,
            None,
        )
    };
    let (resting_lines, resting_hits) = compose(None);
    let (failed_lines, failed_hits) = compose(Some(BodyFilter::Status(AgentStatus::Failed)));
    let (running_lines, running_hits) = compose(Some(BodyFilter::Status(AgentStatus::Running)));
    let resting = make_up_text(&resting_lines);
    let failed = make_up_text(&failed_lines);
    let running = make_up_text(&running_lines);
    assert_eq!(resting, failed, "the failed pick moves no glyphs");
    assert_eq!(resting, running, "the running pick moves no glyphs");
    assert_eq!(
        resting_hits, failed_hits,
        "the failed pick keeps click targets fixed"
    );
    assert_eq!(
        resting_hits, running_hits,
        "the running pick keeps click targets fixed"
    );
    assert!(
        [resting.as_str(), failed.as_str(), running.as_str()]
            .iter()
            .all(|text| !text.contains('┤')),
        "with color, no caps paint:\n{resting}\n{failed}\n{running}"
    );
    for (lines, hits, status, expected) in [
        (&failed_lines, &failed_hits, AgentStatus::Failed, "! 1"),
        (&running_lines, &running_hits, AgentStatus::Running, "⢿ 1"),
    ] {
        let text = make_up_text(lines);
        let hit = hits
            .iter()
            .find(|hit| body_filter_hit(hit).copied() == Some(BodyFilter::Status(status)))
            .expect("active bucket keeps its hit");
        let footprint = text_cell_range(&text, hit.columns.start, hit.columns.end);
        assert_eq!(footprint, expected, "hit covers the fixed bucket");
    }
}
/// Under `NO_COLOR` the chip fill drops, so reverse-video marks the same fixed
/// `glyph count` cells instead of adding caps that would move the bucket text.
#[test]
fn make_up_filter_no_color_marks_the_fixed_bucket_cells() {
    let theme = Theme::fixed(true);
    let snapshot = make_up_snapshot();
    let (resting_lines, resting_hits) = fleet_header_lines(
        &theme,
        &snapshot.worktree_groups,
        snapshot.now,
        &BodyLens::default(),
        0,
        38,
        None,
    );
    let (lines, hits) = fleet_header_lines(
        &theme,
        &snapshot.worktree_groups,
        snapshot.now,
        &BodyLens::from(BodyFilter::Status(AgentStatus::Failed)),
        0,
        38,
        None,
    );
    assert_eq!(resting_hits, hits, "the pick keeps click targets fixed");
    let text = make_up_text(&lines);
    assert_eq!(
        make_up_text(&resting_lines),
        text,
        "the pick moves no glyphs under NO_COLOR"
    );
    assert!(
        !text.contains('┤'),
        "caps would move the bucket text:\n{text}"
    );
    let hit = hits
        .iter()
        .find(|hit| body_filter_hit(hit).copied() == Some(BodyFilter::Status(AgentStatus::Failed)))
        .expect("the picked bucket keeps its hit");
    let footprint = text_cell_range(&text, hit.columns.start, hit.columns.end);
    assert_eq!(footprint, "! 1", "the hit covers the fixed bucket");
    let active = lines[0]
        .spans
        .iter()
        .find(|span| span.content.as_ref() == "! 1")
        .expect("the active bucket stays one span");
    assert!(
        active.style.add_modifier.contains(Modifier::REVERSED),
        "NO_COLOR marks the active fixed cells by modifier"
    );
}

#[test]
fn selected_idle_filter_preserves_soft_gray_with_reverse_video() {
    let theme = Theme::fixed(false);
    let idle = agent(
        "idle-1",
        "codex",
        AgentStatus::Idle,
        Some("/repo/main"),
        Some("main"),
        Some("resting"),
    );
    let snapshot = snapshot_with(vec![idle]);
    let (lines, _) = fleet_header_lines(
        &theme,
        &snapshot.worktree_groups,
        snapshot.now,
        &BodyLens::from(BodyFilter::Status(AgentStatus::Idle)),
        0,
        44,
        None,
    );
    let active = lines[0]
        .spans
        .iter()
        .find(|span| span.content.as_ref() == "○ 1")
        .expect("the selected idle bucket stays one span");
    assert_eq!(active.style.fg, theme.body().fg);
    assert!(
        active.style.add_modifier.contains(Modifier::REVERSED)
            && active.style.add_modifier.contains(Modifier::BOLD),
        "selected idle uses soft gray plus weight and reverse video"
    );
}

/// A zero bucket emits no hit — inert, as if not a tab — and every emitted
/// hit's column range covers exactly its bucket's `glyph count` text, in the
/// left cluster (content-absolute) and the right (offset to wherever
/// `pin_right` landed it) alike.
#[test]
fn make_up_zero_buckets_emit_no_hit_and_hits_cover_their_text() {
    let theme = Theme::fixed(false);
    let snapshot = make_up_snapshot();
    let (lines, hits) = fleet_header_lines(
        &theme,
        &snapshot.worktree_groups,
        snapshot.now,
        &BodyLens::default(),
        0,
        38,
        None,
    );
    let text = make_up_text(&lines);
    assert_eq!(
        hits.iter()
            .filter_map(body_filter_hit)
            .copied()
            .collect::<Vec<_>>(),
        vec![
            BodyFilter::Status(AgentStatus::Failed),
            BodyFilter::Status(AgentStatus::Running),
        ],
        "only the non-zero buckets are tabs"
    );
    for hit in &hits {
        let footprint = text_cell_range(&text, hit.columns.start, hit.columns.end);
        let Some(BodyFilter::Status(status)) = body_filter_hit(hit).copied() else {
            panic!("fleet line emits only status buckets");
        };
        assert_eq!(
            footprint,
            format!("{} 1", labels::status_glyph(&theme, status)),
            "the hit sits exactly on its bucket:\n{text}"
        );
    }

    let mut snapshot = snapshot_with(vec![agent(
        "done",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        None,
    )]);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].inactive =
        Some(crate::store::snapshot::SidebarInactive::Landed);
    let screen = snapshot_to_screen(&snapshot, 54, 20);
    assert!(screen.lines().nth(3).unwrap().contains("¤ 1"), "{screen}");
    assert!(
        screen.lines().nth(5).unwrap().contains("✓ 0"),
        "landed-only rooms retain the make-up line: {screen}"
    );
    let (_, hits) = fleet_header_lines(
        &theme,
        &snapshot.worktree_groups,
        snapshot.now,
        &BodyLens::default(),
        0,
        54,
        None,
    );
    assert!(
        hits.iter()
            .all(|hit| body_filter_hit(hit) != Some(&BodyFilter::Status(AgentStatus::Success)))
    );
}
/// A bucket the width clips keeps no hit — dropped whole rather than left
/// aimed past the visible edge, the tab rail's drop-whole-tab rule.
#[test]
fn make_up_clipped_bucket_drops_its_hit() {
    let theme = Theme::fixed(false);
    let snapshot = make_up_snapshot();
    // 18 columns forces the left-packed fallback and clips the live-capacity tail, so
    // the right-cluster `⢿ 1` bucket falls past the edge.
    let (_, hits) = fleet_header_lines(
        &theme,
        &snapshot.worktree_groups,
        snapshot.now,
        &BodyLens::default(),
        0,
        18,
        None,
    );
    assert!(
        hits.iter().all(|hit| usize::from(hit.columns.end) <= 18),
        "no hit points past the visible edge: {hits:?}"
    );
    assert_eq!(
        hits.iter()
            .filter_map(body_filter_hit)
            .copied()
            .collect::<Vec<_>>(),
        vec![BodyFilter::Status(AgentStatus::Failed)],
        "the clipped working bucket keeps no hit"
    );
}

#[test]
fn make_up_buckets_pulse_only_while_unread() {
    let theme = Theme::fixed(false);
    let mut snapshot = make_up_snapshot();
    let bucket_style = |snapshot: &SidebarSnapshot, content: &str, animation_phase| {
        fleet_header_lines(
            &theme,
            &snapshot.worktree_groups,
            snapshot.now,
            &BodyLens::default(),
            animation_phase,
            44,
            lead_unread(&snapshot.worktree_groups).map(|(_, status)| status),
        )
        .0
        .into_iter()
        .flat_map(|line| line.spans)
        .find(|span| span.content.as_ref() == content)
        .unwrap_or_else(|| panic!("{content} bucket"))
        .style
    };
    let read: Vec<_> = (0..32)
        .map(|phase| bucket_style(&snapshot, "! 1", phase))
        .collect();
    assert!(read.iter().all(|style| style.add_modifier.is_empty()));
    assert!(
        read.iter().all(|style| style.fg == read[0].fg),
        "read buckets stay static phase to phase"
    );

    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .flat_map(|group| std::sync::Arc::make_mut(&mut group.rows).iter_mut())
        .find(|row| row.status() == Some(AgentStatus::Failed))
        .expect("failed row")
        .unread = true;
    let unread: Vec<_> = (0..32)
        .map(|phase| bucket_style(&snapshot, "! 1", phase))
        .collect();
    // At indexed depth the unread effect (the default shimmer here) rides weight,
    // not color: the moving beam bolds the cell as it passes, leaves it plain
    // otherwise, never dims, and holds the bucket's tone throughout.
    assert!(
        unread
            .iter()
            .any(|style| style.add_modifier == Modifier::BOLD),
        "an unread bucket bolds as the beam passes"
    );
    assert!(
        unread.iter().any(|style| style.add_modifier.is_empty()),
        "and rests plain between passes — a weight cue, not constant bold"
    );
    assert!(
        unread
            .iter()
            .all(|style| !style.add_modifier.contains(Modifier::DIM))
    );
    assert!(
        unread.iter().all(|style| style.fg == unread[0].fg),
        "the indexed fallback keeps the bucket's tone — the cue is weight"
    );

    let mut success = agent(
        "done",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("finished"),
    );
    success.last_activity = fixed_now() - Duration::from_secs(5 * 60);
    let mut success_snapshot = snapshot_with(vec![success]);
    let read_success: Vec<_> = (0..32)
        .map(|phase| bucket_style(&success_snapshot, "✓ 1", phase))
        .collect();
    assert!(
        read_success
            .iter()
            .all(|style| style == &labels::status_rest_style(&theme, AgentStatus::Success))
    );

    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut success_snapshot.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    let unread_success: Vec<_> = (0..32)
        .map(|phase| bucket_style(&success_snapshot, "✓ 1", phase))
        .collect();
    // An unread result is a look, not an act, so the success bucket never leads —
    // it settles to the steady bright crest: held bold throughout, the success
    // tone constant, the moving beam reserved for the lead actionable bucket.
    assert!(
        unread_success
            .iter()
            .all(|style| style.add_modifier == Modifier::BOLD),
        "unread success holds a steady bold crest, never resting plain"
    );
    assert!(
        unread_success
            .iter()
            .all(|style| style.fg == unread_success[0].fg),
        "the success tone holds steady — bright, not a moving beam"
    );

    let mut running_snapshot = make_up_snapshot();
    std::sync::Arc::make_mut(&mut running_snapshot.worktree_groups)
        .iter_mut()
        .flat_map(|group| std::sync::Arc::make_mut(&mut group.rows).iter_mut())
        .find(|row| row.status() == Some(AgentStatus::Running))
        .expect("running row")
        .unread = true;
    let unread_running: Vec<_> = (0..32)
        .map(|phase| bucket_style(&running_snapshot, "⢿ 1", phase))
        .collect();
    assert!(
        unread_running
            .iter()
            .all(|style| style.add_modifier == Modifier::BOLD),
        "recovered unread running rows hold a steady crest in the working bucket"
    );

    let mut idle = agent(
        "idle",
        "claude",
        AgentStatus::Idle,
        Some("/repo/main"),
        Some("main"),
        Some("idle"),
    );
    idle.last_activity = fixed_now() - Duration::from_secs(5 * 60);
    let mut idle_snapshot = snapshot_with(vec![idle]);
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut idle_snapshot.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    let unread_idle: Vec<_> = (0..32)
        .map(|phase| bucket_style(&idle_snapshot, "○ 1", phase))
        .collect();
    assert!(
        unread_idle
            .iter()
            .all(|style| style.add_modifier == Modifier::BOLD),
        "recovered unread idle rows hold a steady crest in the idle bucket"
    );
}

#[test]
fn cockpit_spend_has_only_agents_prs_and_spend() {
    let mut snapshot = make_up_snapshot();
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state =
        Some(crate::store::snapshot::WorktreePrState::Open);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .flat_map(|group| std::sync::Arc::make_mut(&mut group.rows).iter_mut())
        .find(|row| row.status() == Some(AgentStatus::Failed))
        .expect("failed row")
        .unread = true;

    let screen = snapshot_to_screen(&snapshot, 38, 20);
    assert!(
        screen.lines().any(|line| line.contains("¤ 2 ⑃ 1")),
        "live-agent summary carries no unread chip:\n{screen}"
    );

    let top = super::super::compose::top_lines(
        &snapshot,
        &ViewState::default(),
        38,
        &Theme::fixed(false),
    );
    assert!(
        !top.interactions
            .regions()
            .iter()
            .any(|hit| body_filter_hit(hit) == Some(&BodyFilter::Unread))
    );
}

#[test]
fn render_cockpit_counts_open_prs_including_inactive_lanes() {
    let mut snapshot = make_up_snapshot();
    let mut merged = snapshot.worktree_groups[0].clone();
    merged.key.push_str("-merged");
    merged.label.push_str("-merged");
    merged.pr_state = Some(crate::store::snapshot::WorktreePrState::Merged);
    merged.pr_number = Some(303);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state =
        Some(crate::store::snapshot::WorktreePrState::Open);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_number = Some(101);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].inactive =
        Some(crate::store::snapshot::SidebarInactive::Landed);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].pr_state =
        Some(crate::store::snapshot::WorktreePrState::Open);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[1].pr_number = Some(202);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups).push(merged);

    let screen = snapshot_to_screen(&snapshot, 38, 20);
    let spend = screen
        .lines()
        .find(|line| line.contains('¤'))
        .expect("cockpit spend line");
    assert!(spend.contains("⑃ 2"), "two open lane PRs count:\n{screen}");
    assert!(
        !spend.contains('#'),
        "the aggregate omits lane PR numbers:\n{screen}"
    );
}

fn open_group(
    snapshot: &SidebarSnapshot,
    key: &str,
    number: Option<u64>,
) -> crate::store::snapshot::SidebarWorktreeGroup {
    let mut group = snapshot.worktree_groups[0].clone();
    group.key = key.to_owned();
    group.label = key.to_owned();
    group.pr_state = Some(crate::store::snapshot::WorktreePrState::Open);
    group.pr_number = number;
    group.pr_url = number.map(pr_url);
    group
}

fn pr_url(number: u64) -> String {
    format!("https://github.com/acme/app/pull/{number}")
}

fn stack_pr(number: u64) -> crate::store::snapshot::StackPr {
    crate::store::snapshot::StackPr {
        number,
        url: Some(pr_url(number)),
    }
}

#[test]
fn render_cockpit_counts_stacked_prs() {
    let mut snapshot = make_up_snapshot();
    let mut phase2 = open_group(&snapshot, "lsp-phase2", Some(554));
    phase2.pr_stack.below = vec![stack_pr(552), stack_pr(553)];
    let docs = open_group(&snapshot, "docs", Some(569));
    let cockpit = open_group(&snapshot, "cockpit", Some(559));
    snapshot.worktree_groups = vec![phase2, docs, cockpit].into();

    let screen = snapshot_to_screen(&snapshot, 38, 20);
    let spend = screen
        .lines()
        .find(|line| line.contains('¤'))
        .expect("cockpit spend line");
    assert!(
        spend.contains("⑃ 5"),
        "stacked PRs count:
{screen}"
    );
}

#[test]
fn open_pr_total_counts_distinct_open_prs() {
    let snapshot = make_up_snapshot();
    let mut base = open_group(&snapshot, "base", Some(10));
    base.pr_stack.above = vec![vec![stack_pr(11)], vec![stack_pr(12), stack_pr(13)]];
    let mut groups = vec![base];
    assert_eq!(
        open_pr_total(&groups),
        4,
        "every above level and fork counts"
    );

    groups.push(open_group(&snapshot, "fork", Some(12)));
    assert_eq!(
        open_pr_total(&groups),
        4,
        "a stacked PR with its own worktree counts once"
    );

    let mut other_repo = open_group(&snapshot, "other-repo", Some(12));
    other_repo.pr_url = Some("https://github.com/acme/lib/pull/12".to_owned());
    groups.push(other_repo);
    assert_eq!(
        open_pr_total(&groups),
        5,
        "same number in another repo counts"
    );

    groups.push(open_group(&snapshot, "unnumbered", None));
    assert_eq!(
        open_pr_total(&groups),
        6,
        "an unnumbered open PR counts once"
    );

    let mut merged = open_group(&snapshot, "merged", Some(20));
    merged.pr_state = Some(crate::store::snapshot::WorktreePrState::Merged);
    merged.pr_stack.below = vec![stack_pr(21)];
    assert_eq!(open_pr_total(&[merged]), 0, "non-open groups add nothing");
}

#[test]
fn cockpit_pr_attention_uses_the_worst_open_verdict() {
    use crate::store::snapshot::{WorktreeCi::*, WorktreePrQueue::Dequeued, WorktreePrState::*};
    let snapshot = make_up_snapshot();
    let mut readings = Vec::new();
    let mut expected = Vec::new();
    for (first, second, queue, conflicting, state, component) in [
        (
            Some(Passing),
            Some(Passing),
            None,
            false,
            Open,
            Component::WorktreeCiPassing,
        ),
        (
            Some(Passing),
            None,
            None,
            false,
            Open,
            Component::WorktreePrOpen,
        ),
        (
            Some(Passing),
            Some(Pending),
            None,
            false,
            Open,
            Component::WorktreeCiPending,
        ),
        (
            Some(Failing),
            Some(Pending),
            None,
            false,
            Open,
            Component::WorktreeCiFailing,
        ),
        (
            Some(Failing),
            None,
            None,
            true,
            Open,
            Component::WorktreeCiFailing,
        ),
        (
            Some(Passing),
            Some(Passing),
            Some(Dequeued),
            true,
            Open,
            Component::WorktreeCiFailing,
        ),
        (
            Some(Passing),
            Some(Pending),
            None,
            true,
            Open,
            Component::WorktreePrConflict,
        ),
        (
            Some(Passing),
            Some(Passing),
            None,
            true,
            Open,
            Component::WorktreePrConflict,
        ),
        (
            Some(Passing),
            None,
            None,
            true,
            Open,
            Component::WorktreePrConflict,
        ),
        (None, None, None, false, Closed, Component::WorktreePrOpen),
        (
            Some(Passing),
            None,
            None,
            true,
            Closed,
            Component::WorktreeCiPassing,
        ),
    ] {
        let mut groups = vec![
            open_group(&snapshot, "first", Some(1)),
            open_group(&snapshot, "second", Some(2)),
        ];
        groups[0].ci = first;
        groups[0].pr_queue = queue;
        groups[1].ci = second;
        groups[1].pr_conflicting = conflicting;
        groups[1].pr_state = Some(state);
        readings.push(open_pr_attention(&groups));
        expected.push(component);
    }
    assert_eq!(readings, expected);
}

#[test]
fn render_cockpit_conflict_tone_and_picked_chip() {
    let mut snapshot = make_up_snapshot();
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.pr_state = Some(crate::store::snapshot::WorktreePrState::Open);
    group.pr_conflicting = true;
    group.ci = None;
    let theme = Theme::fixed(false);
    let tone = theme.component(Component::WorktreePrConflict);
    let mut readings = Vec::new();
    let mut expected = Vec::new();
    for picked in [false, true] {
        let mut view = ViewState::default();
        if picked {
            view.toggles.make_up_filter = BodyLens::from(BodyFilter::OpenPr);
        }
        let top = super::super::compose::top_lines(&snapshot, &view, 38, &theme);
        let line = top
            .lines
            .iter()
            .find(|line| line.spans.iter().any(|span| span.content.as_ref() == "⑃"))
            .unwrap();
        let pr = line
            .spans
            .iter()
            .position(|span| span.content.as_ref() == "⑃")
            .unwrap();
        readings.push((line.spans[pr].style, line.spans[pr + 1].style));
        expected.push(if picked {
            let style = theme.picked_chip(tone, Modifier::BOLD);
            (style, style)
        } else {
            (theme.style(tone, Modifier::empty()), theme.body())
        });
    }
    assert_eq!(readings, expected);
}

#[test]
fn render_cockpit_uses_dedicated_nerd_font_pr_glyph() {
    let mut snapshot = make_up_snapshot();
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state =
        Some(crate::store::snapshot::WorktreePrState::Open);
    snapshot.theme.glyphs.set = Some("nerd_font".to_owned());

    let screen = snapshot_to_screen(&snapshot, 38, 20);
    let spend = screen
        .lines()
        .find(|line| line.contains('\u{ee9c}'))
        .expect("cockpit spend line");
    assert!(spend.contains("\u{efa0} 1"), "git-alt PR tally:\n{screen}");
    assert!(
        !spend.contains("\u{f407}"),
        "worktree PR octicon stays out of the cockpit:\n{screen}"
    );
}

#[test]
fn render_cockpit_hides_zero_open_prs() {
    let screen = snapshot_to_screen(&make_up_snapshot(), 38, 20);
    let spend = screen
        .lines()
        .find(|line| line.contains('¤'))
        .expect("cockpit spend line");
    assert!(!spend.contains('⑃'), "zero open PRs stay hidden:\n{screen}");
}

/// The directional `N need you` jump banner appears when the lead leaves the viewport and
/// stays hidden while scroll-to-top already shows it.
#[test]
fn unread_jump_banner_shows_only_when_the_lead_is_scrolled_off() {
    let snapshot = overflowing_fleet_with_unread_lead();

    let screen = snapshot_to_screen(&snapshot, 38, 20);
    assert!(
        !screen.contains("need you"),
        "banner stays hidden when the top-ranked lead is visible:\n{screen}"
    );

    let ui = ViewState {
        selected_index: Some(0),
        scroll_offset: 99,
        viewport: ViewportRequest {
            offset_authoritative: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let pane_ui = UiState::default();
    let screen = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 38, 20);
    assert!(
        screen.contains("↑ 1 need you"),
        "banner appears when wheel-pinned past the lead:\n{screen}"
    );
    assert_snapshot("unread_banner_above", screen);
}

#[test]
fn unread_banner_points_below_or_to_the_filter_hidden_lead() {
    let mut snapshot = overflowing_fleet_with_unread_lead();
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    let rows = std::sync::Arc::make_mut(&mut group.rows);
    let lead = rows.remove(0);
    rows.push(lead);
    let mut ui = ViewState {
        viewport: ViewportRequest {
            offset_authoritative: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let pane_ui = UiState::default();
    let screen = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 38, 20);
    assert!(screen.contains("↓ 1 need you"), "{screen}");
    assert_snapshot("unread_banner_below", screen);

    ui.toggles.make_up_filter = BodyLens::from(BodyFilter::Status(AgentStatus::Running));
    let screen = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 38, 20);
    assert!(screen.contains("↑ 1 need you"), "{screen}");
}

/// A make-up bucket click narrows the body to that status: only the `!` card
/// remains — the running agent's worktree is skipped whole (header included),
/// the status-less process tail drops, and the `+K more` line is suppressed —
/// while the cockpit make-up keeps the full-fleet counts (`⢿` still reads 1).
/// With color on, the picked bucket is a chip — fill and weight, never a
/// glyph — so the make-up line's text matches the resting frame exactly.
#[test]
fn render_make_up_filter_narrows_the_body() {
    let mut snapshot = make_up_snapshot();
    let main_group = std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .find(|group| group.branch.as_deref() == Some("main"))
        .expect("the fixture groups by worktree");
    std::sync::Arc::make_mut(&mut main_group.rows).push(crate::store::snapshot::SidebarRow {
        checkout: None,
        id: "%9".to_owned(),
        name: "zsh".to_owned(),
        pane: Some(pane("%9", "zsh", "/home/me/query-engine")),
        worktree_path: Some("/home/me/query-engine".to_owned()),
        worktree_branch: Some("main".to_owned()),
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: fixed_now(),
        card: crate::store::snapshot::RowCard::Process(
            crate::store::snapshot::ProcessCard::default(),
        ),
    });
    let ui = ViewState {
        selected_index: Some(0),
        toggles: PresentationToggles {
            make_up_filter: BodyLens::from(BodyFilter::Status(crate::agents::AgentStatus::Failed)),
            ..Default::default()
        },
        ..Default::default()
    };
    let pane_ui = UiState::default();
    let screen = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 38, 20);
    assert!(
        screen.contains("! claude"),
        "the failed card is the body:\n{screen}"
    );
    assert!(
        !screen.contains("codex") && !screen.contains("feature-migration"),
        "a group with no matching row is skipped whole:\n{screen}"
    );
    assert!(
        !screen.contains("zsh"),
        "a status-less process row drops under a filter:\n{screen}"
    );
    assert!(
        !screen.contains("more"),
        "the producer-capped +K line is suppressed under a filter:\n{screen}"
    );
    assert!(
        screen.contains("⢿ 1"),
        "the make-up still counts the full fleet:\n{screen}"
    );
    assert_snapshot("make_up_filter_failed", screen);
}

#[test]
fn render_unread_filter_narrows_the_body() {
    let mut snapshot = make_up_snapshot();
    let failed = std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .flat_map(|group| std::sync::Arc::make_mut(&mut group.rows).iter_mut())
        .find(|row| row.status() == Some(AgentStatus::Failed))
        .expect("failed row");
    failed.unread = true;
    let ui = ViewState {
        selected_index: Some(0),
        toggles: PresentationToggles {
            make_up_filter: BodyLens::from(BodyFilter::Unread),
            ..Default::default()
        },
        ..Default::default()
    };
    let pane_ui = UiState::default();

    let screen = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 38, 20);
    assert!(
        screen.contains("! claude"),
        "the unread failed card is the body:\n{screen}"
    );
    assert!(
        !screen.contains("codex") && !screen.contains("feature-migration"),
        "read rows and groups with no unread row are skipped whole:\n{screen}"
    );
    assert!(
        screen.contains("⢿ 1"),
        "the make-up still counts the full fleet:\n{screen}"
    );
}

/// A compacting agent counts as **working** (`⢿`) in the cockpit — the
/// compaction pulse, like the thinking head, is a per-row head and never
/// a bucket.
#[test]
fn compacting_agent_counts_as_working() {
    let mut compacting = agent(
        "c",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("t"),
    );
    compacting.compacting_since = Some(fixed_now());
    compacting.phase = crate::agents::TurnPhase::Reasoning;
    let snapshot = snapshot_with(vec![compacting]);
    let screen = snapshot_to_screen(&snapshot, 40, 12);
    // Row 5 is the make-up: name(0), blank(1), `¤`(2), `◎`(3), hairline(4).
    let buckets = screen.lines().nth(5).unwrap();
    assert!(
        buckets.contains("⢿ 1"),
        "compacting counts as working: {buckets}"
    );
    assert!(!buckets.contains('⠁'), "no thinking bucket: {buckets}");
}
