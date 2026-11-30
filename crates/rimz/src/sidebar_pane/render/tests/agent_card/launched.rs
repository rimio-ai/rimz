use super::*;

use crate::agents::BackgroundShell;
use crate::ids::AgentKind;
use crate::sidebar_pane::render::layout::text_width;
use crate::sidebar_pane::render::theme::Component;
use crate::store::snapshot::{
    BookingLive, BookingPr, BookingStage, BookingStarts, LaunchedVerdict, SidebarBooking,
    SidebarLaunched,
};

fn ago(secs: u64) -> Timestamp {
    fixed_now() - Duration::from_secs(secs)
}

fn live(status: AgentStatus, pane: &str, description: Option<&str>) -> BookingLive {
    BookingLive {
        status,
        phase: crate::agents::TurnPhase::Acting,
        stage: None,
        description: description.map(ToOwned::to_owned),
        pane: Some(PaneId::from_parts(MuxName::Tmux, pane)),
    }
}

fn entry(starts: BookingStarts, lane: Option<&str>, at: u64) -> SidebarLaunched {
    let kind =
        matches!(starts, BookingStarts::Profile(_)).then(|| AgentKind::new_unchecked("claude"));
    SidebarLaunched {
        starts,
        kind,
        lane: lane.map(ToOwned::to_owned),
        description: None,
        launches: vec![format!("launch-{at}")],
        at: ago(at),
        live: None,
        starting: false,
        finished_at: None,
        prior_turn: false,
        verdict: None,
        reopen_session: None,
        pr: BookingPr::Unread,
        team: None,
    }
}

fn coder() -> BookingStarts {
    BookingStarts::Profile("coder".to_owned())
}

/// A running peer, a running team at its board stage, a current-round reviewer that ended ten
/// minutes ago with its pull request open, and an earlier-round writer that ended two hours ago.
fn launches() -> Vec<SidebarLaunched> {
    vec![
        SidebarLaunched {
            live: Some(live(AgentStatus::Running, "%9", Some("store refactor"))),
            ..entry(coder(), Some("feat-x"), 25 * 60)
        },
        SidebarLaunched {
            live: Some(BookingLive {
                stage: Some(BookingStage {
                    stage: "Build".to_owned(),
                    done: false,
                }),
                ..live(AgentStatus::Running, "%10", None)
            }),
            ..entry(
                BookingStarts::Team("forge".to_owned()),
                Some("lane-readers"),
                3 * 3_600,
            )
        },
        SidebarLaunched {
            description: Some("review the parser".to_owned()),
            finished_at: Some(ago(10 * 60)),
            verdict: Some(LaunchedVerdict::Success),
            reopen_session: Some("reviewer-session".into()),
            pr: BookingPr::Open { number: Some(12) },
            ..entry(BookingStarts::Profile("reviewer".to_owned()), None, 40 * 60)
        },
        SidebarLaunched {
            description: Some("document the lanes".to_owned()),
            finished_at: Some(ago(2 * 3_600)),
            prior_turn: true,
            ..entry(BookingStarts::Profile("writer".to_owned()), None, 4 * 3_600)
        },
    ]
}

fn prior_launches() -> Vec<SidebarLaunched> {
    let mut entries = launches().split_off(2);
    for entry in &mut entries {
        entry.prior_turn = true;
    }
    entries
}

fn lead_snapshot(launched: Vec<SidebarLaunched>) -> SidebarSnapshot {
    let mut lead = agent(
        "lead",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("Split the store"),
    );
    lead.prompt = Some("split the store".to_owned());
    lead.model = Some("opus".to_owned());
    lead.usage.context_pct = Some(1);
    lead.usage.context_window = Some(200_000);
    let mut snapshot = snapshot_with(vec![lead]);
    let row = snapshot.rows_mut().next().unwrap();
    row.unread = false;
    row.last_activity = fixed_now() - Duration::from_secs(60);
    row.as_agent_mut().unwrap().launched = launched;
    snapshot
}

fn screen(snapshot: &SidebarSnapshot, ui: &ViewState, width: u16) -> String {
    snapshot_to_screen_with_alert_and_ui(snapshot, None, ui, &UiState::default(), width, 34)
}

#[test]
fn launched_cards_render_at_46_40_and_28_columns() {
    let snapshot = lead_snapshot(launches());
    let rest = ViewState {
        selected_index: Some(usize::MAX),
        ..Default::default()
    };
    let selected = ViewState {
        selected_index: Some(0),
        ..Default::default()
    };
    for (name, ui) in [
        ("rest", rest),
        ("selected", selected),
        ("selected_paged", paged_view(&snapshot, 0)),
    ] {
        for width in [46, 40, 28] {
            assert_snapshot(
                &format!("launched_{name}_{width}"),
                screen(&snapshot, &ui, width),
            );
        }
    }
}

