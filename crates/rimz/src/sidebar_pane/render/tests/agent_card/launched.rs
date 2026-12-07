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
        "▶ 4 · ⧖ 1 · ▷ 1",
        "once at 2026-11-27 03:00",
        "✓ done (2)",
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

/// The `▶` header wears the section headers' tone. The title counts every entry on the card
/// of any turn (including prior-turn children) with `✓ done (N)` pinned right, and reads the
/// same unselected, selected, held, under `expanded` density, and pinned open or closed. With
/// an empty current round an unselected card drops the title, and an opened card keeps it with
/// the same totals.
#[test]
fn the_launched_half_counts_total_entries_alike_in_every_open_state() {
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
    let ctx = |selected: usize| test_row_ctx(&running, &theme, 52, selected, 0, &rolls);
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
        unselected.starts_with("  ⧉ subagents (1) · ▶ launched (2) ")
            && unselected.ends_with("✓ done (2)"),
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
        open.contains("  ▶ launched (2) ")
            && open.trim_end_matches(['▐', ' ']).ends_with("✓ done (2)"),
        "{open}"
    );
    let lines = group_lines_at_width(&running, &theme, usize::MAX, 52);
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

/// A pin closing a selected card's section keeps its title and the toggle that reopens it,
/// with no entry under it, while the card holds only earlier-round launched entries or only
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
        (&launched, "  ▶ launched (2) ", "✓ done (2)"),
        (&booked, "  ▷ booked (1) ", "✓ done (1)"),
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

/// The unified title's halves stay through every degrade step: long labels shorten to glyph
/// and count first, then the subagents' cost drops, then `✓ done (N)` drops, and only then
/// do the halves trim at the pane edge.
#[test]
fn the_title_shortens_then_drops_cost_and_done_before_halves_trim() {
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
    let title_line = |snapshot: &SidebarSnapshot, width: usize| {
        let lines = group_lines_at_width(snapshot, &theme, 0, width);
        let line = lines
            .into_iter()
            .find(|line| line.to_string().contains('⧉'))
            .unwrap_or_else(|| panic!("the title at {width}"));
        let text = line.to_string();
        let cells: Vec<char> = text.chars().collect();
        (line, cells[1..cells.len() - 1].iter().collect::<String>())
    };
    let done = "✓ done (4)";
    let long = "  ⧉ subagents (1) · ▶ launched (2) · ▷ booked (1)";
    let short = "  ⧉ 1 · ▶ 2 · ▷ 1";

    // Unpriced: long -> short -> drop done -> trim halves.
    let long_drop = text_width(long) + 1 + text_width(done) + 2;
    assert_eq!(long_drop, 62, "{long}");
    for width in [long_drop, long_drop + 1] {
        let (raw, line) = title_line(&snapshot, width);
        assert!(
            line.starts_with(long) && line.ends_with(done),
            "{width}: {line:?}"
        );
        let done_span = raw
            .spans
            .iter()
            .find(|span| span.content == done)
            .expect("done mark span");
        assert_eq!(
            done_span.style.fg,
            Some(theme.component(Component::DelegationDone))
        );
    }
    let narrower = title_line(&snapshot, long_drop - 1).1;
    assert!(
        narrower.starts_with(&format!("{short} ")) && narrower.ends_with(done),
        "short halves one column narrower: {narrower:?}"
    );
    let done_drop = text_width(short) + 1 + text_width(done) + 2;
    for width in [done_drop, done_drop + 1] {
        let line = title_line(&snapshot, width).1;
        assert!(
            line.starts_with(short) && line.ends_with(done),
            "{width}: {line:?}"
        );
    }
    let no_done = title_line(&snapshot, done_drop - 1).1;
    assert_eq!(
        no_done.trim_end(),
        short,
        "done drops before halves trim: {no_done:?}"
    );
    let halves_full = text_width(short) + 2;
    assert_eq!(title_line(&snapshot, halves_full).1, short);
    assert_eq!(
        title_line(&snapshot, halves_full - 1).1,
        &short[..short.len() - 1],
        "halves trim last at the pane edge"
    );

    // Priced: long -> short -> drop cost -> drop done -> trim halves.
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.sub_agents[0].cost_usd = Some(1.2);
    let priced = format!("{done}  $1.20");
    let priced_long_drop = text_width(long) + 1 + text_width(&priced) + 2;
    for width in [priced_long_drop, priced_long_drop + 1] {
        let line = title_line(&snapshot, width).1;
        assert!(
            line.starts_with(long) && line.ends_with(&priced),
            "{width}: {line:?}"
        );
    }
    let priced_narrower = title_line(&snapshot, priced_long_drop - 1).1;
    assert!(
        priced_narrower.starts_with(&format!("{short} ")) && priced_narrower.ends_with(&priced),
        "short halves one column narrower: {priced_narrower:?}"
    );
    let cost_drop = text_width(short) + 1 + text_width(&priced) + 2;
    for width in [cost_drop, cost_drop + 1] {
        let line = title_line(&snapshot, width).1;
        assert!(
            line.starts_with(short) && line.ends_with(&priced),
            "{width}: {line:?}"
        );
    }
    let no_cost = title_line(&snapshot, cost_drop - 1).1;
    assert!(
        no_cost.starts_with(short) && no_cost.ends_with(done) && !no_cost.contains("$1.20"),
        "cost drops before done: {no_cost:?}"
    );
    assert!(
        title_line(&snapshot, done_drop).1.ends_with(done),
        "done stays down to its own drop width"
    );
    assert_eq!(
        title_line(&snapshot, done_drop - 1).1.trim_end(),
        short,
        "done drops before halves trim"
    );
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.sub_agents[0].cost_usd = None;
    let unpriced = title_line(&snapshot, 70).1;
    assert!(
        unpriced.ends_with(done),
        "with no known cost the title ends at its done count: {unpriced:?}"
    );
}

