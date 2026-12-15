use proptest::prelude::*;

use crate::agents::AgentStatus;
use crate::store::snapshot::{SidebarSubAgent, SidebarWorktreeKind};

use super::*;

#[derive(Clone, Debug)]
struct RowSpec {
    text: String,
    branch: String,
    status: AgentStatus,
    sub_agents: usize,
}

#[derive(Clone, Debug)]
struct ProviderSpec {
    product: String,
    art: Vec<String>,
    plan: String,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn adversarial_snapshot_data_does_not_panic(
        width in 0u16..=200,
        height in 0u16..=200,
        selected_index in prop::option::of(0usize..64),
        scroll_offset in 0usize..400,
        display_name in weird_text(),
        rows in prop::collection::vec(row_spec(), 0..16),
        provider in prop::option::of(provider_spec()),
    ) {
        let snapshot = build_adversarial_snapshot(display_name, rows, provider);
        let ui = ViewState {
            selected_index,
            scroll_offset,
            ..Default::default()
        };
        let pane_ui = UiState::default();

        let theme = Theme::for_sidebar(&snapshot.theme);
        let composed = compose_lines(&snapshot, None, &ui, &pane_ui, &theme, width, height);
        prop_assert_eq!(composed.interactions.line_count(), composed.lines.len());

        if width > 0 && height > 0 {
            let mut out = Vec::new();
            render_fixed(&mut out, &snapshot, width, height)
                .expect("fixed render succeeds");
            assert_painted_rows_are_composed_lines(&snapshot, ui, width, height)?;
        }

    }
}

/// Paint one frame and hold it to the frame contract: composed line `i` is buffer row `i`
/// (the line alone, cut at the pane edge) under label `i`.
fn assert_painted_rows_are_composed_lines(
    snapshot: &crate::store::snapshot::SidebarSnapshot,
    mut view: ViewState,
    width: u16,
    height: u16,
) -> Result<(), TestCaseError> {
    let mut ui = UiState::default();
    let theme = ui.theme(&snapshot.theme);
    let composed = compose_lines(snapshot, None, &view, &ui, theme.as_ref(), width, height);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    draw_to_terminal(&mut terminal, snapshot, None, &mut view, &mut ui).unwrap();
    let buffer = terminal.backend().buffer();
    let rows = ui.frame_rows(buffer).collect::<Vec<_>>();
    for (index, (line, label)) in composed.lines.iter().zip(&composed.sections).enumerate() {
        let Some(row) = rows.get(index) else {
            break;
        };
        prop_assert_eq!(row.plain_text(), line_cut_at(line, width), "row {}", index);
        prop_assert_eq!(row.label, label, "row {}", index);
    }
    // A pane too short for the pinned zones composes lines past its edge; they stay unpainted,
    // and none of them may be a row the screen-edge keys could select.
    let height = usize::from(height);
    for line in height..ui.interactions.line_count() {
        prop_assert_eq!(ui.interactions.row_at_line(line), None, "line {}", line);
    }
    Ok(())
}

/// One line painted alone into a one-row buffer `width` cells wide.
fn line_cut_at(line: &Line<'static>, width: u16) -> String {
    let area = ratatui::layout::Rect::new(0, 0, width, 1);
    let mut buffer = Buffer::empty(area);
    ratatui::widgets::Widget::render(
        ratatui::widgets::Paragraph::new(line.clone()),
        area,
        &mut buffer,
    );
    UiState::default()
        .frame_rows(&buffer)
        .next()
        .unwrap()
        .plain_text()
}