/// Every launched entry draws on one line: running entries sit after the waits and before
/// the booked entries, current-round finished entries list unasked below them (up to ten),
/// and earlier-round entries wait behind the done line until paged in.
#[test]
fn launched_entries_list_between_waits_and_booked_and_page_when_finished() {
    let mut snapshot = lead_snapshot(launches());
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.background_shells.push(BackgroundShell {
        id: "shell".into(),
        command: Some("cargo test".into()),
        description: None,
        started_at: fixed_now(),
    });
    let mut booked: SidebarBooking = serde_json::from_value(serde_json::json!({
        "task": "docs",
        "starts": {"kind": "profile", "name": "scribe"},
        "band": "next",
        "state": {"state": "waiting", "timing": "once at 2026-11-27 03:00"},
    }))
    .unwrap();
    booked.description = Some("write the docs".to_owned());
    card.bookings = vec![booked];
    let theme = Theme::fixed(false);
    let current = theme.glyph(GlyphRole::PipelineCurrent);
    let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 60)).join("\n");
    let team = format!("team forge#lane-readers · {current} Build");
    let mut from = 0;
    for needle in [
        "▶ launched (3)",
        "cargo test",
        "coder#feat-x · store refactor",
        &team,
        "scribe · write the docs",
        "✓ reviewer · review the parser",
        "#12 open",
        "▸ +1 done",
    ] {
        let at = text[from..]
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} after byte {from}:\n{text}"));
        from += at + needle.len();
    }
    assert!(!text.contains("writer"), "{text}");
    let runtime = text
        .lines()
        .find(|line| line.contains("store refactor"))
        .unwrap();
    assert!(
        runtime.trim_end_matches('▐').trim_end().ends_with("25m"),
        "the runtime pins on line 1: {runtime}"
    );
    let reviewer_line = text
        .lines()
        .find(|line| line.contains("✓ reviewer · review the parser"))
        .unwrap();
    assert!(
        reviewer_line
            .trim_end_matches('▐')
            .trim_end()
            .ends_with("#12 open"),
        "PR reading pins right on the one-line finished entry: {reviewer_line}"
    );

    let cost_rolls = CostRolls::default();
    let pages = all_paged(&snapshot);
    let mut ctx = test_row_ctx(&snapshot, &theme, 60, 0, 0, &cost_rolls);
    ctx.delegation_pages = &pages;
    let block = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None);
    let lines = line_texts(&block.lines);
    let target = |needle: &str| {
        let line = lines.iter().position(|line| line.contains(needle)).unwrap();
        block
            .interactions
            .target_at(8, u16::try_from(line).unwrap())
    };
    assert_eq!(
        target("store refactor"),
        Some(HitTarget::SubAgentPane(PaneId::from_parts(
            MuxName::Tmux,
            "%9"
        )))
    );
    assert_eq!(
        target("review the parser"),
        Some(HitTarget::ReopenSubAgent("reviewer-session".to_owned()))
    );
    let paged = lines.join("\n");
    let writer_line = paged
        .lines()
        .find(|line| line.contains("– writer · document the lanes"))
        .unwrap_or_else(|| panic!("writer missing:\n{paged}"));
    assert!(
        writer_line.trim_end_matches('▐').trim_end().ends_with("2h"),
        "frozen runtime pins right on line 1: {writer_line}"
    );
    assert!(
        !paged.contains("ended 10m ago") && !paged.contains("ended 2h ago"),
        "{paged}"
    );
    assert!(!paged.contains("▸ +"), "{paged}");
    let selected = ViewState {
        selected_index: Some(0),
        ..Default::default()
    };
    assert_eq!(
        selected.entry_stops(&snapshot, 0),
        [
            EntryCursor::SubAgent(PaneId::from_parts(MuxName::Tmux, "%9")),
            EntryCursor::SubAgent(PaneId::from_parts(MuxName::Tmux, "%10")),
            EntryCursor::ReopenSubAgent("reviewer-session".to_owned()),
            EntryCursor::DelegationPage,
        ]
    );
}

/// The `▶` header wears the section headers' tone. The half counts every current-round entry
/// (live or finished) and reads the same unselected, selected, held, under `expanded` density,
/// and pinned open or closed, with no subagents half for a card whose children are all from
/// earlier rounds. With an empty current round the line drops it, and an opened card titles the
/// pile instead.
#[test]
fn the_launched_half_counts_current_round_entries_alike_in_every_open_state() {
    let theme = Theme::fixed(false);
    let rolls = CostRolls::default();
    let mut running = lead_snapshot(vec![launches().remove(0), launches().remove(2)]);
    let mut prior = super::super::budget::sub_agent("lead", 0);
    prior.prior_turn = true;
    prior.status = AgentStatus::Success;
    let card = running.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.sub_agents = vec![prior];
    let row = running.worktree_groups[0].rows[0].id.clone();
    let held = std::collections::BTreeSet::from([row.clone()]);
    let pins = |open: bool| {
        std::collections::BTreeMap::from([(row.clone(), DelegationPin { open, turn: None })])
    };
    let (pinned_open, pinned_closed) = (pins(true), pins(false));
    let ctx = |selected: usize| test_row_ctx(&running, &theme, 46, selected, 0, &rolls);
    let section = |ctx: &RowCtx<'_>| {
        let block = worktree_group_block(ctx, &running.worktree_groups[0], false, None);
        let line = line_texts(&block.lines)
            .into_iter()
            .find(|line| line.contains('▶'))
            .expect("the section line");
        let cells: Vec<char> = line.chars().collect();
        cells[1..cells.len() - 1].iter().collect::<String>()
    };
    let unselected = section(&ctx(usize::MAX));
    assert!(
        unselected.starts_with("  ▶ launched (2) ") && !unselected.contains('⧉'),
        "{unselected:?}"
    );
    let mut held_ctx = ctx(usize::MAX);
    held_ctx.held_expansions = &held;
    let mut expanded = ctx(usize::MAX);
    expanded.card_density = crate::config::CardDensityMode::Expanded;
    let mut open_ctx = ctx(usize::MAX);
    open_ctx.delegation_overrides = &pinned_open;
    let mut closed_ctx = ctx(0);
    closed_ctx.delegation_overrides = &pinned_closed;
    for (state, ctx) in [
        ("selected", ctx(0)),
        ("held", held_ctx),
        ("expanded", expanded),
        ("pinned open", open_ctx),
        ("pinned closed", closed_ctx),
    ] {
        assert_eq!(section(&ctx), unselected, "{state}");
    }
    let half = |snapshot: &SidebarSnapshot, selected: usize| {
        line_texts(&group_lines_at_width(snapshot, &theme, selected, 46))
            .into_iter()
            .find(|line| line.contains('▶'))
    };
    let finished = lead_snapshot(prior_launches());
    assert_eq!(half(&finished, usize::MAX), None);
    let open = half(&finished, 0).expect("the open section's title");
    assert!(
        open.contains("  ▶ launched ") && open.trim_end_matches(['▐', ' ']).ends_with("✓ done (2)"),
        "{open}"
    );
    let lines = group_lines_at_width(&running, &theme, usize::MAX, 46);
    let header = lines
        .iter()
        .flat_map(|line| line.spans.iter())
        .find(|span| span.content == theme.glyph(GlyphRole::CardLaunched))
        .unwrap();
    assert_eq!(
        header.style.fg,
        Some(theme.component(Component::LaunchedHeader))
    );
    assert_eq!(
        theme.component(Component::LaunchedHeader),
        theme.component(Component::WaitHeader)
    );
}