/// A one-kind title fits below the long tier, so each of the four single-kind cards takes its
/// long label from the long tier's first column and its short form one column narrower.
#[test]
fn a_one_kind_title_takes_its_long_label_exactly_from_the_long_tier() {
    use crate::sidebar_pane::render::sections::Tier;
    let theme = Theme::fixed(false);
    let edge = (1..200)
        .find(|&width| Tier::for_width(super::super::content_width(width)) == Tier::L2)
        .unwrap();

    // 1. Subagents only (prior-turn finished -> done (1)).
    let mut sub_snap = lead_snapshot(Vec::new());
    let mut prior = super::super::budget::sub_agent("lead", 0);
    prior.prior_turn = true;
    prior.status = AgentStatus::Success;
    sub_snap
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .sub_agents = vec![prior];

    // 2. Launched only (running -> no done mark).
    let launched_snap = lead_snapshot(vec![launches().remove(0)]);

    // 3. Waits only (background shell -> no done mark).
    let mut wait_snap = lead_snapshot(Vec::new());
    wait_snap
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .background_shells
        .push(BackgroundShell {
            id: "shell".into(),
            command: Some("cargo test".into()),
            description: None,
            started_at: fixed_now(),
        });

    // 4. Booked only (finished -> done (1)).
    let mut booked_snap = lead_snapshot(Vec::new());
    booked_snap
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .bookings = crate::sidebar::test_support::bookings_in_each_state(fixed_now())
        .into_iter()
        .filter(|booking| booking.task == "landed")
        .collect();

    for (label, snapshot, glyph, long, short, done) in [
        (
            "subagents",
            sub_snap,
            '⧉',
            "  ⧉ subagents (1)",
            "  ⧉ 1",
            Some("✓ done (1)"),
        ),
        (
            "launched",
            launched_snap,
            '▶',
            "  ▶ launched (1)",
            "  ▶ 1",
            None,
        ),
        ("waits", wait_snap, '⧖', "  ⧖ waits (1)", "  ⧖ 1", None),
        (
            "booked",
            booked_snap,
            '▷',
            "  ▷ booked (1)",
            "  ▷ 1",
            Some("✓ done (1)"),
        ),
    ] {
        let title = |width: usize| {
            let line = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))
                .into_iter()
                .find(|line| line.contains(glyph))
                .unwrap_or_else(|| panic!("{label}: title at {width}"));
            let cells: Vec<char> = line.chars().collect();
            cells[1..cells.len() - 1].iter().collect::<String>()
        };
        assert!(
            text_width(long) + done.map_or(0, |d| 1 + text_width(d)) + 2 < edge - 1,
            "{label}: long title fits below the tier edge, so only the tier picks the form"
        );
        for width in [edge, edge + 1] {
            let line = title(width);
            assert!(line.starts_with(long), "{label} {width}: {line:?}");
            match done {
                Some(done) => assert!(line.ends_with(done), "{label} {width}: {line:?}"),
                None => assert!(!line.contains("done ("), "{label} {width}: {line:?}"),
            }
        }
        let below = title(edge - 1);
        assert!(
            below.starts_with(short)
                && !below.contains("subagents")
                && !below.contains("launched")
                && !below.contains("waits")
                && !below.contains("booked"),
            "{label}: short form below tier edge: {below:?}"
        );
        match done {
            Some(done) => assert!(below.ends_with(done), "{label}: {below:?}"),
            None => assert!(!below.contains("done ("), "{label}: {below:?}"),
        }
    }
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
        other.contains("▶ launched (4) · ⧖ waits (1)") && other.contains("forge#other"),
        "{other}"
    );
    // Once the launched team moves to an earlier round, a remaining wait on it draws under
    // waits and counts while the team stays counted in launched.
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.launched[1].prior_turn = true;
    let prior = text(&snapshot);
    assert!(
        prior.contains("▶ launched (4) · ⧖ waits (2)")
            && prior.contains("team forge#lane-readers")
            && prior.contains("forge#other"),
        "wait on earlier-round launched team must draw under waits and count:\n{prior}"
    );
}

