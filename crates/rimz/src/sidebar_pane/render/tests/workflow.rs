use super::*;
use crate::sidebar_pane::render::PresentationToggles;
use crate::sidebar_pane::render::theme::Component;
use crate::store::snapshot::SidebarWorkflow;

fn snapshot() -> SidebarSnapshot {
    crate::sidebar::scenario::Scenario::parse("workflow", "preset workflow")
        .unwrap()
        .at(Duration::ZERO)
}

fn runs(snapshot: &mut SidebarSnapshot) -> &mut Vec<SidebarWorkflow> {
    &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].workflows
}

fn run(snapshot: &mut SidebarSnapshot) -> &mut SidebarWorkflow {
    &mut runs(snapshot)[0]
}

#[test]
fn a_run_line_names_its_step_word_time_count_and_age() {
    for (name, word, asking, open) in [
        ("workflow_watching", "watching", false, 1),
        ("workflow_asking", "asking", true, 3),
    ] {
        let mut snapshot = snapshot();
        let run = run(&mut snapshot);
        let step = run.step.as_mut().unwrap();
        step.word = word.to_owned();
        step.asking = asking;
        run.open = open;
        for (nerd, no_color, suffix) in [
            (false, false, "unicode"),
            (true, false, "nerd"),
            (false, true, "no_color"),
        ] {
            snapshot.theme.glyphs.set = Some(if nerd { "nerd-font" } else { "unicode" }.to_owned());
            let theme = Theme::fixed_for_theme(no_color, &snapshot.theme);
            let lines = group_lines_at_width(&snapshot, &theme, 0, 64);
            let text = line_texts(&lines)[1].clone();
            assert!(text.contains("land ◉ merge queue"), "{name}: {text}");
            assert!(text.contains(&format!("{word} 23m")), "{name}: {text}");
            assert_eq!(text.contains("+2"), open == 3, "{name}: {text}");
            assert!(text.trim_end().ends_with("25m"), "{name}: {text}");
            let word_span = lines[1]
                .spans
                .iter()
                .find(|span| span.content == word)
                .unwrap();
            let tone = if asking {
                Component::WorkflowParked
            } else {
                Component::WorkflowState
            };
            assert_eq!(word_span.style, theme.styled(tone, Modifier::empty()));
            if no_color {
                assert!(lines[1].spans.iter().all(|span| span.style.fg.is_none()));
            }
            assert_snapshot(
                &format!("{name}_{suffix}"),
                snapshot_to_screen_for_theme(&snapshot, no_color, 64, 18),
            );
        }
    }
}

/// Narrower widths drop the age, then the count, then the workflow, then the step's time, and
/// only then cut the summary; the line never overflows.
#[test]
fn narrow_widths_drop_the_age_count_workflow_and_time_in_that_order() {
    let mut snapshot = snapshot();
    run(&mut snapshot).open = 3;
    let theme = Theme::fixed(false);
    for width in (12..=64).rev() {
        let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))[1].clone();
        let shown = [
            text.trim_end().ends_with("25m"),
            text.contains("+2"),
            text.contains("land "),
            text.contains("23m"),
        ];
        assert!(
            shown.windows(2).all(|pair| !pair[0] || pair[1]),
            "{width}: {text}"
        );
        assert!(
            unicode_width::UnicodeWidthStr::width(text.as_str()) <= width,
            "{width}: {text}"
        );
    }
    for width in [36, 30, 24, 18] {
        assert_snapshot(
            &format!("workflow_narrow_{width}"),
            snapshot_to_screen_for_theme(&snapshot, false, width as u16, 16),
        );
    }
}

#[test]
fn every_live_run_of_a_checkout_draws_its_own_line() {
    let mut snapshot = snapshot();
    let mut second = run(&mut snapshot).clone();
    second.run = crate::ids::WorkflowRunId::new();
    second.workflow = "review".to_owned();
    second.step.as_mut().unwrap().summary = "read the diff".to_owned();
    runs(&mut snapshot).push(second);
    let theme = Theme::fixed(false);
    let texts = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 64));
    assert!(texts[1].contains("land ◉ merge queue"), "{texts:?}");
    assert!(texts[2].contains("review ◉ read the diff"), "{texts:?}");
    assert_snapshot(
        "workflow_two_runs",
        snapshot_to_screen_for_theme(&snapshot, false, 64, 18),
    );
}

fn snapshot_to_screen_for_theme(
    snapshot: &SidebarSnapshot,
    no_color: bool,
    width: u16,
    height: u16,
) -> String {
    let pane_ui = UiState {
        theme_cache: Some((
            snapshot.theme.clone(),
            Rc::new(Theme::fixed_for_theme(no_color, &snapshot.theme)),
        )),
        ..Default::default()
    };
    let ui = ViewState {
        toggles: PresentationToggles {
            inactive_peek: Some(Default::default()),
            ..Default::default()
        },
        ..Default::default()
    };
    snapshot_to_screen_with_alert_and_ui(snapshot, None, &ui, &pane_ui, width, height)
}

/// The preset's run lane with its run gone, held by its open PR alone.
fn open_pr_snapshot() -> SidebarSnapshot {
    let mut snapshot = snapshot();
    runs(&mut snapshot).clear();
    snapshot
}