/// A pin closing a selected card's section keeps its done title and the toggle that reopens
/// it, with no entry under it, while the card holds only earlier-round launched entries or only
/// finished bookings.
#[test]
fn a_pin_closed_selected_section_keeps_its_line_over_finished_entries() {
    let theme = Theme::fixed(false);
    let rolls = CostRolls::default();
    let launched = lead_snapshot(prior_launches());
    let mut booked = lead_snapshot(Vec::new());
    booked
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .bookings = crate::sidebar::test_support::bookings_in_each_state(fixed_now())
        .into_iter()
        .filter(|booking| booking.task == "landed")
        .collect();
    for (snapshot, kind, needle) in [
        (&launched, "  ▶ launched ", "✓ done (2)"),
        (&booked, "  ▷ booked ", "✓ done (1)"),
    ] {
        let open = line_texts(&group_lines_at_width(snapshot, &theme, 0, 46));
        let row = snapshot.worktree_groups[0].rows[0].id.clone();
        let pins = std::collections::BTreeMap::from([(
            row.clone(),
            DelegationPin {
                open: false,
                turn: None,
            },
        )]);
        let mut ctx = test_row_ctx(snapshot, &theme, 46, 0, 0, &rolls);
        ctx.delegation_overrides = &pins;
        let block = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None);
        let lines = line_texts(&block.lines);
        let text = lines.join("\n");
        let at = lines
            .iter()
            .position(|line| line.contains(kind) && line.contains(needle))
            .unwrap_or_else(|| panic!("{needle}:\n{text}"));
        assert_eq!(
            block.interactions.target_at(8, u16::try_from(at).unwrap()),
            Some(HitTarget::ToggleDelegation { row, open: true }),
            "{text}"
        );
        assert_eq!(at, lines.len() - 1, "the section stays closed:\n{text}");
        assert!(open.len() > lines.len(), "{}", open.join("\n"));
    }
}

/// With an empty current round the done title names the pile's kinds, `⧉ · ▶ · ▷`, long where
/// the long tier fits the whole title and as glyphs one column narrower; the kinds drop
/// one column past their own fit, then the subagents' cost, and only then does `✓ done (N)`
/// lose a cell.
#[test]
fn the_done_title_shortens_then_drops_its_kinds_before_the_done_count_clips() {
    let theme = Theme::fixed(false);
    let mut snapshot = lead_snapshot(prior_launches());
    let mut prior = super::super::budget::sub_agent("lead", 0);
    prior.prior_turn = true;
    prior.status = AgentStatus::Success;
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.sub_agents = vec![prior];
    card.bookings = crate::sidebar::test_support::bookings_in_each_state(fixed_now())
        .into_iter()
        .filter(|booking| booking.task == "landed")
        .collect();
    let title = |width: usize| {
        let line = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))
            .into_iter()
            .find(|line| line.contains("✓") || line.contains("done ("))
            .unwrap_or_else(|| panic!("the title at {width}"));
        let cells: Vec<char> = line.chars().collect();
        cells[1..cells.len() - 1].iter().collect::<String>()
    };
    let done = "✓ done (4)";
    let long = "  ⧉ subagents · ▶ launched · ▷ booked";
    let long_drop = text_width(long) + 1 + text_width(done) + 2;
    assert_eq!(long_drop, 50, "{long}");
    for width in [long_drop, long_drop + 1] {
        let line = title(width);
        assert!(
            line.starts_with(long) && line.ends_with(done),
            "{width}: {line:?}"
        );
    }
    let short = "  ⧉ ▶ ▷";
    let narrower = title(long_drop - 1);
    assert!(
        narrower.starts_with(&format!("{short} ")) && narrower.ends_with(done),
        "glyphs one column narrower: {narrower:?}"
    );
    let short_drop = text_width(short) + 1 + text_width(done) + 2;
    for width in [short_drop, short_drop + 1] {
        let line = title(width);
        assert!(
            line.starts_with(short) && line.ends_with(done),
            "{width}: {line:?}"
        );
    }
    let bare = title(short_drop - 1);
    assert!(
        !bare.contains('⧉') && bare.trim_start() == done,
        "the kinds drop whole before the count clips: {bare:?}"
    );
    let full = text_width(done) + 2;
    assert_eq!(title(full).trim_start(), done);
    assert_ne!(title(full - 1).trim_start(), done, "the count clips last");

    // With a known cost the title pins it after the count: the kinds shorten and drop
    // first, then the cost, and the count clips last.
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.sub_agents[0].cost_usd = Some(1.2);
    let title = |width: usize| {
        let line = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))
            .into_iter()
            .find(|line| line.contains("done ("))
            .unwrap_or_else(|| panic!("the priced title at {width}"));
        let cells: Vec<char> = line.chars().collect();
        cells[1..cells.len() - 1].iter().collect::<String>()
    };
    let priced = format!("{done}  $1.20");
    let long_drop = text_width(long) + 1 + text_width(&priced) + 2;
    for width in [long_drop, long_drop + 1] {
        let line = title(width);
        assert!(
            line.starts_with(long) && line.ends_with(&priced),
            "{width}: {line:?}"
        );
    }
    let narrower = title(long_drop - 1);
    assert!(
        narrower.starts_with(&format!("{short} ")) && narrower.ends_with(&priced),
        "glyphs one column narrower: {narrower:?}"
    );
    let short_drop = text_width(short) + 1 + text_width(&priced) + 2;
    for width in [short_drop, short_drop + 1] {
        let line = title(width);
        assert!(
            line.starts_with(short) && line.ends_with(&priced),
            "{width}: {line:?}"
        );
    }
    let cost_drop = text_width(&priced) + 2;
    for width in [cost_drop, cost_drop + 1, short_drop - 1] {
        let line = title(width);
        assert_eq!(
            line.trim_start(),
            priced,
            "the kinds drop before the cost: {width}"
        );
    }
    assert_eq!(
        title(cost_drop - 1).trim_start(),
        done,
        "the cost drops before the count"
    );
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.sub_agents[0].cost_usd = None;
    let line = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 60))
        .into_iter()
        .find(|line| line.contains("done ("))
        .expect("the unpriced title")
        .trim_end_matches(['▐', '🮇', ' '])
        .to_owned();
    assert!(
        line.trim_end().ends_with(done),
        "with no known cost the title ends at its count: {line:?}"
    );
}