/// The section title's halves read in order `⧉ · ▶ · ⧖ · ▷`, taking their long labels exactly
/// where the long halves and done mark fit and their short forms one column narrower.
#[test]
fn the_title_halves_read_subagents_launched_waits_booked_and_shorten_at_drop_width() {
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
        let line = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))
            .into_iter()
            .find(|line| line.contains('⧉'))
            .unwrap();
        let cells: Vec<char> = line.chars().collect();
        cells[1..cells.len() - 1].iter().collect::<String>()
    };
    let long = "  ⧉ subagents (2) · ▶ launched (4) · ⧖ waits (1) · ▷ booked (1)";
    let done = "✓ done (2)";
    let drop = text_width(long) + 1 + text_width(done) + 2;
    assert_eq!(drop, 76, "{long}");
    for width in [drop, drop + 1] {
        let rendered = line(width);
        assert!(
            rendered.starts_with(long) && rendered.ends_with(done),
            "{width}: {rendered:?}"
        );
    }
    let short = line(drop - 1);
    assert!(
        short.starts_with("  ⧉ 2 · ▶ 4 · ⧖ 1 · ▷ 1 ") && short.ends_with(done),
        "short labels one column narrower: {short:?}"
    );
}

/// A card carrying every title element (all four halves, a `⚠` fix segment, a multi-step
/// booking summary, `✓ done (N)`, and subagent cost) steps down at each element's exact drop
/// width ± 1: long labels shorten first, then the booking summary steps down and drops, then
/// the `⚠` reason clips to its glyph and a cell, then the cost drops, then the done mark
/// drops, and last the halves trim at the pane edge.
#[test]
fn full_four_half_title_degrades_through_every_drop_width() {
    let theme = Theme::fixed(false);
    let mut snapshot = lead_snapshot(vec![launches().remove(0), launches().remove(2)]);
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.sub_agents = (0..3)
        .map(|index| super::super::budget::sub_agent("lead", index))
        .collect();
    card.sub_agents[0].status = AgentStatus::Success;
    card.sub_agents[0].cost_usd = Some(1.2);
    card.background_shells.push(BackgroundShell {
        id: "shell".into(),
        command: Some("cargo test".into()),
        description: None,
        started_at: fixed_now(),
    });
    // Bookings: 1 needing fix (short reason so full fix + widest summary fit below long_drop),
    // 1 running, 2 ended without PR, 1 finished -> 5 total bookings, done = 1 sub + 1 launched
    // + 1 booking = 3.
    let mut bookings: Vec<SidebarBooking> =
        crate::sidebar::test_support::bookings_in_each_state(fixed_now())
            .into_iter()
            .filter(|b| {
                matches!(
                    b.task.as_str(),
                    "broken" | "lang-typed" | "lane-readers" | "spike" | "old-spike"
                )
            })
            .collect();
    for b in &mut bookings {
        match b.task.as_str() {
            "broken" => b.needs_fix = Some("bad".to_owned()),
            "lane-readers" => {
                if let crate::store::snapshot::BookingState::Fired(fire) = &mut b.state {
                    fire.live = None;
                    fire.pr = BookingPr::None;
                }
            }
            _ => {}
        }
    }
    card.bookings = bookings;

    let title = |width: usize| {
        let line = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))
            .into_iter()
            .find(|line| line.contains('⧉'))
            .unwrap_or_else(|| panic!("title missing at {width}"));
        let cells: Vec<char> = line.chars().collect();
        cells[1..cells.len() - 1].iter().collect::<String>()
    };

    let long_halves = "  ⧉ subagents (3) · ▶ launched (2) · ⧖ waits (1) · ▷ booked (5)";
    let short_halves = "  ⧉ 3 · ▶ 2 · ⧖ 1 · ▷ 5";
    let fix_full = "⚠ broken: bad";
    let done = "✓ done (3)";
    let cost = "$1.20";
    let base_right = format!("{done}  {cost}");
    let sum_full = format!("1 running · 2 ended, no PR  {base_right}");
    let sum_ended = format!("2 ended, no PR  {base_right}");
    let sum_short = format!("2 no PR  {base_right}");

    // 1. Long labels drop at `long_halves + seam(3) + fix_full + gap(1) + sum_full + gutter(2)`:
    //    long labels hold only where the full `⚠` segment, widest summary, done, and cost all fit.
    let long_drop =
        text_width(long_halves) + 3 + text_width(fix_full) + 1 + text_width(&sum_full) + 2;
    assert_eq!(long_drop, 127);
    for width in [long_drop, long_drop + 1] {
        let line = title(width);
        assert!(
            line.starts_with(&format!("{long_halves} · {fix_full}")) && line.ends_with(&sum_full),
            "long fits with full fix and widest summary at {width}: {line:?}"
        );
    }
    // One column below long_drop: short halves take over without losing the summary or clipping
    // fix.
    let below_long = title(long_drop - 1);
    assert!(
        below_long.starts_with(&format!("{short_halves} · {fix_full}"))
            && below_long.ends_with(&sum_full),
        "short halves below long_drop keep full fix and widest summary: {below_long:?}"
    );

    // 2. Booking summary steps down: `1 running · 2 ended, no PR` -> `2 ended, no PR` -> `2 no PR`
    //    -> none.
    let fixed_short = text_width(short_halves) + 3;
    let sum_full_drop = fixed_short + text_width(fix_full) + 1 + text_width(&sum_full) + 2;
    for width in [sum_full_drop, sum_full_drop + 1] {
        let line = title(width);
        assert!(
            line.starts_with(&format!("{short_halves} · {fix_full}")) && line.ends_with(&sum_full),
            "full summary at {width}: {line:?}"
        );
    }
    let after_running = title(sum_full_drop - 1);
    assert!(
        after_running.ends_with(&sum_ended) && !after_running.contains("running"),
        "running drops at {}: {after_running:?}",
        sum_full_drop - 1
    );

    let sum_ended_drop = fixed_short + text_width(fix_full) + 1 + text_width(&sum_ended) + 2;
    for width in [sum_ended_drop, sum_ended_drop + 1] {
        assert!(
            title(width).ends_with(&sum_ended),
            "ended summary at {width}: {:?}",
            title(width)
        );
    }
    assert!(
        title(sum_ended_drop - 1).ends_with(&sum_short)
            && !title(sum_ended_drop - 1).contains("ended"),
        "ended shortens to no PR at {}: {:?}",
        sum_ended_drop - 1,
        title(sum_ended_drop - 1)
    );

    let sum_short_drop = fixed_short + text_width(fix_full) + 1 + text_width(&sum_short) + 2;
    for width in [sum_short_drop, sum_short_drop + 1] {
        assert!(
            title(width).ends_with(&sum_short),
            "short summary at {width}: {:?}",
            title(width)
        );
    }
    let no_summary = title(sum_short_drop - 1);
    assert!(
        no_summary.starts_with(&format!("{short_halves} · {fix_full}"))
            && no_summary.ends_with(&base_right)
            && !no_summary.contains("no PR"),
        "summary drops before fix clips at {}: {no_summary:?}",
        sum_short_drop - 1
    );

    // 3. Fix reason clips down to `⚠ b…` (least_fix = 4) while keeping done + cost.
    let fix_full_drop = fixed_short + text_width(fix_full) + 1 + text_width(&base_right) + 2;
    for width in [fix_full_drop, fix_full_drop + 1] {
        let line = title(width);
        assert!(
            line.starts_with(&format!("{short_halves} · {fix_full}"))
                && line.ends_with(&base_right),
            "full fix at {width}: {line:?}"
        );
    }
    let fix_clipped = title(fix_full_drop - 1);
    assert!(
        fix_clipped.contains("· ⚠ broken: b…") && fix_clipped.ends_with(&base_right),
        "fix clips one column below full fit: {fix_clipped:?}"
    );

    // 4. Cost drops once fix would shrink below `least_fix` (4 cells).
    let cost_drop = fixed_short + 4 + 1 + text_width(&base_right) + 2;
    for width in [cost_drop, cost_drop + 1] {
        let line = title(width);
        assert!(
            line.contains("· ⚠ b") && line.ends_with(&base_right),
            "cost fits with least_fix at {width}: {line:?}"
        );
    }
    let no_cost = title(cost_drop - 1);
    assert!(
        no_cost.contains("· ⚠ broken") && no_cost.ends_with(done) && !no_cost.contains(cost),
        "cost drops before done at {}: {no_cost:?}",
        cost_drop - 1
    );

    // 5. Done mark drops once fix would shrink below `least_fix` (4 cells) beside done alone.
    let done_drop = fixed_short + 4 + 1 + text_width(done) + 2;
    for width in [done_drop, done_drop + 1] {
        let line = title(width);
        assert!(
            line.contains("· ⚠ b") && line.ends_with(done),
            "done fits with least_fix at {width}: {line:?}"
        );
    }
    let no_done = title(done_drop - 1);
    assert!(
        no_done.contains("· ⚠ broken") && !no_done.contains("done ("),
        "done drops before halves trim at {}: {no_done:?}",
        done_drop - 1
    );

    // 6. Fix drops cleanly once `room < least_fix` (4 cells), then short halves trim last.
    let fix_drop = fixed_short + 4 + 2;
    assert!(
        title(fix_drop).contains("· ⚠ b…") && title(fix_drop + 1).contains("· ⚠ br…"),
        "fix at {fix_drop} / {}: {:?} / {:?}",
        fix_drop + 1,
        title(fix_drop),
        title(fix_drop + 1)
    );
    assert_eq!(
        title(fix_drop - 1).trim_end(),
        short_halves,
        "fix drops cleanly below least_fix at {}: {:?}",
        fix_drop - 1,
        title(fix_drop - 1)
    );
    let halves_drop = text_width(short_halves) + 2;
    for width in [halves_drop, halves_drop + 1] {
        let line = title(width);
        assert_eq!(
            line.trim_end(),
            short_halves,
            "full halves at {width}: {line:?}"
        );
    }
    let trimmed = title(halves_drop - 1);
    assert_eq!(
        trimmed,
        &short_halves[..short_halves.len() - 1],
        "halves trim at pane edge: {trimmed:?}"
    );
}