#[test]
fn rowless_header_drops_churn_before_its_name() {
    for snapshot in [snapshot(), open_pr_snapshot()] {
        rowless_header_drops_churn_before_its_name_in(snapshot);
    }
}

fn rowless_header_drops_churn_before_its_name_in(mut snapshot: SidebarSnapshot) {
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.trunk_sync = Some(crate::store::snapshot::WorktreeTrunkSync::Diverged);
    group.diff_added = Some(1234);
    group.diff_removed = Some(567);
    group.commits_ahead = Some(3);
    group.commits_behind = Some(1);
    let theme = Theme::fixed(false);
    let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 42))[0].clone();
    assert!(text.contains("merge-lane"), "{text}");
    assert!(!text.contains("+1234"), "churn yields to the name: {text}");
    let costs = CostRolls::default();
    let ctx = test_row_ctx(&snapshot, &theme, 42, 0, 0, &costs);
    let block = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None);
    assert_eq!(block.interactions.target_at(3, 0), None);
    assert!(
        !text.contains('▎'),
        "a rowless lane is never selected: {text}"
    );
    let shapes = [47, 46, 45, 35, 34, 33].map(|width| {
        let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))[0].clone();
        (
            text.contains("merge-lane"),
            text.contains("+1234"),
            text.contains("⇡3"),
        )
    });
    assert_eq!(
        shapes,
        [
            (true, true, true),
            (true, true, true),
            (true, false, true),
            (true, false, true),
            (true, false, true),
            (true, false, false)
        ]
    );
}

#[test]
fn rowless_lenses_queries_and_no_match_use_groups() {
    let snapshot = snapshot();
    let mut ui = ViewState::default();
    let pane_ui = UiState::default();
    for query in ["land", "merge-lane", "#91"] {
        ui.toggles.make_up_filter.query = Some(query.to_owned());
        let screen = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 54, 22);
        assert!(screen.contains("merge queue watching"), "{query}: {screen}");
        assert!(
            screen.contains("1/1"),
            "rowless match counts once: {screen}"
        );
        assert!(!screen.contains("no match"), "{screen}");
    }
    let open_pr = open_pr_snapshot();
    assert_eq!(BodyFilter::OpenPr.total(&open_pr.worktree_groups), 1);
    for query in ["merge-lane", "#91"] {
        ui.toggles.make_up_filter.query = Some(query.to_owned());
        let screen = snapshot_to_screen_with_alert_and_ui(&open_pr, None, &ui, &pane_ui, 54, 22);
        assert!(screen.contains("merge-lane"), "{query}: {screen}");
        assert!(
            screen.contains("1/1"),
            "an open PR lane counts once: {screen}"
        );
        assert!(!screen.contains("no match"), "{screen}");
    }
    ui.toggles.make_up_filter.query = Some("absent".to_owned());
    let screen = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 54, 22);
    assert!(screen.contains("no match"), "{screen}");
    ui.toggles.make_up_filter.query = None;
    for filter in [BodyFilter::Unread, BodyFilter::Status(AgentStatus::Running)] {
        ui.toggles.make_up_filter.filter = Some(filter);
        let screen = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 54, 22);
        assert!(!screen.contains("merge-lane"), "{screen}");
    }
}

#[test]
fn an_owned_run_line_leaves_its_word_to_the_owner_card() {
    let mut snapshot = super::worktree::pipeline_snapshot();
    let workflow = run(&mut self::snapshot()).clone();
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    let mut step = group.rows[0].clone();
    step.id = "step-session".to_owned();
    step.as_agent_mut().unwrap().handle = Some("sweeper".to_owned());
    step.as_agent_mut().unwrap().team = None;
    step.as_agent_mut().unwrap().status = AgentStatus::Waiting;
    let mut rows = group.rows.to_vec();
    rows.push(step.clone());
    group.rows = rows.into();
    group.workflows = vec![workflow];
    group.workflows[0].agent = Some((
        crate::ids::AgentKind::new_unchecked(&step.name),
        step.id.clone().into(),
    ));
    let theme = Theme::fixed(false);
    let costs = CostRolls::default();
    let ctx = test_row_ctx(&snapshot, &theme, 64, 0, 7, &costs);
    let block = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None);
    let texts = line_texts(&block.lines);
    assert!(
        texts[1].contains("◉ merge queue") && !texts[1].contains("watching"),
        "{texts:?}"
    );
    assert_eq!(block.interactions.row_map()[1], None);
    let mark = block.lines[1]
        .spans
        .iter()
        .find(|span| span.content == "◉")
        .unwrap();
    assert_eq!(
        mark.style,
        super::super::labels::status_style_at(&theme, AgentStatus::Waiting, 7)
            .add_modifier(Modifier::BOLD)
    );
    assert_snapshot(
        "workflow_with_team",
        snapshot_to_screen_for_theme(&snapshot, false, 64, 32),
    );

    run(&mut snapshot).agent.as_mut().unwrap().1 = "elsewhere".to_owned().into();
    let ctx = test_row_ctx(&snapshot, &theme, 64, 0, 7, &costs);
    let block = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None);
    assert_eq!(block.interactions.target_at(4, 1), None);
    assert!(line_texts(&block.lines)[1].contains("watching"));
}