/// A one-kind done title fits below the long tier, so its label follows the tier the
/// content width reads: the long kind from the tier's first column, the glyph below it.
#[test]
fn a_one_kind_done_title_takes_its_long_label_exactly_from_the_long_tier() {
    use crate::sidebar_pane::render::sections::Tier;
    let theme = Theme::fixed(false);
    let mut snapshot = lead_snapshot(Vec::new());
    let mut prior = super::super::budget::sub_agent("lead", 0);
    prior.prior_turn = true;
    prior.status = AgentStatus::Success;
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.sub_agents = vec![prior];
    let edge = (1..200)
        .find(|&width| Tier::for_width(super::super::content_width(width)) == Tier::L2)
        .unwrap();
    let title = |width: usize| {
        line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))
            .into_iter()
            .find(|line| line.contains("done (1)"))
            .unwrap_or_else(|| panic!("the title at {width}"))
    };
    let long = "  ⧉ subagents ";
    assert!(
        text_width(long) + text_width("✓ done (1)") + 2 < edge - 1,
        "the long title fits below the edge, so only the tier picks the form"
    );
    for width in [edge, edge + 1] {
        let line = title(width);
        assert!(
            line[line.char_indices().nth(1).unwrap().0..].starts_with(long),
            "{width}: {line:?}"
        );
    }
    let below = title(edge - 1);
    assert!(
        !below.contains("subagents") && below.contains("⧉ ") && below.contains("✓ done (1)"),
        "glyph form below the edge: {below:?}"
    );
}

/// A current-round team the card launched and waits on lists once, under launched, and its
/// wait neither draws nor counts in `⧖ waits`; once that launched team moves to an earlier
/// round (or for a team the card did not launch), the wait draws under waits and counts.
#[test]
fn a_team_the_card_launched_and_waits_on_lists_once_under_launched() {
    let theme = Theme::fixed(false);
    let mut launched = launches();
    launched[1].team = Some("forge#lane-readers".parse().unwrap());
    let mut snapshot = lead_snapshot(launched);
    let team_wait = |name: &str| crate::agents::PendingWait {
        class: crate::agents::PendingWaitClass::Working,
        name: name.to_owned(),
        armed_at: Some(ago(60)),
        trigger: crate::agents::PendingWaitTrigger::Team {
            stage: Some("Build".to_owned()),
        },
    };
    let text = |snapshot: &SidebarSnapshot| {
        line_texts(&group_lines_at_width(snapshot, &theme, 0, 60)).join("\n")
    };
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.pending_waits = vec![team_wait("forge#lane-readers")];
    let once = text(&snapshot);
    assert!(!once.contains('⧖'), "{once}");
    assert_eq!(once.matches("forge#lane-readers").count(), 1, "{once}");
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.pending_waits.push(team_wait("forge#other"));
    let other = text(&snapshot);
    assert!(
        other.contains("⧖ waits (1)") && other.contains("forge#other"),
        "{other}"
    );
    // Once the launched team moves to an earlier round, a remaining wait on it draws under
    // waits and counts.
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.launched[1].prior_turn = true;
    let prior = text(&snapshot);
    assert!(
        prior.contains("⧖ waits (2)")
            && prior.contains("team forge#lane-readers")
            && prior.contains("forge#other"),
        "wait on earlier-round launched team must draw under waits and count:\n{prior}"
    );
}

/// The section line's halves in order, `⧉ · ⧖ · ▶ · ▷`, take their long labels exactly
/// where the whole line fits and their short forms one column narrower.
#[test]
fn the_launched_half_sits_between_waits_and_booked_and_shortens_at_its_drop_width() {
    let theme = Theme::fixed(false);
    let mut snapshot = lead_snapshot(launches());
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.sub_agents = (0..2)
        .map(|index| super::super::budget::sub_agent("lead", index))
        .collect();
    card.background_shells.push(BackgroundShell {
        id: "shell".into(),
        command: Some("cargo test".into()),
        description: None,
        started_at: fixed_now(),
    });
    card.bookings = vec![
        serde_json::from_value(serde_json::json!({
            "task": "docs",
            "starts": {"kind": "profile", "name": "scribe"},
            "band": "next",
            "state": {"state": "waiting"},
        }))
        .unwrap(),
    ];
    let line = |width: usize| {
        line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))
            .into_iter()
            .find(|line| line.contains('⧉'))
            .unwrap()
    };
    let long = "  ⧉ subagents (2) · ⧖ waits (1) · ▶ launched (3) · ▷ booked (1)";
    let drop = text_width(long) + 2;
    assert!(line(drop + 1).contains(long), "{}", line(drop + 1));
    assert!(line(drop).contains(long), "{}", line(drop));
    let short = line(drop - 1);
    assert!(
        short.contains("  ⧉ 2 · ⧖ 1 · ▶ 3 · ▷ 1 "),
        "short labels one column narrower: {short}"
    );
    assert_eq!(drop, 65, "{long}");
}