/// Long labels draw only where the line loses nothing to them: exact drop width ± 1 with a
/// booking summary alone, with a `⚠` fix segment alone, with both together, and on the
/// stand-alone booked line of a resting card.
#[test]
fn long_labels_yield_before_booking_summary_or_fix_reason_clips() {
    let theme = Theme::fixed(false);
    let pick = |tasks: &[&str]| -> Vec<SidebarBooking> {
        crate::sidebar::test_support::bookings_in_each_state(fixed_now())
            .into_iter()
            .filter(|booking| tasks.contains(&booking.task.as_str()))
            .collect()
    };
    let render_line = |snapshot: &SidebarSnapshot, selected: usize, width: usize| {
        let line = line_texts(&group_lines_at_width(snapshot, &theme, selected, width))
            .into_iter()
            .find(|line| line.contains('▷'))
            .unwrap_or_else(|| panic!("missing booked line at {width}"));
        let cells: Vec<char> = line.chars().collect();
        cells[1..cells.len() - 1].iter().collect::<String>()
    };

    // 1. Booking summary only (no `⚠` segment): 1 running, 2 ended no PR, 1 finished.
    let mut summary_bookings = pick(&["lang-typed", "lane-readers", "spike", "old-spike"]);
    for booking in &mut summary_bookings {
        if booking.task == "lane-readers"
            && let crate::store::snapshot::BookingState::Fired(fire) = &mut booking.state
        {
            fire.live = None;
            fire.pr = BookingPr::None;
        }
    }
    let mut summary_snap = lead_snapshot(Vec::new());
    summary_snap
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .bookings = summary_bookings;
    let summary_long = "  ▷ booked (4)";
    let summary_short = "  ▷ 4";
    let summary_right = "1 running · 2 ended, no PR  ✓ done (1)";
    let summary_drop = text_width(summary_long) + 1 + text_width(summary_right) + 2;
    assert_eq!(summary_drop, 55);
    for width in [summary_drop, summary_drop + 1] {
        let line = render_line(&summary_snap, 0, width);
        assert!(
            line.starts_with(summary_long) && line.ends_with(summary_right),
            "summary-only long fits at {width}: {line:?}"
        );
    }
    let summary_below = render_line(&summary_snap, 0, summary_drop - 1);
    assert!(
        summary_below.starts_with(&format!("{summary_short} "))
            && summary_below.ends_with(summary_right),
        "summary-only shortens before dropping running at {}: {summary_below:?}",
        summary_drop - 1
    );
    // At 46 columns (44 content cells), `  ▷ 4 1 running · 2 ended, no PR  ✓ done (1)` fits whole.
    assert_eq!(
        render_line(&summary_snap, 0, 46),
        format!("{summary_short} {summary_right}")
    );

    // 2. `⚠` fix segment only (no booking summary): 1 waiting booking needing a fix, 1 finished.
    let mut fix_snap = lead_snapshot(Vec::new());
    fix_snap
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .bookings = pick(&["broken", "old-spike"]);
    let fix_long = "  ▷ booked (2)";
    let fix_short = "  ▷ 2";
    let fix_full = "⚠ broken: invalid: unknown term `pr[`";
    let fix_right = "✓ done (1)";
    let fix_drop = text_width(fix_long) + 3 + text_width(fix_full) + 1 + text_width(fix_right) + 2;
    assert_eq!(fix_drop, 67);
    for width in [fix_drop, fix_drop + 1] {
        let line = render_line(&fix_snap, 0, width);
        assert!(
            line.starts_with(&format!("{fix_long} · {fix_full}")) && line.ends_with(fix_right),
            "fix-only long fits at {width}: {line:?}"
        );
    }
    let fix_below = render_line(&fix_snap, 0, fix_drop - 1);
    assert!(
        fix_below.starts_with(&format!("{fix_short} · {fix_full}"))
            && fix_below.ends_with(fix_right),
        "fix-only shortens before clipping fix at {}: {fix_below:?}",
        fix_drop - 1
    );

    // 3. Both `⚠` fix segment and booking summary (plus done and cost).
    let mut both_bookings = pick(&["broken", "lang-typed", "lane-readers", "spike", "old-spike"]);
    for booking in &mut both_bookings {
        if booking.task == "lane-readers"
            && let crate::store::snapshot::BookingState::Fired(fire) = &mut booking.state
        {
            fire.live = None;
            fire.pr = BookingPr::None;
        }
    }
    let mut both_snap = lead_snapshot(Vec::new());
    let card = both_snap.rows_mut().next().unwrap().as_agent_mut().unwrap();
    let mut sub = super::super::budget::sub_agent("lead", 0);
    sub.status = AgentStatus::Success;
    sub.cost_usd = Some(1.2);
    card.sub_agents = vec![sub];
    card.bookings = both_bookings.clone();
    let both_long = "  ⧉ subagents (1) · ▷ booked (5)";
    let both_short = "  ⧉ 1 · ▷ 5";
    let both_right = "1 running · 2 ended, no PR  ✓ done (2)  $1.20";
    let both_drop =
        text_width(both_long) + 3 + text_width(fix_full) + 1 + text_width(both_right) + 2;
    assert_eq!(both_drop, 120);
    for width in [both_drop, both_drop + 1] {
        let line = render_line(&both_snap, 0, width);
        assert!(
            line.starts_with(&format!("{both_long} · {fix_full}")) && line.ends_with(both_right),
            "both long fits at {width}: {line:?}"
        );
    }
    let both_below = render_line(&both_snap, 0, both_drop - 1);
    assert!(
        both_below.starts_with(&format!("{both_short} · {fix_full}"))
            && both_below.ends_with(both_right),
        "both shortens before losing summary or clipping fix at {}: {both_below:?}",
        both_drop - 1
    );

    // 4. Stand-alone `CardSlot::Booked` line (compact unselected) takes the same rule over
    //    unfinished bookings only, with no done mark or cost.
    let mut standalone_snap = lead_snapshot(Vec::new());
    standalone_snap.theme.display.card_density = crate::config::CardDensityMode::Compact;
    standalone_snap
        .rows_mut()
        .next()
        .unwrap()
        .as_agent_mut()
        .unwrap()
        .bookings = both_bookings;
    let standalone_long = "  ▷ booked (4)";
    let standalone_short = "  ▷ 4";
    let standalone_right = "1 running · 2 ended, no PR";
    let standalone_drop = text_width(standalone_long)
        + 3
        + text_width(fix_full)
        + 1
        + text_width(standalone_right)
        + 2;
    assert_eq!(standalone_drop, 83);
    for width in [standalone_drop, standalone_drop + 1] {
        let line = render_line(&standalone_snap, usize::MAX, width);
        assert!(
            line.starts_with(&format!("{standalone_long} · {fix_full}"))
                && line.ends_with(standalone_right)
                && !line.contains("done ("),
            "stand-alone long fits at {width}: {line:?}"
        );
    }
    let standalone_below = render_line(&standalone_snap, usize::MAX, standalone_drop - 1);
    assert!(
        standalone_below.starts_with(&format!("{standalone_short} · {fix_full}"))
            && standalone_below.ends_with(standalone_right)
            && !standalone_below.contains("done ("),
        "stand-alone shortens before losing summary or clipping fix at {}: {standalone_below:?}",
        standalone_drop - 1
    );
}