fn build_adversarial_snapshot(
    display_name: String,
    rows: Vec<RowSpec>,
    provider: Option<ProviderSpec>,
) -> crate::store::snapshot::SidebarSnapshot {
    let agents = rows
        .iter()
        .enumerate()
        .map(|(idx, row)| {
            let mut state = agent(
                &format!("agent-{idx}"),
                "claude",
                row.status,
                Some("/repo/main"),
                Some(&row.branch),
                Some(&row.text),
            );
            state.prompt = Some(row.text.clone());
            state.description = Some(row.text.clone());
            state.model = Some(row.text.clone());
            state.effort = Some(row.text.clone());
            state.usage.context_window = Some(200_000);
            state.usage.write_reading(
                crate::agents::context::reading::ContextReading::occupancy_only(
                    crate::agents::context::reading::Occupancy::tokens(
                        (idx as u64).saturating_mul(1000),
                    ),
                    crate::agents::context::reading::OccupancyMeasure::ProviderFigure,
                    fixed_now(),
                )
                .with_companion_percent(f64::from((idx % 101) as u8)),
            );
            state
        })
        .collect::<Vec<_>>();
    let mut snapshot = snapshot_with(agents);
    snapshot.display_name = display_name;
    for (idx, group) in std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .enumerate()
    {
        if let Some(row) = rows.get(idx % rows.len().max(1)) {
            group.key = row.text.clone();
            group.label = row.text.clone();
            group.kind = SidebarWorktreeKind::Worktree;
        }
        for (row_idx, rendered) in std::sync::Arc::make_mut(&mut group.rows)
            .iter_mut()
            .enumerate()
        {
            let Some(spec) = rows.get(row_idx % rows.len().max(1)) else {
                continue;
            };
            rendered.name = spec.text.clone();
            rendered.worktree_branch = Some(spec.branch.clone());
            if let Some(card) = rendered.as_agent_mut() {
                card.task = Some(spec.text.clone());
                card.prompt = Some(spec.text.clone());
                card.description = Some(spec.text.clone());
                card.model = Some(spec.text.clone());
                card.effort = Some(spec.text.clone());
                card.sub_agents = sub_agents(spec.sub_agents, &spec.text);
                card.turn_error_label = Some(spec.text.clone());
            }
        }
    }
    if let Some(provider) = provider {
        let mut panel = provider_panel("claude", "Claude", 5, true, false, Some((50, 75)));
        panel.product_name = provider.product;
        panel.art = provider.art;
        panel.plan = Some(crate::store::snapshot::ProviderPlan {
            tier: "max".to_owned(),
            name: Some(provider.plan),
        });
        snapshot.providers = vec![panel];
    }
    snapshot
}

fn sub_agents(count: usize, text: &str) -> Vec<SidebarSubAgent> {
    (0..count)
        .map(|idx| SidebarSubAgent {
            pane: None,
            first_prompt: None,
            finished_at: None,
            rested_at: None,
            turn_error_label: None,
            id: format!("sub-{idx}"),
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            prior_turn: false,
            reopenable: false,
            name: text.to_owned(),
            petname: None,
            provider_native: true,
            outcome: None,
            fast: false,
            stalled: false,
            compacting: false,
            status: AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: Some(text.to_owned()),
            profile: None,
            lane: None,
            model: Some(text.to_owned()),
            effort: Some(text.to_owned()),
            description: Some(text.to_owned()),
            tokens: Some(crate::store::snapshot::SubAgentTokens::Window(
                (idx as u64).saturating_mul(1_000_000),
            )),
            context_window: None,
            compaction_count: 0,
            cost_usd: Some(999_999.99),
            elapsed_secs: Some(idx as i64),
            started_at: Some(fixed_now()),
            last_activity: fixed_now(),
            quiet_since: None,
            registered_at: Some(fixed_now()),
        })
        .collect()
}

fn row_spec() -> impl Strategy<Value = RowSpec> {
    (weird_text(), weird_text(), 0_u8..6, 0_usize..24).prop_map(
        |(text, branch, status, sub_agents)| RowSpec {
            text,
            branch,
            status: status_from(status),
            sub_agents,
        },
    )
}

fn provider_spec() -> impl Strategy<Value = ProviderSpec> {
    (
        weird_text(),
        prop::collection::vec(weird_text(), 0..8),
        weird_text(),
    )
        .prop_map(|(product, art, plan)| ProviderSpec { product, art, plan })
}

fn weird_text() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            Just("a"),
            Just(" "),
            Just("界"),
            Just("🙂"),
            Just("\u{0301}"),
            Just("\u{200b}"),
            Just("\u{200d}"),
            Just("─"),
        ],
        0..160,
    )
    .prop_map(|parts| parts.concat())
}

fn status_from(value: u8) -> AgentStatus {
    match value {
        0 => AgentStatus::Running,
        1 => AgentStatus::Waiting,
        2 => AgentStatus::Idle,
        3 => AgentStatus::Success,
        4 => AgentStatus::Failed,
        _ => AgentStatus::Paused,
    }
}