#[test]
fn launched_entries_draw_one_line_in_every_state_at_46_40_and_28_columns() {
    use crate::store::snapshot::LaunchedVerdict;

    let theme = Theme::fixed(false);
    let rolls = CostRolls::default();
    let live_pane_working = PaneId::from_parts(MuxName::Tmux, "%9");
    let live_pane_rest = PaneId::from_parts(MuxName::Tmux, "%11");
    let live_pane_rest_pr = PaneId::from_parts(MuxName::Tmux, "%12");
    let launched = vec![
        // 1. starting
        SidebarLaunched {
            starting: true,
            description: Some("hidden while starting".to_owned()),
            ..entry(coder(), None, 5)
        },
        // 2. working agent
        SidebarLaunched {
            live: Some(live(AgentStatus::Running, "%9", Some("store refactor"))),
            ..entry(coder(), Some("feat-x"), 25 * 60)
        },
        // 3. working team
        SidebarLaunched {
            live: Some(BookingLive {
                stage: Some(BookingStage {
                    stage: "Build".to_owned(),
                    done: false,
                }),
                ..live(AgentStatus::Running, "%10", None)
            }),
            ..entry(
                BookingStarts::Team("forge".to_owned()),
                Some("lane-readers"),
                3 * 3_600,
            )
        },
        // 4. live at rest with pane open + PR reading
        SidebarLaunched {
            live: Some(live(AgentStatus::Success, "%12", Some("review parser"))),
            finished_at: Some(ago(10 * 60)),
            pr: BookingPr::Open { number: Some(12) },
            ..entry(BookingStarts::Profile("reviewer".to_owned()), None, 40 * 60)
        },
        // 5. live at rest with pane open, no PR -> frozen runtime (4h - 2h = 2h, not 4h)
        SidebarLaunched {
            live: Some(live(AgentStatus::Success, "%11", Some("draft docs"))),
            finished_at: Some(ago(2 * 3_600)),
            ..entry(BookingStarts::Profile("writer".to_owned()), None, 4 * 3_600)
        },
        // 6. closed reopenable solo: Success + PR none ("no PR")
        SidebarLaunched {
            description: Some("audit cache".to_owned()),
            finished_at: Some(ago(5 * 60)),
            verdict: Some(LaunchedVerdict::Success),
            reopen_session: Some("sess-ok".into()),
            pr: BookingPr::None,
            ..entry(BookingStarts::Profile("auditor".to_owned()), None, 35 * 60)
        },
        // 7. closed reopenable solo: Failed + frozen runtime (no PR)
        SidebarLaunched {
            description: Some("fix flaky test".to_owned()),
            finished_at: Some(ago(15 * 60)),
            verdict: Some(LaunchedVerdict::Failed),
            reopen_session: Some("sess-fail".into()),
            ..entry(BookingStarts::Profile("fixer".to_owned()), None, 45 * 60)
        },
        // 8. closed reopenable solo: no verdict, no description, no PR, no finished_at
        SidebarLaunched {
            verdict: None,
            reopen_session: Some("sess-none".into()),
            ..entry(BookingStarts::Profile("bare".to_owned()), None, 50 * 60)
        },
        // 9. closed non-reopenable solo: dimmed inert, no target
        SidebarLaunched {
            description: Some("gone checkout".to_owned()),
            finished_at: Some(ago(20 * 60)),
            verdict: Some(LaunchedVerdict::Success),
            reopen_session: None,
            ..entry(BookingStarts::Profile("gone".to_owned()), None, 60 * 60)
        },
        // 10. closed team done: ✓ dimmed inert
        SidebarLaunched {
            finished_at: Some(ago(25 * 60)),
            verdict: Some(LaunchedVerdict::Success),
            pr: BookingPr::Merged { number: Some(99) },
            ..entry(BookingStarts::Team("ship".to_owned()), Some("v2"), 90 * 60)
        },
        // 11. closed team not done: – dimmed inert
        SidebarLaunched {
            finished_at: Some(ago(30 * 60)),
            verdict: None,
            ..entry(BookingStarts::Team("abort".to_owned()), None, 120 * 60)
        },
    ];
    let snapshot = lead_snapshot(launched);
    let ctx = test_row_ctx(&snapshot, &theme, 54, 0, 0, &rolls);
    let block = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None);
    let lines = line_texts(&block.lines);
    let text = lines.join("\n");

    // 11 current-round launched entries: 3 working/starting + 8 finished (all <= 10, unasked).
    assert!(
        text.contains("▶ launched (11)"),
        "counts every current-round launched entry:\n{text}"
    );
    assert!(!text.contains("ended "), "no `ended N ago` text:\n{text}");
    assert!(
        !text.contains("hidden while starting"),
        "starting replaces launch description:\n{text}"
    );

    let line_idx = |needle: &str| {
        lines
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("missing {needle:?}:\n{text}"))
    };
    let check_line = |needle: &str| lines[line_idx(needle)].as_str();

    // Starting: one line, muted `starting`, no target.
    let start_idx = line_idx("▶ coder · starting");
    assert_eq!(
        block.interactions.target_at(8, start_idx as u16),
        Some(HitTarget::Row(0))
    );
    // Live at rest with PR and with frozen runtime (2h, not 4h).
    let rest_pr_idx = line_idx("✓ reviewer · review parser");
    assert!(
        check_line("✓ reviewer · review parser")
            .trim_end_matches('▐')
            .trim_end()
            .ends_with("#12 open"),
        "{}",
        check_line("✓ reviewer · review parser")
    );
    assert_eq!(
        block.interactions.target_at(8, rest_pr_idx as u16),
        Some(HitTarget::SubAgentPane(live_pane_rest_pr.clone()))
    );
    let rest_clock_idx = line_idx("✓ writer · draft docs");
    assert!(
        check_line("✓ writer · draft docs")
            .trim_end_matches('▐')
            .trim_end()
            .ends_with("2h"),
        "resting clock freezes at rest instant (2h, not 4h): {}",
        check_line("✓ writer · draft docs")
    );
    assert_eq!(
        block.interactions.target_at(8, rest_clock_idx as u16),
        Some(HitTarget::SubAgentPane(live_pane_rest.clone()))
    );

    // Closed reopenable solo: marks, name tone kept, muted text, right side, reopen targets.
    let ok_idx = line_idx("✓ auditor · audit cache");
    assert!(
        lines[ok_idx]
            .trim_end_matches('▐')
            .trim_end()
            .ends_with("no PR"),
        "{}",
        lines[ok_idx]
    );
    assert_eq!(
        block.interactions.target_at(8, ok_idx as u16),
        Some(HitTarget::ReopenSubAgent("sess-ok".to_owned()))
    );
    let ok_lead = block.lines[ok_idx]
        .spans
        .iter()
        .find(|s| s.content == "✓")
        .unwrap();
    assert_eq!(
        ok_lead.style.fg,
        Some(theme.component(Component::LaunchedSuccess))
    );
    let ok_name = block.lines[ok_idx]
        .spans
        .iter()
        .find(|s| s.content == "auditor")
        .unwrap();
    assert_eq!(
        ok_name.style.fg,
        theme.body_brand(theme.provider_brand_tone("claude")).fg
    );
    let ok_desc = block.lines[ok_idx]
        .spans
        .iter()
        .find(|s| s.content == "audit cache")
        .unwrap();
    assert_eq!(ok_desc.style.fg, theme.muted().fg);

    let fail_idx = line_idx("! fixer · fix flaky test");
    assert!(
        lines[fail_idx]
            .trim_end_matches('▐')
            .trim_end()
            .ends_with("30m"),
        "{}",
        lines[fail_idx]
    );
    assert_eq!(
        block.interactions.target_at(8, fail_idx as u16),
        Some(HitTarget::ReopenSubAgent("sess-fail".to_owned()))
    );
    let fail_lead = block.lines[fail_idx]
        .spans
        .iter()
        .find(|s| s.content == "!")
        .unwrap();
    assert_eq!(
        fail_lead.style.fg,
        Some(theme.component(Component::LaunchedFailed))
    );

    let bare_idx = line_idx("– bare");
    assert!(
        !lines[bare_idx].contains('·'),
        "no separator when description is absent: {}",
        lines[bare_idx]
    );
    assert_eq!(
        lines[bare_idx]
            .trim_start_matches('▌')
            .trim_end_matches('▐')
            .trim(),
        "– bare",
        "empty right side when neither PR nor end stamp: {}",
        lines[bare_idx]
    );
    assert_eq!(
        block.interactions.target_at(8, bare_idx as u16),
        Some(HitTarget::ReopenSubAgent("sess-none".to_owned()))
    );

    // Closed inert (non-reopenable solo, closed team done, closed team not done): dimmed in
    // LaunchedInert + DIM, no target (falls through to Row(0)).
    let inert_fg = theme.component(Component::LaunchedInert);
    for needle in ["✓ gone · gone checkout", "✓ team ship#v2", "– team abort"] {
        let idx = line_idx(needle);
        assert_eq!(
            block.interactions.target_at(8, idx as u16),
            Some(HitTarget::Row(0)),
            "{needle} falls through to card"
        );
        let content_spans: Vec<_> = block.lines[idx]
            .spans
            .iter()
            .skip(1)
            .take(block.lines[idx].spans.len().saturating_sub(2))
            .filter(|s| !s.content.trim().is_empty())
            .collect();
        assert!(!content_spans.is_empty(), "{needle}");
        for span in content_spans {
            assert_eq!(span.style.fg, Some(inert_fg), "{needle}: {span:?}");
            assert!(
                span.style.add_modifier.contains(Modifier::DIM),
                "{needle}: {span:?}"
            );
        }
    }
    assert!(
        check_line("✓ team ship#v2")
            .trim_end_matches('▐')
            .trim_end()
            .ends_with("#99 merged"),
        "{}",
        check_line("✓ team ship#v2")
    );

    // Every launched entry is strictly one line: total lines after header == 11.
    let header_idx = line_idx("▶ launched (11)");
    assert_eq!(
        lines.len() - (header_idx + 1),
        11,
        "11 launched entries must take exactly 11 lines:\n{text}"
    );

    // Cursor stops include live panes and reopenable closed solo agents, skipping starting
    // and closed inert entries.
    let view = ViewState {
        selected_index: Some(0),
        ..Default::default()
    };
    assert_eq!(
        view.entry_stops(&snapshot, 0),
        vec![
            EntryCursor::SubAgent(live_pane_working),
            EntryCursor::SubAgent(PaneId::from_parts(MuxName::Tmux, "%10")),
            EntryCursor::ReopenSubAgent("sess-none".to_owned()),
            EntryCursor::ReopenSubAgent("sess-ok".to_owned()),
            EntryCursor::SubAgent(live_pane_rest_pr),
            EntryCursor::ReopenSubAgent("sess-fail".to_owned()),
            EntryCursor::SubAgent(live_pane_rest),
        ]
    );

    // Mid-reopen paints the entry in SubagentReopening without shifting any line.
    let reopening = std::collections::HashMap::from([("sess-ok".to_owned(), 99_000)]);
    let mut inflight_ctx = test_row_ctx(&snapshot, &theme, 54, 0, 0, &rolls);
    inflight_ctx.reopening = &reopening;
    let inflight = worktree_group_block(&inflight_ctx, &snapshot.worktree_groups[0], false, None);
    assert_eq!(line_texts(&inflight.lines), lines);
    let reopen_fg = theme.component(Component::SubagentReopening);
    for text in ["auditor", "audit cache"] {
        let span = inflight.lines[ok_idx]
            .spans
            .iter()
            .find(|s| s.content == text)
            .unwrap();
        assert_eq!(span.style.fg, Some(reopen_fg), "{text}");
    }

    // Fits cleanly at 46, 40, and 28 columns, 11 lines for 11 entries.
    for width in [46, 40, 28] {
        let rendered = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width));
        let start = rendered
            .iter()
            .position(|line| line.contains('▶'))
            .unwrap_or_else(|| panic!("width {width}:\n{}", rendered.join("\n")));
        assert_eq!(
            rendered.len() - (start + 1),
            11,
            "width {width}: every entry stays one line:\n{}",
            rendered.join("\n")
        );
        for line in &rendered[start + 1..] {
            assert_eq!(text_width(line), width, "width {width}: {line:?}");
        }
    }
}