/// Walking a four-half title with a `⚠` segment, multi-step booking summary, `✓ done (N)`,
/// and cost from full width down to narrow panes never loses an element at a wider column
/// that was already drawn at a narrower one.
#[test]
fn four_half_title_with_fix_and_summary_never_loses_drawn_elements_when_widening() {
    let theme = Theme::fixed(false);
    let mut snapshot = lead_snapshot(vec![launches().remove(0), launches().remove(2)]);
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.sub_agents = (0..3)
        .map(|index| super::super::budget::sub_agent("lead", index))
        .collect();
    card.sub_agents[0].status = AgentStatus::Success;
    card.sub_agents[0].cost_usd = Some(1.2);
    card.background_shells.push(BackgroundShell {
        id: "shell".into(),
        command: Some("cargo test".into()),
        description: None,
        started_at: fixed_now(),
    });
    let mut bookings: Vec<SidebarBooking> =
        crate::sidebar::test_support::bookings_in_each_state(fixed_now())
            .into_iter()
            .filter(|booking| {
                matches!(
                    booking.task.as_str(),
                    "broken" | "lang-typed" | "lane-readers" | "spike" | "old-spike"
                )
            })
            .collect();
    for booking in &mut bookings {
        match booking.task.as_str() {
            "broken" => booking.needs_fix = Some("bad".to_owned()),
            "lane-readers" => {
                if let crate::store::snapshot::BookingState::Fired(fire) = &mut booking.state {
                    fire.live = None;
                    fire.pr = BookingPr::None;
                }
            }
            _ => {}
        }
    }
    card.bookings = bookings;

    let long_halves = "  ⧉ subagents (3) · ▶ launched (2) · ⧖ waits (1) · ▷ booked (5)";
    let short_halves = "  ⧉ 3 · ▶ 2 · ⧖ 1 · ▷ 5";
    let fix_full = "⚠ broken: bad";
    let done = "✓ done (3)";
    let cost = "$1.20";

    #[derive(Debug)]
    struct Drawn {
        width: usize,
        line: String,
        halves_full: bool,
        has_fix: bool,
        has_done: bool,
        has_cost: bool,
        has_summary: bool,
        has_ended_summary: bool,
        has_running_summary: bool,
        has_full_fix: bool,
        has_long_labels: bool,
    }

    let inspect = |width: usize| {
        let raw = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))
            .into_iter()
            .find(|line| line.contains('⧉'))
            .unwrap_or_else(|| panic!("title missing at {width}"));
        let cells: Vec<char> = raw.chars().collect();
        let line: String = cells[1..cells.len() - 1].iter().collect();
        Drawn {
            width,
            halves_full: line.starts_with(short_halves) || line.starts_with(long_halves),
            has_fix: line.contains('⚠'),
            has_done: line.contains(done),
            has_cost: line.contains(cost),
            has_summary: line.contains("2 no PR") || line.contains("2 ended, no PR"),
            has_ended_summary: line.contains("2 ended, no PR"),
            has_running_summary: line.contains("1 running"),
            has_full_fix: line.contains(fix_full),
            has_long_labels: line.starts_with(long_halves),
            line,
        }
    };

    let full_width = 132;
    let mut wider = inspect(full_width);
    assert!(
        wider.has_long_labels
            && wider.has_full_fix
            && wider.has_running_summary
            && wider.has_ended_summary
            && wider.has_done
            && wider.has_cost,
        "full width must draw every element: {wider:?}"
    );
    for width in (20..full_width).rev() {
        let narrower = inspect(width);
        for (name, present_narrow, present_wide) in [
            ("halves_full", narrower.halves_full, wider.halves_full),
            ("fix", narrower.has_fix, wider.has_fix),
            ("done", narrower.has_done, wider.has_done),
            ("cost", narrower.has_cost, wider.has_cost),
            ("summary", narrower.has_summary, wider.has_summary),
            (
                "ended_summary",
                narrower.has_ended_summary,
                wider.has_ended_summary,
            ),
            (
                "running_summary",
                narrower.has_running_summary,
                wider.has_running_summary,
            ),
            (
                "long_labels",
                narrower.has_long_labels,
                wider.has_long_labels,
            ),
        ] {
            assert!(
                !present_narrow || present_wide,
                "{name} drawn at {} ({:?}) disappeared at {} ({:?})",
                narrower.width,
                narrower.line,
                wider.width,
                wider.line
            );
        }
        // Once done and cost are both present (or unchanged between adjacent columns), a
        // full `⚠` reason must never regress back to clipped at a wider column.
        if narrower.has_done == wider.has_done && narrower.has_cost == wider.has_cost {
            assert!(
                !narrower.has_full_fix || wider.has_full_fix,
                "full fix drawn at {} ({:?}) regressed at {} ({:?})",
                narrower.width,
                narrower.line,
                wider.width,
                wider.line
            );
        }
        wider = narrower;
    }
}

