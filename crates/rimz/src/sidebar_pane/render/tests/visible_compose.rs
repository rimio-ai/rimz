use crate::sidebar_pane::render::PresentationToggles;
use crate::sidebar_pane::render::ViewportRequest;
use std::collections::BTreeSet;
use std::sync::Arc;

use proptest::prelude::*;

use super::*;
use crate::agents::{BackgroundShell, PendingWait, PendingWaitTrigger};
use crate::store::snapshot::{CacheClock, SidebarWorktreeKind};

fn fleet(count: usize) -> SidebarSnapshot {
    let mut agents = Vec::new();
    for index in 0..count {
        let group = index % 3;
        let status = if index % 4 == 0 {
            AgentStatus::Idle
        } else {
            AgentStatus::Running
        };
        let mut parent = agent(
            &format!("card-{index}"),
            "codex",
            status,
            Some(&format!("/repo/group-{group}")),
            Some(&format!("group-{group}")),
            Some("build the feature"),
        );
        parent.last_activity = fixed_now() - Duration::from_secs(59);
        if index == 0 || index == 3 {
            parent.team = Some("paired".into());
        }
        parent.usage.context_pct = Some(42);
        parent.usage.context_window = Some(200_000);
        if index % 5 == 0 {
            parent.pending_waits.push(PendingWait {
                class: crate::agents::PendingWaitClass::Sleeping,
                name: "build".into(),
                trigger: PendingWaitTrigger::Signal {
                    selector: "build.done".into(),
                },
                armed_at: Some(fixed_now()),
            });
            parent.background_shells.push(BackgroundShell {
                id: format!("shell-{index}"),
                command: Some("cargo test".into()),
                description: Some("check feature".into()),
                started_at: fixed_now(),
            });
            let mut child = agent(
                &format!("child-{index}"),
                "codex",
                AgentStatus::Running,
                None,
                None,
                Some("inspect"),
            );
            child.parent_agent_id = Some(parent.agent_id.clone());
            child.subagent_started_at = Some(fixed_now());
            agents.push(child);
        }
        agents.push(parent);
    }
    let mut snapshot = snapshot_with(agents);
    snapshot.theme.display.stale_after_secs = 60;
    for group in Arc::make_mut(&mut snapshot.worktree_groups) {
        group.kind = SidebarWorktreeKind::Worktree;
        group.inactive =
            (group.label == "group-2").then_some(crate::store::snapshot::SidebarInactive::Landed);
        for row in Arc::make_mut(&mut group.rows) {
            row.as_agent_mut().unwrap().cache = Some(CacheClock {
                ceiling_secs: 60,
                last_request_at: Some(fixed_now() - Duration::from_secs(59)),
                warm_until: Some(fixed_now() + Duration::from_secs(1)),
                rewarm_cost_usd: None,
                recorded: false,
                assumed: false,
            });
        }
    }
    snapshot
}

fn compose_cached(
    snapshot: &SidebarSnapshot,
    ui: &mut ViewState,
    pane_ui: &mut UiState,
    width: u16,
    height: u16,
) -> compose::ComposedFrame {
    let theme = pane_ui.theme(&snapshot.theme);
    let mut heights = std::mem::take(&mut pane_ui.card_heights);
    let frame = compose_lines_with_meter(
        snapshot,
        None,
        ui,
        pane_ui,
        &theme,
        width,
        height,
        None,
        Some(&mut heights),
    );
    pane_ui.card_heights = heights;
    frame
}