#[test]
fn one_line_launched_entries_drop_headline_and_seam_at_exact_width() {
    use crate::store::snapshot::LaunchedVerdict;

    let theme = Theme::fixed(false);
    // Closed entry with PR reading pinned right: headline + seam drops at exact drop width.
    let closed_snap = lead_snapshot(vec![SidebarLaunched {
        description: Some("review the parser".to_owned()),
        finished_at: Some(ago(10 * 60)),
        verdict: Some(LaunchedVerdict::Success),
        reopen_session: Some("sess-rev".into()),
        pr: BookingPr::Open { number: Some(12) },
        ..entry(BookingStarts::Profile("reviewer".to_owned()), None, 40 * 60)
    }]);
    let line = |snap: &SidebarSnapshot, width: usize, needle: &str| {
        line_texts(&group_lines_at_width(snap, &theme, 0, width))
            .into_iter()
            .find(|line| line.contains(needle))
            .map(|line| {
                line.trim_start_matches('▌')
                    .trim_end_matches('▐')
                    .trim()
                    .to_owned()
            })
            .unwrap_or_default()
    };
    // Exact width where `✓ reviewer · r` fits before ` #12 open`:
    // indent(4) + `✓ reviewer · r`(14) + gap(1) + `#12 open`(8) + gutter(2) = 29.
    let drop = (20..60)
        .find(|&width| {
            let l = line(&closed_snap, width, "reviewer");
            l.contains("✓ reviewer · r") && l.ends_with("#12 open")
        })
        .expect("closed entry should draw `✓ reviewer · r` with `#12 open` pinned right");
    assert!(
        line(&closed_snap, drop + 1, "reviewer").contains("reviewer · re"),
        "{}",
        line(&closed_snap, drop + 1, "reviewer")
    );
    let below = line(&closed_snap, drop - 1, "reviewer");
    assert!(
        below.starts_with("✓ reviewer") && below.ends_with("#12 open") && !below.contains('·'),
        "one column below drop width omits headline and seam: {below:?}"
    );

    // Starting entry: `▶ coder · starting` drops `· s` at exact drop width.
    let starting_snap = lead_snapshot(vec![SidebarLaunched {
        starting: true,
        ..entry(coder(), None, 5)
    }]);
    let start_drop = (10..40)
        .find(|&width| line(&starting_snap, width, "coder").contains("coder · s"))
        .unwrap();
    assert!(
        line(&starting_snap, start_drop + 1, "coder").contains("coder · st"),
        "{}",
        line(&starting_snap, start_drop + 1, "coder")
    );
    let start_below = line(&starting_snap, start_drop - 1, "coder");
    assert_eq!(start_below, "▶ coder");
}