/// Two- and three-digit totals render whole in long and short forms and degrade at their
/// exact widths.
#[test]
fn title_renders_two_and_three_digit_totals_and_degrades_at_exact_widths() {
    let theme = Theme::fixed(false);
    let mut launched = Vec::new();
    for index in 0..100 {
        let mut item = entry(coder(), None, (index + 1) as u64 * 60);
        if index < 95 {
            item.finished_at = Some(ago(30));
        } else {
            item.live = Some(live(AgentStatus::Running, &format!("%{index}"), None));
        }
        launched.push(item);
    }
    let mut snapshot = lead_snapshot(launched);
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.sub_agents = (0..12)
        .map(|index| {
            let mut sub = super::super::budget::sub_agent("lead", index);
            if index < 10 {
                sub.status = AgentStatus::Success;
            }
            sub
        })
        .collect();
    for index in 0..15 {
        card.background_shells.push(BackgroundShell {
            id: format!("shell-{index}"),
            command: Some("cargo test".into()),
            description: None,
            started_at: fixed_now(),
        });
    }
    let mut bookings = Vec::new();
    for index in 0..23 {
        bookings.push(
            serde_json::from_value(serde_json::json!({
                "task": format!("task-{index}"),
                "starts": {"kind": "profile", "name": "scribe"},
                "band": if index < 10 { "fired" } else { "next" },
                "state": if index < 10 {
                    serde_json::json!({
                        "state": "fired",
                        "at": ago(600),
                        "ended_at": ago(60),
                        "pr": {"pr": "merged", "number": index + 1},
                        "finished": true,
                    })
                } else {
                    serde_json::json!({"state": "waiting"})
                },
            }))
            .unwrap(),
        );
    }
    card.bookings = bookings;

    let title = |width: usize| {
        let line = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))
            .into_iter()
            .find(|line| line.contains('⧉'))
            .unwrap();
        let cells: Vec<char> = line.chars().collect();
        cells[1..cells.len() - 1].iter().collect::<String>()
    };

    let long = "  ⧉ subagents (12) · ▶ launched (100) · ⧖ waits (15) · ▷ booked (23)";
    let short = "  ⧉ 12 · ▶ 100 · ⧖ 15 · ▷ 23";
    let done = "✓ done (115)";
    let long_drop = text_width(long) + 1 + text_width(done) + 2;
    for width in [long_drop, long_drop + 1] {
        let line = title(width);
        assert!(
            line.starts_with(long) && line.ends_with(done),
            "{width}: {line:?}"
        );
    }
    assert!(
        title(long_drop - 1).starts_with(&format!("{short} "))
            && title(long_drop - 1).ends_with(done),
        "{:?}",
        title(long_drop - 1)
    );
    let done_drop = text_width(short) + 1 + text_width(done) + 2;
    assert!(title(done_drop).starts_with(short) && title(done_drop).ends_with(done));
    assert_eq!(title(done_drop - 1).trim_end(), short);
}