fn write_back(ui: &mut ViewState, pane_ui: &mut UiState, frame: compose::ComposedFrame) {
    pane_ui.interactions = frame.interactions;
    ui.scrollbar.shift(frame.correction);
    ui.scrollbar
        .observe(frame.visible_scroll_offset, ui.frame_ms);
    ui.scroll_ease = frame.scroll_ease;
    ui.scroll_ease.observe(frame.scroll_offset, ui.frame_ms);
    ui.scroll_offset = frame.scroll_offset;
    pane_ui.drawn_scroll_max = Some(frame.scroll_max);
    pane_ui.painted_rows = frame.painted_rows;
    ui.anchored_rows = frame.anchored_rows;
    ui.anchor_banner_shown = frame.banner_shown;
    ui.drawn_selection = frame.drawn_selection;
    ui.held_expansions = frame.held_expansions;
    pane_ui.scroll_zone_top = frame.top_height;
    pane_ui.banner_shown = frame.banner_shown;
    pane_ui.anchor_clamped = frame.anchor_clamped;
    ui.viewport = ViewportRequest::default();
}

#[test]
fn group_placements_track_target_window_overlap() {
    let mut snapshot = crate::sidebar::scenario::Scenario::parse("workflow", "preset workflow")
        .unwrap()
        .at(Duration::ZERO);
    let mut group = snapshot.worktree_groups[0].clone();
    group.rows = Arc::new(Vec::new());
    group.inactive = None;
    snapshot.worktree_groups = Arc::new(
        ["wf-a", "wf-b", "wf-c"]
            .into_iter()
            .map(|key| {
                let mut group = group.clone();
                group.key = key.into();
                group.label = key.into();
                group
            })
            .collect(),
    );
    let mut ui = ViewState {
        scroll_offset: 1,
        viewport: ViewportRequest {
            offset_authoritative: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    let full = compose_cached(&snapshot, &mut ui, &mut pane_ui, 80, 80);
    let height = u16::try_from(full.top_height + full.bottom_height + 3).unwrap();
    for _ in 0..2 {
        let frame = compose_cached(&snapshot, &mut ui, &mut pane_ui, 80, height);
        assert_eq!(frame.scroll_offset, 1);
        assert_eq!(
            frame.group_placements,
            vec![("wf-a".into(), -1), ("wf-b".into(), 2)],
            "include the clipped workflow strip and omit the off-window group"
        );
        assert!(frame.anchored_rows.is_empty());
    }
    let empty = compose_cached(&snapshot, &mut ui, &mut pane_ui, 80, 0);
    assert!(
        empty.group_placements.is_empty(),
        "no viewport draws no groups"
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn cached_frames_equal_full_compose(
        count in 1usize..=130, mut width in 20u16..=80, height in 8u16..=60,
        steps in prop::collection::vec((0u8..13, any::<u16>()), 8..=16),
    ) {
        let mut snapshot = fleet(count);
        let mut ui = ViewState::default();
        let mut pane_ui = UiState::default();
        for (step, (action, value)) in steps.into_iter().enumerate() {
            ui.frame_ms = ms((step as u64 + 1) * 40);
            ui.animation_phase += 1;
            match action {
                0 => {
                    ui.scroll_ease.arm();
                    ui.scroll_offset =
                        usize::from(value) % (pane_ui.drawn_scroll_max.unwrap_or(0) + 1);
                    ui.viewport.offset_authoritative = true;
                }
                1 => ui.selected_index =
                    Some(usize::from(value) % ui.visible_roster(&snapshot).len().max(1)),
                2 => snapshot.now += Duration::from_secs(2),
                3 => snapshot.rows_mut().next().unwrap().name = format!("edited-{step}"),
                // Same copy-on-write mutation as the app's private set_rows_unread.
                4 => { let row = snapshot.rows_mut().next().unwrap(); row.unread = !row.unread; }
                5 => ui.freeze = Some(LayoutFreeze {
                    frozen: FrozenOrder::default(),
                    armed_ms: snapshot.now.as_millisecond(),
                }),
                6 => ui.freeze = None,
                7 => {
                    let key = snapshot.worktree_groups[0].key.clone();
                    if !ui.toggles.expanded_groups.remove(&key) { ui.toggles.expanded_groups.insert(key); }
                }
                8 => width = 20 + value % 61,
                9 => ui.toggles.inactive_peek = ui.toggles.inactive_peek.is_none().then(Default::default),
                10 => ui.toggles.search_draft =
                    Some(if value % 2 == 0 { "card-1".into() } else { String::new() }),
                // A booking arriving, paging behind `▸ +N done`, or finishing.
                11 => {
                    let mut bookings =
                        crate::sidebar::test_support::bookings_in_each_state(snapshot.now);
                    bookings.truncate(usize::from(value) % (bookings.len() + 1));
                    let row = snapshot.rows_mut().next().unwrap();
                    row.as_agent_mut().unwrap().bookings = bookings;
                }
                _ => {
                    let row = &snapshot.worktree_groups[0].rows[0].id;
                    ui.toggles
                        .delegation_overrides
                        .extend([DelegationPin::current(&snapshot, row, value % 2 == 0)]);
                }
            }
            let before = ui.clone();
            let pane_before = pane_ui.clone();
            let theme = pane_ui.theme(&snapshot.theme);
            let expected =
                compose_lines(&snapshot, None, &before, &pane_before, &theme, width, height);
            let actual = compose_cached(&snapshot, &mut ui, &mut pane_ui, width, height);
            prop_assert_eq!(&actual, &expected, "step {} action {}", step, action);
            write_back(&mut ui, &mut pane_ui, actual);
        }
    }
}

fn visible_cards(
    frame: &compose::ComposedFrame,
    snapshot: &SidebarSnapshot,
    ui: &ViewState,
) -> BTreeSet<usize> {
    let roster = ui.visible_roster(snapshot);
    frame
        .painted_rows
        .iter()
        .map(|(id, _)| roster.ordinal_of_id(id).unwrap())
        .collect()
}

fn assert_painted(ui: &UiState, expected: BTreeSet<usize>) {
    let painted = &ui.card_heights.painted;
    assert_eq!(
        painted.len(),
        expected.len(),
        "each card must be painted at most once"
    );
    assert_eq!(painted.iter().copied().collect::<BTreeSet<_>>(), expected);
}

#[test]
fn paint_scope_tracks_window_epoch_and_selection() {
    let mut snapshot = fleet(124);
    let mut ui = ViewState {
        toggles: PresentationToggles {
            expanded_groups: snapshot
                .worktree_groups
                .iter()
                .map(|g| g.key.clone())
                .collect(),
            inactive_peek: Some(Default::default()),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pane_ui = UiState::default();
    let count = ui.visible_roster(&snapshot).len();
    assert_eq!(count, 124);
    let first = compose_cached(&snapshot, &mut ui, &mut pane_ui, 54, 40);
    assert_painted(&pane_ui, (0..count).collect());
    write_back(&mut ui, &mut pane_ui, first);
    ui.scroll_offset = 80;
    ui.viewport.offset_authoritative = true;
    let second = compose_cached(&snapshot, &mut ui, &mut pane_ui, 54, 40);
    let visible = visible_cards(&second, &snapshot, &ui);
    assert!(visible.len() < count / 2);
    assert_painted(&pane_ui, visible);
    write_back(&mut ui, &mut pane_ui, second);
    snapshot.now += Duration::from_secs(2);
    let third = compose_cached(&snapshot, &mut ui, &mut pane_ui, 54, 40);
    assert_painted(&pane_ui, (0..count).collect());
    write_back(&mut ui, &mut pane_ui, third);
    let roster = ui.visible_roster(&snapshot);
    let card_0 = roster.ordinal_of_id("card-0").unwrap();
    let card_1 = roster.ordinal_of_id("card-1").unwrap();
    for selected in [card_0, card_1] {
        ui.selected_index = Some(selected);
        let frame = compose_cached(&snapshot, &mut ui, &mut pane_ui, 54, 40);
        let mut expected = visible_cards(&frame, &snapshot, &ui);
        expected.extend([card_0, selected]);
        assert_painted(&pane_ui, expected);
        write_back(&mut ui, &mut pane_ui, frame);
    }
}