#[test]
fn resting_card_keeps_round_count_through_finished_entries_and_clears_on_next_round() {
    use crate::config::CardDensityMode;
    use crate::store::snapshot::LaunchedVerdict;

    let theme = Theme::fixed(false);
    let rolls = CostRolls::default();

    // Finished current-round launched entries keep the counted line unselected & pinned closed.
    let mut finished_launched = lead_snapshot(vec![
        SidebarLaunched {
            description: Some("review".to_owned()),
            finished_at: Some(ago(60)),
            verdict: Some(LaunchedVerdict::Success),
            reopen_session: Some("s1".into()),
            ..entry(BookingStarts::Profile("reviewer".to_owned()), None, 600)
        },
        SidebarLaunched {
            description: Some("docs".to_owned()),
            finished_at: Some(ago(120)),
            verdict: Some(LaunchedVerdict::Success),
            reopen_session: Some("s2".into()),
            ..entry(BookingStarts::Profile("writer".to_owned()), None, 900)
        },
    ]);
    finished_launched
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .status = AgentStatus::Success;

    let rest_text = line_texts(&group_lines_at_width(
        &finished_launched,
        &theme,
        usize::MAX,
        46,
    ))
    .join("\n");
    assert!(
        rest_text.contains("▶ launched (2)") && !rest_text.contains("✓ done"),
        "resting unselected card keeps current-round launched count:\n{rest_text}"
    );

    // Pinning the section closed on a card whose only current-round entries are finished
    // still keeps the counted line.
    let row_id = finished_launched.worktree_groups[0].rows[0].id.clone();
    let pins = std::collections::BTreeMap::from([(
        row_id.clone(),
        DelegationPin {
            open: false,
            turn: None,
        },
    )]);
    let mut closed_ctx = test_row_ctx(&finished_launched, &theme, 46, 0, 0, &rolls);
    closed_ctx.delegation_overrides = &pins;
    let closed_text = line_texts(
        &worktree_group_block(
            &closed_ctx,
            &finished_launched.worktree_groups[0],
            false,
            None,
        )
        .lines,
    )
    .join("\n");
    assert!(
        closed_text.contains("▶ launched (2)") && !closed_text.contains("review"),
        "pin-closed section keeps counted line:\n{closed_text}"
    );

    // Stale and compact unselected cards gain no counted delegation line (Choice 4).
    let mut stale = finished_launched.clone();
    stale.rows_mut().next().unwrap().last_activity = ago(172_800);
    let stale_text = line_texts(&group_lines_at_width(&stale, &theme, usize::MAX, 46)).join("\n");
    assert!(
        !stale_text.contains("launched"),
        "stale one-line card gains no section line:\n{stale_text}"
    );
    let mut compact = finished_launched.clone();
    compact.theme.display.card_density = CardDensityMode::Compact;
    let compact_text =
        line_texts(&group_lines_at_width(&compact, &theme, usize::MAX, 46)).join("\n");
    assert!(
        !compact_text.contains("launched"),
        "compact unselected card gains no section line:\n{compact_text}"
    );

    // Moving the round boundary (prior_turn = true) clears the count & resting line,
    // and shows the done title when opened.
    let mut next_round = finished_launched;
    for entry in &mut next_round
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .launched
    {
        entry.prior_turn = true;
    }
    let next_rest =
        line_texts(&group_lines_at_width(&next_round, &theme, usize::MAX, 46)).join("\n");
    assert!(
        !next_rest.contains("▶") && !next_rest.contains("done ("),
        "earlier-round entries clear the resting line:\n{next_rest}"
    );
    let next_open = line_texts(&group_lines_at_width(&next_round, &theme, 0, 46)).join("\n");
    assert!(
        next_open.contains("  ▶ launched ") && next_open.contains("✓ done (2)"),
        "done title draws once round is empty:\n{next_open}"
    );
}