/// Across a round change, an opened card reads the exact same total counts it read while the
/// entries ran, plus `✓ done (N)`, while an unselected card drops the title once the current
/// round empties.
#[test]
fn title_totals_hold_across_round_change_when_opened_and_hide_unselected() {
    let theme = Theme::fixed(false);
    let mut snapshot = lead_snapshot(vec![
        SidebarLaunched {
            live: Some(live(AgentStatus::Running, "%9", Some("work 1"))),
            ..entry(coder(), None, 600)
        },
        SidebarLaunched {
            live: Some(live(AgentStatus::Running, "%10", Some("work 2"))),
            ..entry(coder(), None, 500)
        },
    ]);
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    card.sub_agents = (0..2)
        .map(|index| super::super::budget::sub_agent("lead", index))
        .collect();
    card.bookings = vec![
        serde_json::from_value(serde_json::json!({
            "task": "plan",
            "starts": {"kind": "profile", "name": "scribe"},
            "band": "fired",
            "state": {
                "state": "fired",
                "at": ago(300),
                "live": {"status": "running", "phase": "acting"},
                "pr": {"pr": "unread"},
                "finished": false,
            },
        }))
        .unwrap(),
    ];

    let title = |snap: &SidebarSnapshot, selected: usize| {
        line_texts(&group_lines_at_width(snap, &theme, selected, 80))
            .into_iter()
            .find(|line| line.contains('⧉'))
            .map(|line| {
                let cells: Vec<char> = line.chars().collect();
                cells[1..cells.len() - 1].iter().collect::<String>()
            })
    };

    // 1. While running: both selected and unselected draw the same totals with no done mark.
    let expected_halves = "  ⧉ subagents (2) · ▶ launched (2) · ▷ booked (1)";
    let running_selected = title(&snapshot, 0).expect("running selected title");
    let running_unselected = title(&snapshot, usize::MAX).expect("running unselected title");
    assert_eq!(running_selected, running_unselected);
    assert!(
        running_selected.starts_with(expected_halves) && !running_selected.contains("✓ done"),
        "{running_selected:?}"
    );

    // 2. Round changes: every entry finishes and belongs to an earlier turn.
    let card = snapshot.rows_mut().next().unwrap().as_agent_mut().unwrap();
    for sub in &mut card.sub_agents {
        sub.status = AgentStatus::Success;
        sub.prior_turn = true;
    }
    for launched in &mut card.launched {
        launched.live = None;
        launched.finished_at = Some(ago(60));
        launched.prior_turn = true;
    }
    if let crate::store::snapshot::BookingState::Fired(fire) = &mut card.bookings[0].state {
        fire.live = None;
        fire.ended_at = Some(ago(60));
        fire.finished = true;
    }

    // Selected card keeps the exact same counts plus `✓ done (5)`; unselected drops the title.
    let after_selected = title(&snapshot, 0).expect("selected title after round change");
    assert!(
        after_selected.starts_with(expected_halves) && after_selected.ends_with("✓ done (5)"),
        "same counts plus done after round change: {after_selected:?}"
    );
    assert_eq!(
        title(&snapshot, usize::MAX),
        None,
        "unselected card hides title once current round is empty"
    );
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
        rest_text.contains("▶ launched (2)") && rest_text.contains("✓ done (2)"),
        "resting unselected card keeps current-round launched total and done mark:\n{rest_text}"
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
        closed_text.contains("▶ launched (2)")
            && closed_text.contains("✓ done (2)")
            && !closed_text.contains("review"),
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

    // Moving the round boundary (prior_turn = true) hides the resting line on an unselected
    // card, and shows the same total count plus `✓ done (2)` when opened.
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
        next_open.contains("  ▶ launched (2) ") && next_open.contains("✓ done (2)"),
        "opened card keeps total count and done mark once round is empty:\n{next_open}"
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