/// Launched solo rows wear their provider's soft brand style matching a subagent row of the
/// same kind across starting, live, and closed-reopenable states; kindless solo rows stay on
/// `EntryAgentName`, team rows stay on `team_who` (`EntryTeamTag` + `EntryTeamName`), closed
/// inert rows dim throughout, and closing/reopening repaints override the brand tone.
#[test]
fn launched_solo_names_wear_provider_brand_matching_subagents_across_states() {
    let lead = agent(
        "lead",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("Coordinate launches"),
    );
    let lead_kind = lead.kind.clone();
    let make_sub = |id: &str, kind: &str, name: &str| {
        let mut child = agent(
            id,
            kind,
            AgentStatus::Running,
            Some("/repo/main"),
            None,
            Some(name),
        );
        child.parent_agent_id = Some("lead".into());
        child.parent_agent_kind = Some(lead_kind.clone());
        child.launch_depth = Some(1);
        child.profile = Some(name.to_owned());
        child
    };
    let mut snapshot = snapshot_with(vec![
        lead,
        make_sub("sub-1", "claude", "sub-claude"),
        make_sub("sub-2", "codex", "sub-codex"),
    ]);
    let live_pane = PaneId::from_parts(MuxName::Tmux, "%21");
    let launched = vec![
        // Two different providers (claude, codex) live.
        SidebarLaunched {
            kind: Some(AgentKind::new_unchecked("claude")),
            live: Some(live(AgentStatus::Running, "%20", Some("claude work"))),
            ..entry(
                BookingStarts::Profile("solo-claude".to_owned()),
                None,
                20 * 60,
            )
        },
        SidebarLaunched {
            kind: Some(AgentKind::new_unchecked("codex")),
            live: Some(live(AgentStatus::Running, "%21", Some("codex work"))),
            ..entry(
                BookingStarts::Profile("solo-codex".to_owned()),
                None,
                19 * 60,
            )
        },
        // One codex launch across starting, live resting, and closed-reopenable states.
        SidebarLaunched {
            kind: Some(AgentKind::new_unchecked("codex")),
            starting: true,
            ..entry(
                BookingStarts::Profile("codex-starting".to_owned()),
                None,
                18 * 60,
            )
        },
        SidebarLaunched {
            kind: Some(AgentKind::new_unchecked("codex")),
            live: Some(live(AgentStatus::Success, "%22", Some("done live"))),
            finished_at: Some(ago(5 * 60)),
            ..entry(
                BookingStarts::Profile("codex-resting".to_owned()),
                None,
                17 * 60,
            )
        },
        SidebarLaunched {
            kind: Some(AgentKind::new_unchecked("codex")),
            description: Some("done closed".to_owned()),
            finished_at: Some(ago(4 * 60)),
            verdict: Some(LaunchedVerdict::Success),
            reopen_session: Some("sess-codex".into()),
            ..entry(
                BookingStarts::Profile("codex-reopen".to_owned()),
                None,
                16 * 60,
            )
        },
        // Kindless solo keeps EntryAgentName (never unknown-kind grey).
        SidebarLaunched {
            kind: None,
            live: Some(live(AgentStatus::Running, "%23", Some("no kind"))),
            ..entry(BookingStarts::Profile("kindless".to_owned()), None, 15 * 60)
        },
        // Team row stays on team_who (EntryTeamTag + EntryTeamName).
        SidebarLaunched {
            kind: None,
            live: Some(BookingLive {
                stage: Some(BookingStage {
                    stage: "Build".to_owned(),
                    done: false,
                }),
                ..live(AgentStatus::Running, "%24", None)
            }),
            ..entry(BookingStarts::Team("forge".to_owned()), None, 14 * 60)
        },
        // Closed inert solo with a provider kind dims throughout.
        SidebarLaunched {
            kind: Some(AgentKind::new_unchecked("codex")),
            description: Some("inert work".to_owned()),
            finished_at: Some(ago(3 * 60)),
            verdict: Some(LaunchedVerdict::Success),
            reopen_session: None,
            ..entry(
                BookingStarts::Profile("codex-inert".to_owned()),
                None,
                12 * 60,
            )
        },
    ];
    snapshot
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .launched = launched;

    let truecolor = crate::config::ThemeConfig {
        mode: crate::config::ThemeMode::Truecolor,
        ..Default::default()
    };
    let rolls = CostRolls::default();
    for (label, theme) in [
        ("indexed", Theme::fixed(false)),
        ("truecolor", Theme::fixed_for_theme(false, &truecolor)),
    ] {
        let ctx = test_row_ctx(&snapshot, &theme, 60, 0, 0, &rolls);
        let block = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None);
        let span_style = |token: &str| {
            let style = block
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content == token)
                .unwrap_or_else(|| {
                    panic!(
                        "{label}: missing span {token:?}:\n{}",
                        line_texts(&block.lines).join("\n")
                    )
                })
                .style;
            Style { bg: None, ..style }
        };

        let sub_claude = span_style("sub-claude");
        let sub_codex = span_style("sub-codex");
        let neutral = theme.styled(Component::EntryAgentName, Modifier::empty());
        assert_ne!(
            sub_claude, sub_codex,
            "{label}: fixture providers must have distinct brand styles"
        );
        assert_ne!(sub_claude, neutral, "{label}");
        assert_ne!(sub_codex, neutral, "{label}");

        // Compare every row's style in one assertion so a red run shows every case.
        assert_eq!(
            [
                ("solo-claude", span_style("solo-claude")),
                ("solo-codex", span_style("solo-codex")),
                ("codex-starting", span_style("codex-starting")),
                ("codex-resting", span_style("codex-resting")),
                ("codex-reopen", span_style("codex-reopen")),
                ("kindless", span_style("kindless")),
                ("team-forge", span_style("forge")),
            ],
            [
                ("solo-claude", sub_claude),
                ("solo-codex", sub_codex),
                ("codex-starting", sub_codex),
                ("codex-resting", sub_codex),
                ("codex-reopen", sub_codex),
                ("kindless", neutral),
                (
                    "team-forge",
                    theme.styled(Component::EntryTeamName, Modifier::empty()),
                ),
            ],
            "{label}: launched row name styles"
        );
        // Kindless solo must never fall through to provider_brand_tone("") grey.
        assert_ne!(
            span_style("kindless"),
            theme.body_brand(theme.provider_brand_tone("")),
            "{label}: absent kind must not query unknown-kind brand grey"
        );
        // Team tag keeps EntryTeamTag.
        assert_eq!(
            span_style("team"),
            theme.styled(Component::EntryTeamTag, Modifier::empty()),
            "{label}"
        );

        // Closed inert solo dims every span, overriding its codex brand tone.
        let inert_line = block
            .lines
            .iter()
            .find(|line| line.to_string().contains("codex-inert"))
            .unwrap();
        let inert_fg = Some(theme.component(Component::LaunchedInert));
        for span in inert_line
            .spans
            .iter()
            .skip(1)
            .take(inert_line.spans.len().saturating_sub(2))
            .filter(|s| !s.content.trim().is_empty())
        {
            assert_eq!(span.style.fg, inert_fg, "{label}: {span:?}");
            assert!(
                span.style.add_modifier.contains(Modifier::DIM),
                "{label}: {span:?}"
            );
        }

        // Whole-entry closing and reopening repaints override the brand tone on the name.
        let closing = std::collections::HashMap::from([(live_pane.clone(), 99_000)]);
        let reopening = std::collections::HashMap::from([("sess-codex".to_owned(), 99_000)]);
        let mut paint_ctx = test_row_ctx(&snapshot, &theme, 60, 0, 0, &rolls);
        paint_ctx.closing = &closing;
        paint_ctx.reopening = &reopening;
        let painted = worktree_group_block(&paint_ctx, &snapshot.worktree_groups[0], false, None);
        let painted_fg = |token: &str| {
            painted
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content == token)
                .unwrap()
                .style
                .fg
        };
        assert_eq!(
            painted_fg("solo-codex"),
            Some(theme.component(Component::CardClosing)),
            "{label}: closing repaint must win over brand tone"
        );
        assert_eq!(
            painted_fg("codex-reopen"),
            Some(theme.component(Component::SubagentReopening)),
            "{label}: reopening repaint must win over brand tone"
        );
    }
}
