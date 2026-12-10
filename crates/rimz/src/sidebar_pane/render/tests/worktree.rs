use super::*;
use crate::sidebar_pane::render::PresentationToggles;
use crate::sidebar_pane::render::layout::{spans_width, text_width};
use crate::sidebar_pane::render::theme::Component;
use crate::store::snapshot::CacheClock;

#[test]
fn foreign_header_draws_its_repo_chip_in_the_qualifier_tone() {
    let mut snapshot = snapshot_with(vec![agent(
        "foreign",
        "claude",
        AgentStatus::Idle,
        Some("/home/me/dotfiles"),
        Some("main"),
        None,
    )]);
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.place = Some(crate::store::snapshot::SidebarPlace {
        path: std::path::PathBuf::from("/home/me/dotfiles"),
        foreign: true,
    });
    group.label_qualifier = Some("dotfiles".to_owned());
    let theme = Theme::fixed(false);
    let lines = group_lines(&snapshot, &theme, 0);
    let qualifier = lines[0]
        .spans
        .iter()
        .find(|span| span.content.as_ref() == " · dotfiles")
        .expect("foreign qualifier");
    assert_eq!(
        qualifier.style,
        theme.styled(Component::WorktreeQualifier, Modifier::empty())
    );
    let text = snapshot_to_screen(&snapshot, 44, 14);
    assert!(text.contains("⑂ dotfiles · main · dotfiles"), "{text}");
}

#[test]
fn header_shows_the_branch_beside_the_lane_label_only_when_they_differ() {
    let theme = Theme::fixed(false);
    let header_style = theme.styled(Component::WorktreeHeader, Modifier::BOLD);
    let inactive_header_style = theme.muted().add_modifier(Modifier::BOLD);
    let root_label_style = theme.styled(Component::WorktreeRootLabel, Modifier::empty());
    let branch_style = theme.styled(Component::WorktreeBranchName, Modifier::empty());

    for (path, branch, shown) in [
        ("/repo/shared", "feature", Some(" · feature")),
        ("/repo/main", "main", None),
    ] {
        let snapshot = snapshot_with(vec![agent(
            "worker",
            "claude",
            AgentStatus::Idle,
            Some(path),
            Some(branch),
            None,
        )]);
        let lines = group_lines(&snapshot, &theme, 0);
        let branch_span = lines[0]
            .spans
            .iter()
            .find(|span| span.content.as_ref() == format!(" · {branch}"));
        assert_eq!(
            branch_span.map(|span| span.content.as_ref()),
            shown,
            "{path}: {:?}",
            lines[0]
        );
        if let Some(span) = branch_span {
            assert_eq!(span.style, branch_style);
        }
    }

    // A non-root group whose label happens to be `root` still uses ordinary emphasis:
    // the renderer reads the structural `root_lane` bit, never the label text.
    let mut non_root = snapshot_with(vec![agent(
        "worker",
        "claude",
        AgentStatus::Idle,
        Some("/srv/root"),
        Some("main"),
        None,
    )]);
    let group = &mut std::sync::Arc::make_mut(&mut non_root.worktree_groups)[0];
    group.label = crate::ids::LaneName::TRUNK.to_owned();
    group.root_lane = false;
    group.branch = Some("main".to_owned());
    let lines = group_lines(&non_root, &theme, 0);
    assert_eq!(lines[0].spans[1].content, "⑂ root");
    assert_eq!(lines[0].spans[1].style, header_style);
    assert_eq!(lines[0].spans[2].content, " · main");
    assert_eq!(lines[0].spans[2].style, branch_style);

    // A root group with a shown branch draws the glyph and branch in header weight
    // and `root · ` in the quiet `WorktreeRootLabel` tone, both active and inactive.
    for (inactive, weight) in [(false, header_style), (true, inactive_header_style)] {
        for branch in ["master", "main"] {
            let mut snapshot = snapshot_with(vec![agent(
                "worker",
                "claude",
                AgentStatus::Idle,
                Some("/repo"),
                Some(branch),
                None,
            )]);
            let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
            group.label = crate::ids::LaneName::TRUNK.to_owned();
            group.root_lane = true;
            group.branch = Some(branch.to_owned());
            group.inactive = inactive.then_some(crate::store::snapshot::SidebarInactive::Landed);
            let lines = group_lines(&snapshot, &theme, 0);
            let spans = &lines[0].spans;
            assert_eq!(
                spans[1..4]
                    .iter()
                    .map(|span| (span.content.as_ref(), span.style))
                    .collect::<Vec<_>>(),
                vec![
                    ("⑂ ", weight),
                    ("root · ", root_label_style),
                    (branch, weight),
                ],
                "inactive={inactive} branch={branch}: {spans:?}"
            );
            assert!(
                !root_label_style.add_modifier.contains(Modifier::BOLD),
                "WorktreeRootLabel stays unbolded"
            );
        }
    }

    // Under NO_COLOR, weight alone still distinguishes glyph + branch from `root · `.
    let plain = Theme::fixed(true);
    let mut no_color_root = snapshot_with(vec![agent(
        "worker",
        "claude",
        AgentStatus::Idle,
        Some("/repo"),
        Some("master"),
        None,
    )]);
    let group = &mut std::sync::Arc::make_mut(&mut no_color_root.worktree_groups)[0];
    group.label = crate::ids::LaneName::TRUNK.to_owned();
    group.root_lane = true;
    group.branch = Some("master".to_owned());
    let lines = group_lines(&no_color_root, &plain, 0);
    assert_eq!(
        lines[0].spans[1..4]
            .iter()
            .map(|span| (span.content.as_ref(), span.style))
            .collect::<Vec<_>>(),
        vec![
            (
                "⑂ ",
                plain.styled(Component::WorktreeHeader, Modifier::BOLD)
            ),
            (
                "root · ",
                plain.styled(Component::WorktreeRootLabel, Modifier::empty()),
            ),
            (
                "master",
                plain.styled(Component::WorktreeHeader, Modifier::BOLD),
            ),
        ]
    );

    // A root group with no branch shown keeps header weight on `root`: detached HEAD,
    // plain directory (kind `Root`), and a branch named `root`.
    for (kind, branch, expected_label) in [
        (
            crate::store::snapshot::SidebarWorktreeKind::Worktree,
            None,
            "⑂ root",
        ),
        (
            crate::store::snapshot::SidebarWorktreeKind::Root,
            None,
            "root",
        ),
        (
            crate::store::snapshot::SidebarWorktreeKind::Worktree,
            Some("root"),
            "⑂ root",
        ),
    ] {
        let mut snapshot = snapshot_with(vec![agent(
            "worker",
            "claude",
            AgentStatus::Idle,
            Some("/repo"),
            branch,
            None,
        )]);
        let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
        group.kind = kind;
        group.label = crate::ids::LaneName::TRUNK.to_owned();
        group.root_lane = true;
        group.branch = branch.map(str::to_owned);
        let lines = group_lines(&snapshot, &theme, 0);
        assert_eq!(lines[0].spans[1].content, expected_label);
        assert_eq!(lines[0].spans[1].style, header_style);
        assert!(
            !lines[0]
                .spans
                .iter()
                .any(|span| span.style == root_label_style),
            "no branch means no quiet label: {:?}",
            lines[0]
        );
    }
}

#[test]
fn root_header_keeps_emphasis_and_monotone_elements_across_widths() {
    let theme = Theme::fixed(false);
    let header_style = theme.styled(Component::WorktreeHeader, Modifier::BOLD);
    let inactive_header_style = theme.muted().add_modifier(Modifier::BOLD);
    let root_label_style = theme.styled(Component::WorktreeRootLabel, Modifier::empty());

    // Standalone root header: walk every width from widest down to 3 cells (gutters + 1),
    // checking per-span emphasis on every surviving character and exact clip boundaries.
    for (inactive, weight) in [(false, header_style), (true, inactive_header_style)] {
        let mut snapshot = snapshot_with(vec![agent(
            "worker",
            "claude",
            AgentStatus::Idle,
            Some("/repo"),
            Some("master"),
            None,
        )]);
        let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
        group.label = crate::ids::LaneName::TRUNK.to_owned();
        group.root_lane = true;
        group.branch = Some("master".to_owned());
        group.inactive = inactive.then_some(crate::store::snapshot::SidebarInactive::Landed);

        let full = "⑂ root · master";
        // Two gutters + 1-cell gap => full fits at text_width(full) + 3 = 18.
        let full_fits = text_width(full) + 3;
        let mut previous_prefix = String::new();
        for width in (3..=24).rev() {
            let lines = group_lines_at_width(&snapshot, &theme, 0, width);
            let spans = &lines[0].spans;
            assert!(spans_width(spans) <= width, "width={width}: {spans:?}");
            // Spans between the left gutter (index 0) and right gutter (last),
            // dropping any trailing seal/space fill span (omitted when middle == 0).
            let mut label_spans = &spans[1..spans.len() - 1];
            if label_spans.last().is_some_and(|span| {
                span.style == theme.styled(Component::LaneSpine, Modifier::DIM)
                    || span.style == theme.faint()
            }) {
                label_spans = &label_spans[..label_spans.len() - 1];
            }
            let rendered: String = label_spans.iter().map(|s| s.content.as_ref()).collect();
            if width >= full_fits {
                assert_eq!(rendered, full, "width={width}");
            } else {
                assert!(rendered.ends_with('…'), "width={width}: {rendered:?}");
                assert_eq!(text_width(&rendered), (width - 3).max(1), "width={width}");
            }
            let prefix = rendered.trim_end_matches('…');
            assert!(
                full.starts_with(prefix),
                "width={width}: {prefix:?} is a prefix of {full:?}"
            );
            if !previous_prefix.is_empty() {
                assert!(
                    previous_prefix.starts_with(prefix),
                    "width={width}: narrower prefix {prefix:?} must not exceed wider {previous_prefix:?}"
                );
            }
            previous_prefix = prefix.to_owned();

            // Check every non-ellipsis character keeps its exact role style.
            let mut char_offset = 0;
            for span in label_spans {
                for ch in span.content.chars() {
                    if ch == '…' {
                        continue;
                    }
                    let expected_style = if (2..9).contains(&char_offset) {
                        root_label_style
                    } else {
                        weight
                    };
                    assert_eq!(
                        span.style, expected_style,
                        "inactive={inactive} width={width} char {ch:?} at {char_offset} in {label_spans:?}"
                    );
                    char_offset += 1;
                }
            }
        }
    }

    // Root header with CI verdict and PR badge: test each element's exact drop width ±1
    // and assert monotone element admission across a 1-column walk down from 54 to 4.
    let mut snapshot = snapshot_with(vec![agent(
        "worker",
        "claude",
        AgentStatus::Idle,
        Some("/repo"),
        Some("master"),
        None,
    )]);
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.label = crate::ids::LaneName::TRUNK.to_owned();
    group.root_lane = true;
    group.branch = Some("master".to_owned());
    group.ci = Some(crate::store::snapshot::WorktreeCi::Passing);
    group.pr_number = Some(91);
    group.commits_ahead = Some(2);

    // Right side is `⇡2` (2 cells); gutters take 2 cells; gap takes 1 cell => avail = width - 5.
    // `ci` is `" ✓"` (2 cells), admitted when `2 < avail` => width >= 8.
    // `badge` is `" #91"` (4 cells), admitted when `2 + 4 < avail` => width >= 12.
    for (width, has_ci, has_badge) in [
        (7, false, false),
        (8, true, false),
        (9, true, false),
        (11, true, false),
        (12, true, true),
        (13, true, true),
    ] {
        let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))[0].clone();
        assert_eq!(text.contains('✓'), has_ci, "width={width}: {text:?}");
        assert_eq!(text.contains("#91"), has_badge, "width={width}: {text:?}");
    }

    let mut seen_ci = true;
    let mut seen_badge = true;
    let mut seen_branch_start = true;
    for width in (4..=54).rev() {
        let lines = group_lines_at_width(&snapshot, &theme, 0, width);
        let text = line_texts(&lines)[0].clone();
        assert!(
            spans_width(&lines[0].spans) <= width,
            "width={width}: {text:?}"
        );
        let has_ci = text.contains('✓');
        let has_badge = text.contains("#91");
        let has_branch_start = text.contains("root · m");
        assert!(
            !has_ci || seen_ci,
            "CI reappeared at narrower width={width}: {text:?}"
        );
        assert!(
            !has_badge || seen_badge,
            "PR badge reappeared at narrower width={width}: {text:?}"
        );
        assert!(
            !has_branch_start || seen_branch_start,
            "branch reappeared at narrower width={width}: {text:?}"
        );
        seen_ci = has_ci;
        seen_badge = has_badge;
        seen_branch_start = has_branch_start;
    }
}

#[test]
fn filtered_team_cards_render_and_open_as_unfiltered() {
    let members = [AgentStatus::Running, AgentStatus::Idle]
        .into_iter()
        .enumerate()
        .map(|(index, status)| {
            let mut member = agent(
                if index == 0 { "worker" } else { "context" },
                "claude",
                status,
                Some("/repo/main"),
                Some("main"),
                Some(if index == 0 {
                    "matched task"
                } else {
                    "context task"
                }),
            );
            member.team = Some("crew".to_owned());
            member.model = Some("opus".to_owned());
            member.usage.context_pct = Some(38);
            member
        })
        .collect::<Vec<_>>();
    let mut snapshot = snapshot_with(members);
    for row in std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    ) {
        let name = if row.status() == Some(AgentStatus::Running) {
            "worker"
        } else {
            "context"
        };
        row.as_agent_mut().unwrap().handle = Some(name.to_owned());
    }
    snapshot.theme.display.card_density = crate::config::CardDensityMode::Compact;
    let match_id = snapshot.worktree_groups[0]
        .rows
        .iter()
        .find(|row| row.status() == Some(AgentStatus::Running))
        .unwrap()
        .id
        .clone();
    let mut ui = ViewState {
        toggles: PresentationToggles {
            make_up_filter: BodyLens::from(BodyFilter::Status(AgentStatus::Running)),
            ..Default::default()
        },
        ..Default::default()
    };
    let pane_ui = UiState::default();
    ui.selected_index = ui.visible_roster(&snapshot).ordinal_of_id(&match_id);
    let theme = Theme::fixed(false);
    let block = super::super::compose_lines(&snapshot, None, &ui, &pane_ui, &theme, 54, 40);
    let context = block
        .lines
        .iter()
        .flat_map(|line| &line.spans)
        .find(|span| span.content == "context")
        .expect("context teammate stays visible");
    assert_eq!(context.style.fg, Some(theme.provider_brand_tone("claude")));
    let matched = block
        .lines
        .iter()
        .flat_map(|line| &line.spans)
        .find(|span| span.content == "worker")
        .unwrap();
    assert_eq!(matched.style.fg, Some(theme.provider_brand_tone("claude")));
    let screen = snapshot_to_screen_with_alert_and_ui(&snapshot, None, &ui, &pane_ui, 54, 40);
    assert!(
        !screen.contains("context task"),
        "the unselected teammate stays compact: {screen}"
    );
    ui.toggles.make_up_filter = BodyLens::default();
    let unfiltered = super::super::compose_lines(&snapshot, None, &ui, &pane_ui, &theme, 54, 40);
    let card_lines = |frame: super::super::compose::ComposedFrame| {
        frame
            .lines
            .into_iter()
            .enumerate()
            .filter_map(|(index, line)| frame.interactions.row_at_line(index).map(|_| line))
            .collect::<Vec<_>>()
    };
    assert_eq!(card_lines(block), card_lines(unfiltered));
}

pub(super) fn pipeline_snapshot() -> SidebarSnapshot {
    let agents = ["planner", "coder"].map(|role| {
        let mut member = agent(
            role,
            "claude",
            AgentStatus::Running,
            Some("/repo/pipeline"),
            Some("pipeline"),
            None,
        );
        member.team = Some("forge".to_owned());
        member.role = Some(role.to_owned());
        member
    });
    let mut snapshot = snapshot_with(agents.into());
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pipeline =
        Some(crate::store::snapshot::SidebarPipeline {
            stages: ["Explore", "Plan", "Implement", "Review", "Ship"]
                .map(str::to_owned)
                .into(),
            stage: "Implement".to_owned(),
            owner: Some("coder".to_owned()),
            started_at: Some(fixed_now() - Duration::from_secs(2_832)),
            stage_started_at: Some(fixed_now() - Duration::from_secs(2_832)),
            stage_prior_secs: 0,
            visited: Default::default(),
            done_at: None,
        });
    snapshot
}

#[test]
fn no_selection_opens_no_card_and_draws_no_lane() {
    let members = ["planner", "coder"].map(|handle| {
        let mut member = agent(
            handle,
            "claude",
            AgentStatus::Idle,
            Some("/repo/main"),
            Some("main"),
            Some("folded task"),
        );
        member.team = Some("forge".to_owned());
        member.role = Some(handle.to_owned());
        member.model = Some("opus".to_owned());
        member.usage.context_pct = Some(38);
        member
    });
    let mut snapshot = snapshot_with(members.into());
    snapshot.theme.display.card_density = crate::config::CardDensityMode::Compact;
    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState::default(),
        &UiState::default(),
        54,
        18,
    );
    assert!(
        !rendered.contains("folded task"),
        "both teammates rest:\n{rendered}"
    );
    for glyph in ['▌', '▐', '▎', '🮇'] {
        assert!(
            !rendered.contains(glyph),
            "no selection glyph {glyph}:\n{rendered}"
        );
    }
    assert!(
        !rendered
            .lines()
            .find(|line| line.contains("⑂ main"))
            .unwrap()
            .contains('┄')
    );
    assert_snapshot("no_selection_opens_no_card_and_draws_no_lane", rendered);
}

#[test]
fn header_label_parts_keep_styles_when_clipped() {
    let theme = Theme::fixed(false);
    for finished in [false, true] {
        for (qualifier, team, full, clipped) in [
            (Some("q"), Some("t"), "x · q · t", "x · q ·…"),
            (Some("q"), None, "x · q", "x ·…"),
            (None, Some("t"), "x · t", "x ·…"),
        ] {
            let mut snapshot = pristine_worktree_with_pr_state(None);
            let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
            group.kind = crate::store::snapshot::SidebarWorktreeKind::Root;
            group.label = "x".to_owned();
            group.branch = None;
            group.label_qualifier = qualifier.map(str::to_owned);
            group.team = team.map(str::to_owned);
            group.inactive = (finished).then_some(crate::store::snapshot::SidebarInactive::Landed);
            let label_style = if finished {
                theme.muted().add_modifier(Modifier::BOLD)
            } else {
                theme.styled(Component::WorktreeHeader, Modifier::BOLD)
            };
            // Two gutter cells and the header's one-cell gap are reserved.
            let fits = text_width(full) + 3;
            for width in [fits - 1, fits, fits + 1] {
                let costs = CostRolls::default();
                let ctx = test_row_ctx(&snapshot, &theme, width, 0, 0, &costs);
                let lines =
                    worktree_group_block(&ctx, &snapshot.worktree_groups[0], true, None).lines;
                let spans = &lines[0].spans;
                assert_eq!(spans[1].content, "x");
                assert_eq!(spans[1].style, label_style);
                let label_text: String = spans[1..spans.len() - 2]
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect();
                if width < fits {
                    assert_eq!(label_text, clipped);
                    let tail_component = if team.is_some() {
                        Component::TeamLabel
                    } else {
                        Component::WorktreeQualifier
                    };
                    if qualifier.is_some() && team.is_some() {
                        assert_eq!(spans[2].content, " · q");
                        assert_eq!(
                            spans[2].style,
                            theme.styled(Component::WorktreeQualifier, Modifier::empty())
                        );
                    }
                    let last_label = &spans[spans.len() - 3];
                    assert_eq!(last_label.content, " ·…");
                    assert_eq!(
                        last_label.style,
                        theme.styled(tail_component, Modifier::empty())
                    );
                } else {
                    assert_eq!(label_text, full);
                    for (suffix, component) in qualifier
                        .map(|_| (" · q", Component::WorktreeQualifier))
                        .into_iter()
                        .chain(team.map(|_| (" · t", Component::TeamLabel)))
                    {
                        assert_eq!(
                            spans
                                .iter()
                                .find(|span| span.content == suffix)
                                .unwrap()
                                .style,
                            theme.styled(component, Modifier::empty())
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn selected_header_seal_fill_thresholds() {
    let theme = Theme::fixed(false);
    for root in [false, true] {
        let mut snapshot =
            pristine_worktree_with_pr_state(Some(crate::store::snapshot::WorktreePrState::Open));
        let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
        group.label = "x".to_owned();
        group.branch = None;
        if root {
            group.kind = crate::store::snapshot::SidebarWorktreeKind::Root;
        }
        // Root: label 1 + gutters 2. Worktree: label 3 + right cluster 6 + gutters 2.
        let cases = if root {
            [(3, ""), (4, " "), (5, " ┄")]
        } else {
            [(12, " "), (13, "  "), (14, " ┄ ")]
        };
        for (width, expected) in cases {
            let lines = group_lines_at_width(&snapshot, &theme, 0, width);
            let spans = &lines[0].spans;
            let fill = spans
                .iter()
                .skip(2)
                .take(spans.len() - 3)
                .find(|span| span.content == expected);
            if expected.is_empty() {
                assert_eq!(line_texts(&lines)[0], "▎x🮇");
            } else {
                assert_eq!(
                    fill.expect("header fill").style,
                    theme.styled(Component::LaneSpine, Modifier::DIM)
                );
            }
        }
    }
}

#[test]
fn empty_pipeline_is_inert_and_expanded_less_tail_toggles_without_ordinal() {
    let theme = Theme::fixed(false);
    let cost_rolls = CostRolls::default();
    let mut snapshot = pipeline_snapshot();
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows)
        .clear();
    let ctx = test_row_ctx(&snapshot, &theme, 54, 0, 0, &cost_rolls);
    let block = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None);
    assert!(line_texts(&block.lines)[1].contains("Implement"));
    assert_eq!(block.interactions.row_map()[1], None);
    assert!(
        !block
            .interactions
            .regions()
            .iter()
            .any(|region| region.rows.contains(&1))
    );

    let mut snapshot = snapshot_with(
        (0..9)
            .map(|index| {
                agent(
                    &format!("idle-{index}"),
                    "claude",
                    AgentStatus::Idle,
                    Some("/repo/pipeline"),
                    Some("pipeline"),
                    None,
                )
            })
            .collect(),
    );
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].inactive = None;
    let ctx = test_row_ctx(&snapshot, &theme, 54, 0, 0, &cost_rolls);
    let group = &snapshot.worktree_groups[0];
    let block = worktree_group_block(&ctx, group, true, None);
    let tail = line_texts(&block.lines)
        .iter()
        .position(|text| text.contains("− less"))
        .unwrap();
    assert_eq!(block.interactions.row_map()[tail], None);
    assert_eq!(
        block
            .interactions
            .regions()
            .iter()
            .filter(|region| region.rows.contains(&tail))
            .collect::<Vec<_>>(),
        vec![&HitRegion::whole_line(
            tail,
            HitTarget::ToggleGroup(group.key.clone())
        )]
    );
}

#[test]
fn pr_stack_orders_multiple_levels_and_leaves_url_less_members_unlinked() {
    use crate::store::snapshot::StackPr;
    let theme = Theme::fixed(false);
    let mut snapshot = pristine_worktree_with_pr_state(None);
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.pr_number = Some(2);
    group.pr_url = Some("https://example.com/2".to_owned());
    group.pr_stack.below = vec![StackPr {
        number: 1,
        url: Some("https://example.com/1".to_owned()),
    }];
    group.pr_stack.above = vec![
        vec![
            StackPr {
                number: 3,
                url: None,
            },
            StackPr {
                number: 4,
                url: Some("https://example.com/4".to_owned()),
            },
        ],
        vec![StackPr {
            number: 5,
            url: Some("https://example.com/5".to_owned()),
        }],
    ];
    let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 80))[0].clone();
    assert!(text.contains(" #1→#2→#3,#4→#5"), "{text}");
    assert_eq!(
        group_hyperlinks_at_width(&snapshot, &theme, 0, 80),
        [1, 2, 4, 5].map(|number| {
            let offset = text.find(&format!("#{number}")).unwrap();
            let start = u16::try_from(text_width(&text[..offset])).unwrap();
            (0, start..start + 2, format!("https://example.com/{number}"))
        })
    );
}

#[test]
fn render_pipeline_states() {
    for (name, stage, clock, nerd, width) in [
        ("pipeline_running", "Implement", true, false, 54),
        ("pipeline_done_unicode", "Done", true, false, 54),
        ("pipeline_done_nerd", "Done", true, true, 54),
        ("pipeline_undeclared", "Investigate", true, false, 54),
        ("pipeline_no_clock", "Implement", false, false, 54),
        ("pipeline_narrow", "Implement", true, false, 22),
    ] {
        let mut snapshot = pipeline_snapshot();
        let pipeline = std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0]
            .pipeline
            .as_mut()
            .unwrap();
        pipeline.stage = stage.to_owned();
        if stage == "Done" {
            pipeline.done_at = Some(fixed_now() - Duration::from_secs(12));
        }
        if !clock {
            pipeline.started_at = None;
            pipeline.stage_started_at = None;
        }
        if nerd {
            snapshot.theme.glyphs.set = Some("nerd_font".to_owned());
        }
        let rendered = snapshot_to_screen(&snapshot, width, 24);
        assert!(rendered.contains(stage), "{rendered}");
        if width == 22 {
            assert!(!rendered.contains('◉'), "track drops whole: {rendered}");
            assert!(rendered.contains("Implement 47m"));
            assert!(!rendered.contains(" / "));
            assert!(!rendered.contains("forge"), "team drops first: {rendered}");
        }
        assert_snapshot(name, rendered);
    }
}

#[test]
fn render_pipeline_folded_stage() {
    let mut snapshot = pipeline_snapshot();
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.inactive = Some(crate::store::snapshot::SidebarInactive::Landed);
    group.pipeline.as_mut().unwrap().stage = "Done".to_owned();
    for row in std::sync::Arc::make_mut(&mut group.rows) {
        row.as_agent_mut().unwrap().status = AgentStatus::Success;
    }
    group.status_counts = crate::sidebar::test_support::status_counts_from_rows(&group.rows);
    let closed = snapshot_to_screen(&snapshot, 54, 20);
    assert!(
        closed.contains("[ ▸ 1 inactive ]") && !closed.contains("forge · Done"),
        "{closed}"
    );
    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState {
            toggles: PresentationToggles {
                inactive_peek: Some(Default::default()),
                ..Default::default()
            },
            ..Default::default()
        },
        &UiState::default(),
        54,
        20,
    );
    assert!(rendered.contains("forge · Done"), "{rendered}");
    assert!(!rendered.contains('●'));
    let theme = Theme::fixed(false);
    assert!(
        group_lines_at_width(&snapshot, &theme, 0, 54)[0]
            .spans
            .iter()
            .all(|span| !span.content.contains("forge"))
    );
    assert_snapshot("pipeline_folded", rendered);
}

#[test]
fn pipeline_click_and_status_style_follow_visible_owner() {
    let mut snapshot = pipeline_snapshot();
    let theme = Theme::fixed(false);
    let cost_rolls = CostRolls::default();
    for owner in [Some("coder"), Some("absent"), None] {
        let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
        group.pipeline.as_mut().unwrap().owner = owner.map(str::to_owned);
        let owner_index = group
            .rows
            .iter()
            .position(|row| row.display_name() == "coder")
            .unwrap();
        std::sync::Arc::make_mut(&mut group.rows)[owner_index]
            .as_agent_mut()
            .unwrap()
            .status = AgentStatus::Waiting;
        let ctx = test_row_ctx(&snapshot, &theme, 54, 0, 7, &cost_rolls);
        let block = worktree_group_block(&ctx, &snapshot.worktree_groups[0], false, None);
        assert_eq!(
            block.interactions.target_at(4, 1),
            Some(HitTarget::Row(owner_index))
        );
        assert_eq!(block.interactions.row_map()[1], None);
        let current = block.lines[1]
            .spans
            .iter()
            .find(|span| span.content == theme.glyph(crate::config::GlyphRole::PipelineCurrent))
            .unwrap();
        assert_eq!(
            current.style,
            if owner == Some("coder") {
                super::super::labels::status_style_at(&theme, AgentStatus::Waiting, 7)
            } else {
                theme.muted()
            }
        );
        let name = block.lines[1]
            .spans
            .iter()
            .find(|span| span.content == "Implement")
            .unwrap();
        assert_eq!(name.style, current.style);
    }
}

#[test]
fn pipeline_completion_styles_and_width_admission() {
    let mut snapshot = pipeline_snapshot();
    let theme = Theme::fixed(false);
    for stage in ["Implement", "Done"] {
        std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0]
            .pipeline
            .as_mut()
            .unwrap()
            .stage = stage.to_owned();
        let lines = group_lines_at_width(&snapshot, &theme, 0, 54);
        let line = &lines[1];
        for role in [GlyphRole::PipelinePassed, GlyphRole::PipelineDone] {
            let spans = line
                .spans
                .iter()
                .filter(|span| span.content == theme.glyph(role));
            for span in spans {
                assert_eq!(
                    span.style,
                    theme.styled(Component::PipelinePassed, Modifier::empty())
                );
            }
        }
        assert!(
            line.spans
                .iter()
                .any(|span| span.content == theme.glyph(GlyphRole::PipelinePassed))
        );
        if stage == "Done" {
            assert!(
                line.spans
                    .iter()
                    .any(|span| span.content == theme.glyph(GlyphRole::PipelineDone))
            );
        }
        let team = line.spans.iter().find(|span| span.content == "forge ");
        assert!(
            team.is_some(),
            "the team badge leads the track without a value seam"
        );
        let team = team.unwrap();
        assert_eq!(
            team.style,
            theme.styled(Component::TeamLabel, Modifier::empty())
        );
    }
    let pipeline = std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0]
        .pipeline
        .as_mut()
        .unwrap();
    pipeline.stage = "Implement".to_owned();
    pipeline.stage_started_at = Some(fixed_now() - Duration::from_secs(7));
    for (width, expected) in [
        (35, "● ● ◉ Implement 7s ○ ○"),
        (36, "forge ● ● ◉ Implement 7s ○ ○"),
        (37, "forge ● ● ◉ Implement 7s ○ ○"),
        (29, "● ● ◉ Implement ○ ○"),
        (30, "● ● ◉ Implement 7s ○ ○"),
        (31, "● ● ◉ Implement 7s ○ ○"),
        (26, "Implement 7s"),
        (27, "● ● ◉ Implement ○ ○"),
        (28, "● ● ◉ Implement ○ ○"),
        (19, "Implement"),
        (20, "Implement 7s"),
        (21, "Implement 7s"),
        (16, "Impleme…"),
        (17, "Implement"),
        (18, "Implement"),
        // The clock needs two cells of name beside it (`I…`), never a bare `…`.
        (9, "Impl…"),
        (10, "I…"),
        (11, "Im…"),
    ] {
        let lines = group_lines_at_width(&snapshot, &theme, 0, width);
        let text = lines[1]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(text.contains(expected), "{width}: {text}");
        assert_eq!(text.contains("forge"), width >= 36, "{width}: {text}");
        assert_eq!(text.contains('◉'), width >= 27, "{width}: {text}");
        assert_eq!(
            text.contains(" 7s"),
            width >= 30 || (20..27).contains(&width),
            "{width}: {text}"
        );
        assert_eq!(text.ends_with("47m🮇"), width >= 10, "{width}: {text}");
        assert!(!text.contains(" / "), "{width}: {text}");
        assert!(spans_width(&lines[1].spans) <= width, "{width}: {text}");
    }
    // An undeclared stage has no track to drop, so it keeps its badge at a
    // width where a tracked stage has lost its badge.
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0]
        .pipeline
        .as_mut()
        .unwrap()
        .stage = "Investigate".to_owned();
    let lines = group_lines_at_width(&snapshot, &theme, 0, 32);
    let text = lines[1]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert!(text.contains("forge · Investigate"), "{text}");
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0]
        .pipeline
        .as_mut()
        .unwrap()
        .stage = "Implement".to_owned();
    // An in-place team's lane is named after the team, so its pipeline line drops the badge.
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].label = "forge".to_owned();
    let lines = group_lines_at_width(&snapshot, &theme, 0, 54);
    assert!(
        lines[1]
            .spans
            .iter()
            .all(|span| !span.content.contains("forge"))
    );
}

#[test]
fn pipeline_revisited_future_dots_are_warm_and_hollow() {
    let mut snapshot = pipeline_snapshot();
    let theme = Theme::fixed(false);
    let warm = theme.styled(Component::PipelineRevisited, Modifier::empty());
    assert_ne!(warm, theme.muted());
    for (stage, visited, warm_count) in [
        ("Implement", vec!["Review"], 1),
        ("Implement", vec!["Explore", "Plan"], 0),
        ("Done", vec!["Review"], 0),
        ("Investigate", vec!["Review"], 0),
    ] {
        let pipeline = std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0]
            .pipeline
            .as_mut()
            .unwrap();
        pipeline.stage = stage.to_owned();
        pipeline.visited = visited.into_iter().map(str::to_owned).collect();
        let lines = group_lines_at_width(&snapshot, &theme, 0, 54);
        let spans = &lines[1].spans;
        assert_eq!(
            spans.iter().filter(|span| span.style == warm).count(),
            warm_count
        );
        for span in spans.iter().filter(|span| span.style == warm) {
            assert_eq!(span.content, theme.glyph(GlyphRole::PipelineFuture));
        }
        if stage == "Implement" {
            let future = spans
                .iter()
                .filter(|span| span.content == theme.glyph(GlyphRole::PipelineFuture))
                .collect::<Vec<_>>();
            assert_eq!(future.len(), 2);
            assert_eq!(
                future[0].style,
                if warm_count == 1 { warm } else { theme.muted() }
            );
            assert_eq!(future[1].style, theme.muted());
            for span in spans
                .iter()
                .filter(|span| span.content == theme.glyph(GlyphRole::PipelinePassed))
            {
                assert_eq!(
                    span.style,
                    theme.styled(Component::PipelinePassed, Modifier::empty())
                );
            }
            let current = spans
                .iter()
                .find(|span| span.content == theme.glyph(GlyphRole::PipelineCurrent))
                .unwrap();
            let name = spans
                .iter()
                .find(|span| span.content == "Implement")
                .unwrap();
            assert_eq!(current.style, name.style);
        }
    }
}

#[test]
fn pipeline_clocks_are_independent_and_pinned_right() {
    let mut snapshot = pipeline_snapshot();
    let theme = Theme::fixed(false);
    for (stage, prior, stage_secs, total_secs, stage_label, total_label) in [
        ("Implement", 1080, Some(7), Some(2832), "18m", "47m"),
        ("Implement", 0, Some(1080), Some(3720), "18m", "1h02m"),
        ("Implement", 0, None, Some(3720), "", "1h02m"),
        ("Implement", 0, Some(1080), None, "18m", ""),
        ("Done", 0, Some(1080), Some(3720), "", "1h02m"),
        ("Implement", 0, None, None, "", ""),
        ("Implement", 0, Some(15120), Some(17460), "4h12m", "4h51m"),
        ("Investigate", 0, Some(1080), Some(3720), "18m", "1h02m"),
    ] {
        let pipeline = std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0]
            .pipeline
            .as_mut()
            .unwrap();
        pipeline.stage = stage.to_owned();
        pipeline.stage_prior_secs = prior;
        pipeline.stage_started_at = stage_secs.map(|s| fixed_now() - Duration::from_secs(s));
        pipeline.started_at = total_secs.map(|s| fixed_now() - Duration::from_secs(s));
        pipeline.done_at = Some(fixed_now());
        let lines = group_lines_at_width(&snapshot, &theme, 0, 54);
        let line = &lines[1];
        let text = line
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>();
        assert!(!text.contains(" / "), "{text}");
        assert!(
            text.contains(&format!(
                "{stage}{}",
                if stage_label.is_empty() {
                    String::new()
                } else {
                    format!(" {stage_label}")
                }
            )),
            "{text}"
        );
        if !stage_label.is_empty() {
            let time = line
                .spans
                .iter()
                .find(|span| span.content == format!(" {stage_label}"))
                .unwrap();
            assert_eq!(time.style, theme.muted());
        } else {
            assert!(!text.contains("18m"), "{text}");
        }
        if !total_label.is_empty() {
            let total = line
                .spans
                .iter()
                .find(|span| span.content == total_label)
                .unwrap();
            assert_eq!(total.style, theme.muted());
            assert!(text.ends_with(&format!("{total_label}🮇")), "{text}");
        } else {
            assert!(
                line.spans
                    .iter()
                    .all(|span| span.content != "18m" && span.content != "1h02m"),
                "{text}"
            );
        }
        assert_eq!(spans_width(&line.spans), 54);
    }
}

#[test]
fn pipeline_duration_shapes_survive_nerd_font_and_no_color() {
    let mut snapshot = pipeline_snapshot();
    let pipeline = std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0]
        .pipeline
        .as_mut()
        .unwrap();
    pipeline.stage_started_at = Some(fixed_now() - Duration::from_secs(15_120));
    pipeline.started_at = Some(fixed_now() - Duration::from_secs(17_460));
    for (modern, no_color, name) in [
        (true, false, "pipeline_nerd_font"),
        (true, true, "pipeline_nerd_font_no_color"),
        (false, true, "pipeline_no_color"),
    ] {
        snapshot.theme.style = modern.then_some(crate::config::ThemeStyle::Modern);
        let theme = Theme::fixed_for_theme(no_color, &snapshot.theme);
        let lines = group_lines_at_width(&snapshot, &theme, 0, 54);
        let text = line_texts(&lines).join("\n");
        assert!(text.contains("Implement 4h12m"), "{text}");
        assert!(text.lines().nth(1).unwrap().ends_with("4h51m🮇"), "{text}");
        assert_snapshot(name, text);
    }
}

#[test]
fn pipeline_line_itself_adds_no_attention_or_animation() {
    let mut snapshot = pipeline_snapshot();
    // Isolate row rendering from the team badge's header/pipeline hand-off.
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].team = None;
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .unread = true;
    std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap()
    .status = AgentStatus::Waiting;
    let cadence = animation_cadence_for_test(&snapshot);
    let unread = lead_unread(&snapshot.worktree_groups).map(|(id, status)| (id.to_owned(), status));
    let with = snapshot_to_screen(&snapshot, 54, 24);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pipeline = None;
    assert_eq!(cadence, animation_cadence_for_test(&snapshot));
    assert_eq!(
        unread,
        lead_unread(&snapshot.worktree_groups).map(|(id, status)| (id.to_owned(), status))
    );
    let without = snapshot_to_screen(&snapshot, 54, 24);
    let without_pipeline = with
        .lines()
        .filter(|line| !line.contains("Implement") && !line.trim().is_empty())
        .collect::<Vec<_>>();
    assert_eq!(
        without_pipeline,
        without
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect::<Vec<_>>()
    );
}

#[test]
fn render_directory_room_root_pod_is_name_only() {
    // A directory room: a git-backed row's resolved worktree keeps the full
    // `⑂` pod header with its git cluster, while the room's own pod renders
    // name-only — no fork glyph, no git story — and still anchors its rows.
    let mut claude = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/srv/agents/query-engine"),
        Some("main"),
        Some("db migrate"),
    );
    let stamped = pane("%1", "claude", "/srv/agents/query-engine");
    claude.pane = Some(stamped.clone());
    let shell = pane("%2", "zsh", "/srv/agents");
    let mut snapshot = snapshot_with(vec![claude])
        .with_root_class(crate::workspace::RootClass::Directory)
        .with_project_root(Some("/srv/agents".into()))
        .with_live_panes(vec![stamped, shell], None);
    let child = std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .find(|group| group.kind == crate::store::snapshot::SidebarWorktreeKind::Worktree)
        .expect("the git-backed worktree pod");
    child.diff_added = Some(12);
    child.diff_removed = Some(3);
    child.commits_ahead = Some(2);

    let rendered = snapshot_to_screen(&snapshot, 44, 20);

    assert!(
        rendered.contains("⑂ query-engine · main"),
        "the git-backed row keeps the fork-glyph pod header:\n{rendered}"
    );
    assert!(
        rendered.lines().any(|line| line.starts_with("▎root ┄")) && !rendered.contains("⑂ agents"),
        "the room's own pod is name-only:\n{rendered}"
    );
    assert_snapshot("directory_room_root_pod", rendered);
}

#[test]
fn render_named_channel_header_uses_hash_glyph_and_bare_label() {
    let mut design = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/main"),
        Some("main"),
        Some("design API"),
    );
    crate::testkit::set_lane(&mut design, "design");
    let mut snapshot = snapshot_with(vec![design]);
    // A channel group with no checkout of its own.
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].place = None;
    let rendered = snapshot_to_screen(&snapshot, 36, 18);

    assert!(
        rendered.contains("# design"),
        "channel header uses the hash glyph and bare label:\n{rendered}"
    );
    assert!(
        !rendered.contains("##design"),
        "channel label must not include its address sigil twice:\n{rendered}"
    );
}

#[test]
fn render_active_team_header_tolerates_strays_and_yields_to_git_facts() {
    let mut planner = agent(
        "planner",
        "claude",
        AgentStatus::Running,
        Some("/repo/worktrees/feature-migration"),
        Some("feature-migration"),
        Some("design"),
    );
    planner.team = Some("forge".to_owned());
    planner.role = Some("planner".to_owned());
    let stray = agent(
        "stray",
        "codex",
        AgentStatus::Idle,
        Some("/repo/worktrees/feature-migration"),
        Some("feature-migration"),
        None,
    );
    let mut snapshot = snapshot_with(vec![planner, stray]);
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    assert_eq!(group.team.as_deref(), Some("forge"));
    assert_eq!(
        serde_json::to_value(&*group).unwrap()["team"],
        "forge",
        "the projection carries team identity into snapshot JSON"
    );
    group.diff_added = Some(12);
    group.diff_removed = Some(3);
    group.commits_ahead = Some(2);
    group.trunk = Some("main".to_owned());
    group.trunk_sync = Some(crate::store::snapshot::WorktreeTrunkSync::Diverged);

    let theme = Theme::fixed(false);
    let header = &group_lines_at_width(&snapshot, &theme, 0, 48)[0];
    let team = header
        .spans
        .iter()
        .find(|span| span.content.as_ref() == " · forge")
        .expect("active team label");
    assert_eq!(
        team.style,
        theme.styled(Component::TeamLabel, Modifier::empty())
    );

    let narrow = group_lines_at_width(&snapshot, &theme, 0, 32)[0]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert!(
        narrow.contains('…'),
        "team label clips with the name: {narrow}"
    );
    assert!(
        narrow.contains("⑂ main"),
        "git verdict stays pinned: {narrow}"
    );
    // An in-place team's lane is named after the team, so its header names it once.
    let wide_badges = |snapshot: &SidebarSnapshot, team: &str| {
        group_lines_at_width(snapshot, &theme, 0, 120)[0]
            .spans
            .iter()
            .filter(|span| span.content.as_ref() == format!(" · {team}"))
            .count()
    };
    assert_eq!(
        wide_badges(&snapshot, "forge"),
        1,
        "a wide header shows the team"
    );
    for (lane, team) in [("forge", "forge"), ("ops-v2", "ops v2")] {
        let mut in_place = snapshot.clone();
        let group = &mut std::sync::Arc::make_mut(&mut in_place.worktree_groups)[0];
        group.label = lane.to_owned();
        group.team = Some(team.to_owned());
        assert_eq!(
            wide_badges(&in_place, team),
            0,
            "lane {lane} names team {team} once"
        );
    }
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pipeline =
        pipeline_snapshot().worktree_groups[0].pipeline.clone();
    assert!(
        group_lines_at_width(&snapshot, &theme, 0, 48)[0]
            .spans
            .iter()
            .all(|span| !span.content.contains("forge"))
    );
}

fn named_team_snapshot() -> SidebarSnapshot {
    let mut planner = agent(
        "planner",
        "claude",
        AgentStatus::Running,
        Some("/repo/worktrees/team-expand"),
        Some("team-expand"),
        Some("plan"),
    );
    planner.team = Some("forge".to_owned());
    planner.role = Some("planner".to_owned());
    let mut coder = agent(
        "coder",
        "codex",
        AgentStatus::Idle,
        Some("/repo/worktrees/team-expand"),
        Some("team-expand"),
        Some("implement"),
    );
    coder.team = Some("forge".to_owned());
    coder.role = Some("coder".to_owned());
    coder.prompt = Some("implement".to_owned());
    let mut stray = agent(
        "stray",
        "claude",
        AgentStatus::Success,
        Some("/repo/worktrees/team-expand"),
        Some("team-expand"),
        Some("observe"),
    );
    stray.team = Some("forge".to_owned());
    stray.role = Some("stray".to_owned());
    stray.idle_stop = Some(crate::agents::PendingIdleStop {
        stop: crate::agents::IdleStop {
            after_secs: 180,
            requested_at: fixed_now(),
            requested_by: None,
        },
        due_at: None,
    });

    let mut plan_child = agent(
        "plan-child",
        "claude",
        AgentStatus::Running,
        None,
        None,
        Some("research"),
    );
    plan_child.parent_agent_id = Some("planner".into());
    plan_child.subagent_description = Some("map the renderer".to_owned());
    let mut code_child = agent(
        "code-child",
        "codex",
        AgentStatus::Success,
        None,
        None,
        Some("tests"),
    );
    code_child.parent_agent_id = Some("coder".into());
    code_child.subagent_description = Some("pin the frame".to_owned());
    let mut stray_child = agent(
        "stray-child",
        "claude",
        AgentStatus::Success,
        None,
        None,
        Some("audit"),
    );
    stray_child.parent_agent_id = Some("stray".into());
    stray_child.subagent_description = Some("stay collapsed".to_owned());

    snapshot_with(vec![
        planner,
        coder,
        stray,
        plan_child,
        code_child,
        stray_child,
    ])
}

#[test]
fn selecting_named_team_member_keeps_teammates_resting() {
    let snapshot = named_team_snapshot();
    let selected_index = snapshot.worktree_groups[0]
        .rows
        .iter()
        .position(|row| row.id == "planner")
        .expect("planner row");
    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState {
            selected_index: Some(selected_index),
            ..Default::default()
        },
        &UiState::default(),
        54,
        32,
    );

    assert!(
        rendered.contains("map the renderer"),
        "the selected card lists its entries:\n{rendered}"
    );
    assert!(
        !rendered.contains("pin the frame"),
        "an unselected teammate keeps its entries hidden:\n{rendered}"
    );
    assert!(
        !rendered.contains("stay collapsed"),
        "an unselected done teammate keeps its resting shape:\n{rendered}"
    );
    assert!(
        rendered
            .lines()
            .find(|line| line.contains("planner"))
            .is_some_and(|line| line.starts_with('▌')),
        "the selected teammate keeps the selected gutter:\n{rendered}"
    );
    assert!(
        rendered
            .lines()
            .find(|line| line.contains("coder"))
            .is_some_and(|line| line.starts_with('▎')),
        "the resting teammate keeps the lane gutter:\n{rendered}"
    );
    assert_eq!(
        rendered.matches('▤').count(),
        1,
        "teammates do not gain stats: {rendered}"
    );
    assert_eq!(
        rendered.matches("subagents (1)").count(),
        3,
        "every card with a current-round child counts it: {rendered}"
    );
    assert!(
        rendered.contains("  ⧉ subagents (1) · ⧖ waits (1)") && !rendered.contains("after 3m idle"),
        "the unselected done card counts its current round and waits and keeps their entries hidden: {rendered}"
    );
    assert_snapshot("named_team_selection_keeps_teammates_resting", rendered);
    assert_named_teammates_keep_resting_shape(false);
}

#[test]
fn held_named_team_selection_keeps_teammates_resting() {
    assert_named_teammates_keep_resting_shape(true);
}

fn assert_named_teammates_keep_resting_shape(held: bool) {
    let theme = Theme::fixed(false);
    for density in [
        crate::config::CardDensityMode::Auto,
        crate::config::CardDensityMode::Compact,
        crate::config::CardDensityMode::Expanded,
    ] {
        for stale in [false, true] {
            let mut snapshot = named_team_snapshot();
            snapshot.theme.display.card_density = density;
            if stale {
                for row in snapshot.rows_mut() {
                    row.unread = false;
                    row.last_activity = fixed_now() - Duration::from_secs(172800);
                }
            }
            let outside = snapshot_with(vec![agent(
                "outside",
                "claude",
                AgentStatus::Running,
                Some("/repo/outside"),
                Some("outside"),
                Some("another task"),
            )]);
            std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
                .push(outside.worktree_groups[0].clone());
            let mut baseline = ViewState::default();
            let pane_baseline = UiState::default();
            baseline.selected_index = baseline.visible_roster(&snapshot).ordinal_of_id("outside");
            let roster = baseline.visible_roster(&snapshot);
            let planner = roster.ordinal_of_id("planner").unwrap();
            let mut ui = baseline.clone();
            let pane_ui = pane_baseline.clone();
            if held {
                ui.drawn_selection = Some("planner".into());
                ui.freeze = Some(LayoutFreeze {
                    frozen: Default::default(),
                    armed_ms: fixed_now().as_millisecond(),
                });
            } else {
                ui.selected_index = Some(planner);
            }
            let resting = super::super::compose_lines(
                &snapshot,
                None,
                &baseline,
                &pane_baseline,
                &theme,
                54,
                80,
            );
            let selected =
                super::super::compose_lines(&snapshot, None, &ui, &pane_ui, &theme, 54, 80);
            let card = |frame: &super::super::compose::ComposedFrame, id: &str| {
                let ordinal = roster.ordinal_of_id(id).unwrap();
                frame
                    .lines
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| frame.interactions.row_at_line(*index) == Some(ordinal))
                    .map(|(_, line)| {
                        line.spans[1..line.spans.len() - 1]
                            .iter()
                            .map(|span| span.content.as_ref())
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
            };
            for id in ["coder", "stray"] {
                assert_eq!(
                    card(&selected, id),
                    card(&resting, id),
                    "{id}: {density:?}, stale={stale}, held={held}"
                );
            }
            assert!(
                card(&selected, "planner")
                    .iter()
                    .any(|line| line.contains("map the renderer")),
                "the live or held card keeps its own entries"
            );
        }
    }
}

#[test]
fn selecting_inline_cohort_member_expands_only_that_card() {
    let mut first = agent(
        "first",
        "claude",
        AgentStatus::Running,
        Some("/repo/worktrees/inline"),
        Some("inline"),
        Some("first"),
    );
    first.launch_group = Some("inline-1".to_owned());
    let mut second = agent(
        "second",
        "codex",
        AgentStatus::Running,
        Some("/repo/worktrees/inline"),
        Some("inline"),
        Some("second"),
    );
    second.launch_group = Some("inline-1".to_owned());
    let mut first_child = agent(
        "first-child",
        "claude",
        AgentStatus::Running,
        None,
        None,
        Some("first child"),
    );
    first_child.parent_agent_id = Some("first".into());
    first_child.subagent_description = Some("selected child".to_owned());
    let mut second_child = agent(
        "second-child",
        "codex",
        AgentStatus::Running,
        None,
        None,
        Some("second child"),
    );
    second_child.parent_agent_id = Some("second".into());
    second_child.subagent_description = Some("collapsed child".to_owned());

    let snapshot = snapshot_with(vec![first, second, first_child, second_child]);
    let selected_index = snapshot.worktree_groups[0]
        .rows
        .iter()
        .position(|row| row.id == "first")
        .expect("first row");
    let rendered = snapshot_to_screen_with_alert_and_ui(
        &snapshot,
        None,
        &ViewState {
            selected_index: Some(selected_index),
            ..Default::default()
        },
        &UiState::default(),
        54,
        24,
    );

    assert!(rendered.contains("selected child"), "{rendered}");
    assert!(
        !rendered.contains("collapsed child"),
        "unnamed launch cohorts retain single-card expansion:\n{rendered}"
    );
}

#[test]
fn render_colliding_group_qualifiers_are_muted_and_ellipsize_with_the_label() {
    let mut snapshot = snapshot_with(vec![
        agent(
            "claude-1",
            "claude",
            AgentStatus::Running,
            Some("/workspace/rimz"),
            Some("main"),
            Some("design API"),
        ),
        agent(
            "codex-1",
            "codex",
            AgentStatus::Idle,
            Some("/home/me/.agents"),
            Some("main"),
            None,
        ),
    ]);
    for group in std::sync::Arc::make_mut(&mut snapshot.worktree_groups) {
        group.label = "main".to_owned();
        group.branch = None;
        group.label_qualifier = group.key.rsplit('/').next().map(ToOwned::to_owned);
    }

    let theme = Theme::fixed(false);
    let expected_suffix = format!(
        " · {}",
        snapshot.worktree_groups[0]
            .label_qualifier
            .as_deref()
            .expect("first group qualifier")
    );
    let header = &group_lines(&snapshot, &theme, 0)[0];
    let qualifier = header
        .spans
        .iter()
        .find(|span| span.content.as_ref() == expected_suffix)
        .expect("repo qualifier span");
    assert_eq!(
        qualifier.style,
        theme.styled(Component::WorktreeQualifier, Modifier::empty())
    );

    let rendered = snapshot_to_screen(&snapshot, 44, 30);
    assert!(
        rendered.contains("· rimz") && rendered.contains("· .agents"),
        "both colliding headers carry checkout context:\n{rendered}"
    );
    assert_snapshot("colliding_group_qualifiers", rendered);

    let narrow = snapshot_to_screen(&snapshot, 18, 30);
    assert!(
        narrow.contains('…'),
        "qualifiers ellipsize with their labels:\n{narrow}"
    );
    assert_snapshot("colliding_group_qualifiers_narrow", narrow);
}

#[test]
fn render_worktree_channel_leads_with_merge_glyph() {
    let mut design = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/worktrees/codex-resets"),
        Some("codex-resets"),
        Some("reset flow"),
    );
    crate::testkit::set_lane(&mut design, "codex-resets");
    let mut snapshot = snapshot_with(vec![design]);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].place =
        Some(crate::store::snapshot::SidebarPlace {
            path: "/repo/worktrees/codex-resets".into(),
            foreign: false,
        });
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk = Some("main".to_owned());
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk_sync =
        Some(crate::store::snapshot::WorktreeTrunkSync::Pristine);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state =
        Some(crate::store::snapshot::WorktreePrState::Merged);

    let rendered = snapshot_to_screen(&snapshot, 44, 14);

    assert!(rendered.contains("↩ codex-resets"), "header:\n{rendered}");
    assert!(rendered.contains("✓ main"), "header:\n{rendered}");
    assert!(
        !rendered.contains("≡ main"),
        "merged PR outranks pristine equal marker:\n{rendered}"
    );
}

#[test]
fn render_worktree_channel_uses_fork_glyph_before_git_facts() {
    let mut design = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/worktrees/codex-resets"),
        Some("codex-resets"),
        Some("reset flow"),
    );
    crate::testkit::set_lane(&mut design, "codex-resets");
    let mut snapshot = snapshot_with(vec![design]);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].place =
        Some(crate::store::snapshot::SidebarPlace {
            path: "/repo/worktrees/codex-resets".into(),
            foreign: false,
        });

    let rendered = snapshot_to_screen(&snapshot, 44, 14);

    assert!(
        rendered.contains("⑂ codex-resets"),
        "worktree-backed channel keeps fork identity before git facts:\n{rendered}"
    );
    assert!(
        !rendered.contains("# codex-resets"),
        "worktree-backed channel must not flash as a plain lane:\n{rendered}"
    );
}

#[test]
fn render_worktree_channel_carries_pr_badge() {
    let mut design = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/worktrees/codex-resets"),
        Some("codex-resets"),
        Some("reset flow"),
    );
    crate::testkit::set_lane(&mut design, "codex-resets");
    let mut snapshot = snapshot_with(vec![design]);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].place =
        Some(crate::store::snapshot::SidebarPlace {
            path: "/repo/worktrees/codex-resets".into(),
            foreign: false,
        });
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_number = Some(91);

    let rendered = snapshot_to_screen(&snapshot, 44, 14);

    assert!(
        rendered.contains("⑂ codex-resets #91"),
        "worktree-backed channel names its linked PR:\n{rendered}"
    );
}

#[test]
fn render_worktree_channel_leads_with_fork_glyph() {
    let mut design = agent(
        "claude-1",
        "claude",
        AgentStatus::Running,
        Some("/repo/worktrees/codex-resets"),
        Some("codex-resets"),
        Some("reset flow"),
    );
    crate::testkit::set_lane(&mut design, "codex-resets");
    let mut snapshot = snapshot_with(vec![design]);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].place =
        Some(crate::store::snapshot::SidebarPlace {
            path: "/repo/worktrees/codex-resets".into(),
            foreign: false,
        });
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk = Some("main".to_owned());
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk_sync =
        Some(crate::store::snapshot::WorktreeTrunkSync::Diverged);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state = None;

    let rendered = snapshot_to_screen(&snapshot, 44, 14);

    assert!(
        rendered.contains("⑂ codex-resets"),
        "diverged worktree channel keeps fork identity:\n{rendered}"
    );
    assert!(rendered.contains("⑂ main"), "header:\n{rendered}");
}

fn pristine_worktree_with_pr_state(
    pr_state: Option<crate::store::snapshot::WorktreePrState>,
) -> SidebarSnapshot {
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Idle,
        Some("/home/me/query-engine-wt/feature-migration"),
        Some("feature-migration"),
        None,
    );
    codex.last_activity = fixed_now() - Duration::from_secs(30);
    let mut snapshot = snapshot_with(vec![codex]);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].diff_added = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].diff_removed = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].commits_ahead = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].commits_behind = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk = Some("main".to_owned());
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].clean = Some(true);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].landed = Some(true);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk_sync =
        Some(crate::store::snapshot::WorktreeTrunkSync::Pristine);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state = pr_state;
    snapshot
}

#[test]
fn render_pr_badge_keeps_identity_style_across_states() {
    let theme = Theme::fixed(false);
    for pr_state in [
        None,
        Some(crate::store::snapshot::WorktreePrState::Open),
        Some(crate::store::snapshot::WorktreePrState::Merged),
        Some(crate::store::snapshot::WorktreePrState::Closed),
    ] {
        let mut snapshot = pristine_worktree_with_pr_state(pr_state);
        std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_number = Some(91);
        let lines = group_lines(&snapshot, &theme, 0);
        let header = &lines[0];
        let name = header
            .spans
            .iter()
            .find(|span| span.content.contains("feature-migration"))
            .expect("worktree name span");
        let badge = header
            .spans
            .iter()
            .find(|span| span.content.as_ref() == " #91")
            .expect("PR badge span");

        assert!(name.style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(
            badge.style,
            theme.styled(Component::WorktreePrBadge, Modifier::empty())
        );
        assert!(!badge.style.add_modifier.contains(Modifier::BOLD));
    }
}

#[test]
fn render_pr_stack_links_and_width_fallback() {
    let theme = Theme::fixed(false);
    let mut snapshot =
        pristine_worktree_with_pr_state(Some(crate::store::snapshot::WorktreePrState::Open));
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.pr_number = Some(530);
    group.pr_url = Some("https://github.com/org/repo/pull/530".to_owned());
    group.ci = Some(crate::store::snapshot::WorktreeCi::Passing);
    group.pr_stack.below.push(crate::store::snapshot::StackPr {
        number: 522,
        url: Some("https://github.com/org/repo/pull/522".to_owned()),
    });
    let plain = {
        let mut plain = snapshot.clone();
        std::sync::Arc::make_mut(&mut plain.worktree_groups)[0].pr_stack = Default::default();
        plain
    };
    // Gutter + full label + CI + badge + gap + right cluster + edge.
    for width in [39, 40, 41] {
        let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))[0].clone();
        if width <= 40 {
            assert_eq!(
                text,
                line_texts(&group_lines_at_width(&plain, &theme, 0, width))[0]
            );
        } else {
            assert!(text.contains("⑂ feature-migration ✓ #522→#530"), "{text}");
        }
    }
    for fork in [false, true] {
        if fork {
            std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0]
                .pr_stack
                .above
                .push(
                    [540, 541]
                        .map(|number| crate::store::snapshot::StackPr {
                            number,
                            url: Some(format!("https://github.com/org/repo/pull/{number}")),
                        })
                        .into(),
                );
        }
        let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, 72))[0].clone();
        assert!(
            text.contains(if fork {
                "#522→#530→#540,#541"
            } else {
                "#522→#530"
            }),
            "{text}"
        );
        let numbers = if fork {
            vec![522, 530, 540, 541]
        } else {
            vec![522, 530]
        };
        let links = group_hyperlinks_at_width(&snapshot, &theme, 0, 72);
        let expected: Vec<_> = numbers
            .into_iter()
            .map(|number| {
                let badge = format!("#{number}");
                let offset = text.find(&badge).unwrap();
                let start = text_width(&text[..offset]) as u16;
                (
                    0,
                    start..start + badge.len() as u16,
                    format!("https://github.com/org/repo/pull/{number}"),
                )
            })
            .collect();
        assert_eq!(links, expected);
    }
    assert_snapshot("pr_stack_fork", snapshot_to_screen(&snapshot, 72, 14));
}

#[test]
fn render_open_and_merged_pr_badges_carry_ci_glyph_and_tone() {
    let theme = Theme::fixed(false);
    let mut snapshot =
        pristine_worktree_with_pr_state(Some(crate::store::snapshot::WorktreePrState::Open));
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_number = Some(91);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].ci =
        Some(crate::store::snapshot::WorktreeCi::Failing);

    for state in [
        crate::store::snapshot::WorktreePrState::Open,
        crate::store::snapshot::WorktreePrState::Merged,
    ] {
        std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state = Some(state);
        let lines = group_lines(&snapshot, &theme, 0);
        let ci = lines[0]
            .spans
            .iter()
            .find(|span| span.content.as_ref() == " ✕")
            .expect("PR CI span");
        assert_eq!(
            ci.style,
            theme.styled(Component::WorktreeCiFailing, Modifier::empty())
        );
    }
}

#[test]
fn render_merge_queue_marker_replaces_the_open_pr_glyph() {
    use crate::store::snapshot::{WorktreePrQueue, WorktreePrState, WorktreeTrunkSync};
    let mut snapshot = pristine_worktree_with_pr_state(Some(WorktreePrState::Open));
    for (set, glyph) in [("unicode", "⇉"), ("nerd_font", "\u{f4db}")] {
        snapshot.theme.glyphs.set = Some(set.to_owned());
        let theme = Theme::fixed_for_theme(false, &snapshot.theme);
        let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
        group.trunk_sync = Some(WorktreeTrunkSync::Pristine);
        group.pr_state = Some(WorktreePrState::Open);
        for (queue, component) in [
            (WorktreePrQueue::Queued, Component::WorktreePrOpen),
            (WorktreePrQueue::Dequeued, Component::WorktreeCiFailing),
        ] {
            std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_queue = Some(queue);
            let lines = group_lines(&snapshot, &theme, 0);
            let marker = lines[0]
                .spans
                .iter()
                .find(|span| span.content.as_ref() == format!("{glyph} main"))
                .unwrap_or_else(|| panic!("{set} {queue:?} marker: {:?}", lines[0]));
            assert_eq!(marker.style, theme.styled(component, Modifier::empty()));
        }

        let header = |snapshot: &SidebarSnapshot| {
            let lines = group_lines(snapshot, &theme, 0);
            lines[0]
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        };
        for state in [WorktreePrState::Merged, WorktreePrState::Closed] {
            std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state = Some(state);
            assert!(!header(&snapshot).contains(glyph), "{set} {state:?}");
        }
        std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state =
            Some(WorktreePrState::Open);
        std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk_sync =
            Some(WorktreeTrunkSync::Reconciling);
        let reconciling = header(&snapshot);
        assert!(!reconciling.contains(glyph), "{set}: {reconciling}");
        assert!(
            reconciling.contains(theme.glyph(GlyphRole::WorktreeReconciling)),
            "{set}: {reconciling}"
        );
    }
}

#[test]
fn render_conflict_marker_ranks_below_dequeued_and_reconciling() {
    use crate::store::snapshot::{WorktreePrQueue::*, WorktreePrState, WorktreeTrunkSync::*};
    let mut snapshot = pristine_worktree_with_pr_state(Some(WorktreePrState::Open));
    let mut readings = Vec::new();
    let mut expected = Vec::new();
    for (set, conflict) in [("unicode", "↯"), ("nerd_font", "\u{ec6e}")] {
        snapshot.theme.glyphs.set = Some(set.to_owned());
        let theme = Theme::fixed_for_theme(false, &snapshot.theme);
        for (queue, sync, role, component) in [
            (
                None,
                Pristine,
                GlyphRole::WorktreePrConflict,
                Component::WorktreePrConflict,
            ),
            (
                Some(Dequeued),
                Pristine,
                GlyphRole::WorktreePrQueue,
                Component::WorktreeCiFailing,
            ),
            (
                Some(Queued),
                Pristine,
                GlyphRole::WorktreePrConflict,
                Component::WorktreePrConflict,
            ),
            (
                Some(Queued),
                Reconciling,
                GlyphRole::WorktreeReconciling,
                Component::WorktreeReconciling,
            ),
        ] {
            let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
            group.pr_conflicting = true;
            group.pr_queue = queue;
            group.trunk_sync = Some(sync);
            group.ci = None;
            let lines = group_lines(&snapshot, &theme, 0);
            let marker = lines[0]
                .spans
                .iter()
                .find(|span| span.content.ends_with(" main"));
            let ci = [
                GlyphRole::WorktreeCiPassing,
                GlyphRole::WorktreeCiFailing,
                GlyphRole::WorktreeCiPending,
            ];
            let has_ci = lines[0].spans.iter().any(|span| {
                ci.iter()
                    .any(|role| span.content.as_ref() == format!(" {}", theme.glyph(*role)))
            });
            readings.push((
                set,
                marker.map(|span| (span.content.to_string(), span.style)),
                has_ci,
            ));
            let glyph = if role == GlyphRole::WorktreePrConflict {
                conflict
            } else {
                theme.glyph(role)
            };
            expected.push((
                set,
                Some((
                    format!("{glyph} main"),
                    theme.styled(component, Modifier::empty()),
                )),
                false,
            ));
        }
    }
    assert_eq!(readings, expected);
}

#[test]
fn render_branch_ci_without_a_pr_badge() {
    let theme = Theme::fixed(false);
    let mut snapshot = pristine_worktree_with_pr_state(None);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].ci =
        Some(crate::store::snapshot::WorktreeCi::Passing);

    let lines = group_lines(&snapshot, &theme, 0);
    let header = &lines[0];
    let ci = header
        .spans
        .iter()
        .find(|span| span.content.as_ref() == " ✓")
        .expect("branch CI span");

    assert_eq!(
        ci.style,
        theme.styled(Component::WorktreeCiPassing, Modifier::empty())
    );
    assert!(
        header.spans.iter().all(|span| !span.content.contains('#')),
        "a branch verdict carries no invented PR badge"
    );
}

#[test]
fn render_pr_badge_leads_with_ci_glyph() {
    let mut snapshot =
        pristine_worktree_with_pr_state(Some(crate::store::snapshot::WorktreePrState::Open));
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_number = Some(888);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].ci =
        Some(crate::store::snapshot::WorktreeCi::Passing);

    let rendered = snapshot_to_screen(&snapshot, 44, 14);

    assert!(
        rendered.contains("✓ #888"),
        "CI leads the PR badge:\n{rendered}"
    );
    assert!(
        !rendered.contains("#888 ✓"),
        "PR number no longer leads CI:\n{rendered}"
    );
}

#[test]
fn render_pr_badge_is_a_diff_safe_sanitized_hyperlink() {
    let mut linked =
        pristine_worktree_with_pr_state(Some(crate::store::snapshot::WorktreePrState::Open));
    std::sync::Arc::make_mut(&mut linked.worktree_groups)[0].pr_number = Some(91);
    std::sync::Arc::make_mut(&mut linked.worktree_groups)[0].ci =
        Some(crate::store::snapshot::WorktreeCi::Passing);
    let unsafe_url = "https://github.com/org/repo/pull/91\x1b]8;;https://evil.test\u{7}";
    std::sync::Arc::make_mut(&mut linked.worktree_groups)[0].pr_url = Some(unsafe_url.to_owned());
    let mut plain = linked.clone();
    std::sync::Arc::make_mut(&mut plain.worktree_groups)[0].pr_url = None;

    assert_eq!(
        snapshot_to_screen(&linked, 44, 14),
        snapshot_to_screen(&plain, 44, 14),
        "OSC 8 metadata leaves the badge layout unchanged"
    );

    let bytes = snapshot_to_bytes_with_alert_and_ui(
        &linked,
        None,
        &selected_ui(),
        &UiState::default(),
        44,
        14,
    );
    let raw = String::from_utf8_lossy(&bytes);
    let url = crate::osc::osc_text(unsafe_url);
    let open_hash = format!("\x1b]8;;{url}\x1b\\#");
    assert!(
        raw.contains(&open_hash),
        "raw render has no linked #: {raw:?}"
    );
    assert!(
        raw.contains("\x1b]8;;\x1b\\"),
        "raw render has no OSC 8 close: {raw:?}"
    );
    assert!(
        !raw.contains("\x1b]8;;https://evil.test"),
        "control bytes cannot inject a second hyperlink: {raw:?}"
    );
    assert!(
        !raw.contains(&format!("\x1b]8;;{url}\x1b\\✓")),
        "the adjacent CI glyph stays outside the PR link"
    );
    assert!(
        !raw.contains(&format!("\x1b]8;;{url}\x1b\\ ")),
        "the badge's leading space stays outside the PR link"
    );
}

#[test]
fn pr_badge_link_lands_on_its_painted_cells_below_an_overflowing_cockpit_line() {
    let mut snapshot =
        pristine_worktree_with_pr_state(Some(crate::store::snapshot::WorktreePrState::Open));
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.pr_number = Some(91);
    group.pr_url = Some("https://github.com/org/repo/pull/91".to_owned());
    // A tripped cap's label is wider than the pane, so the spend line overflows it.
    snapshot.fleet_day_spend_usd = Some(123_456_789_012.34);
    snapshot.fleet_day_spend_epoch_secs = Some(20);
    snapshot.fleet_budget = Some(crate::store::snapshot::DailyBudgetView {
        cap_usd: 999_999_999_999.99,
        spend_usd: 123_456_789_012.34,
        parked: true,
    });
    let mut view = selected_ui();
    let mut ui = fixed_theme_ui(&snapshot, &UiState::default());
    let mut terminal = Terminal::new(TestBackend::new(44, 14)).unwrap();
    draw_to_terminal(&mut terminal, &snapshot, None, &mut view, &mut ui).unwrap();
    let buffer = terminal.backend().buffer();
    let rows = ui
        .frame_rows(buffer)
        .map(|row| row.plain_text())
        .collect::<Vec<_>>();
    assert!(rows.iter().any(|row| row.contains("of $")), "{rows:#?}");
    let (lines, columns, url) = ui.interactions.hyperlinks().next().expect("a PR link");
    let row = u16::try_from(lines.start).unwrap();
    let cells = columns
        .clone()
        .map(|column| buffer[(column, row)].symbol().to_owned())
        .collect::<Vec<_>>();
    let text = cells
        .iter()
        .map(|cell| anstream::adapter::strip_str(cell).to_string())
        .collect::<String>();
    assert_eq!(
        text,
        "#91",
        "row {row} {:?}\n{rows:#?}",
        rows[usize::from(row)]
    );
    let open = format!("\x1b]8;;{url}\x1b\\");
    assert!(
        cells.iter().all(|cell| cell.starts_with(&open)),
        "{cells:?}"
    );
}

#[test]
fn inactive_worktree_age_is_always_plain_and_muted_even_under_five_minutes() {
    let mut card = agent(
        "worker",
        "claude",
        AgentStatus::Success,
        Some("/repo/main"),
        Some("main"),
        Some("finished work"),
    );
    card.last_activity = fixed_now();
    let mut snapshot = snapshot_with(vec![card]);
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.inactive = Some(crate::store::snapshot::SidebarInactive::Landed);
    group.cohort_effort = None;
    for style in [None, Some(crate::config::ThemeStyle::Modern)] {
        snapshot.theme.style = style;
        let theme = Theme::fixed_for_theme(false, &snapshot.theme);
        for (seconds, age) in [(0, "0s"), (30, "30s"), (120, "2m"), (7200, "2h")] {
            std::sync::Arc::make_mut(
                &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
            )[0]
            .last_activity = fixed_now() - Duration::from_secs(seconds);
            let lines = group_lines(&snapshot, &theme, usize::MAX);
            let span = lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content == age);
            assert!(span.is_some(), "{}", line_texts(&lines).join("\n"));
            assert_eq!(span.unwrap().style, theme.muted());
        }
    }
}

#[test]
fn inactive_worktree_age_ignores_newer_member_cache_requests() {
    let members = [1200, 2400].map(|seconds| {
        let mut member = agent(
            &format!("worker-{seconds}"),
            "claude",
            AgentStatus::Success,
            Some("/repo/main"),
            Some("main"),
            Some("finished work"),
        );
        member.last_activity = fixed_now() - Duration::from_secs(seconds);
        member
    });
    let mut snapshot = snapshot_with(members.into());
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.inactive = Some(crate::store::snapshot::SidebarInactive::Landed);
    group.cohort_effort = None;
    for (row, minutes) in std::sync::Arc::make_mut(&mut group.rows)
        .iter_mut()
        .zip([8, 12])
    {
        row.as_agent_mut().unwrap().cache = Some(CacheClock {
            ceiling_secs: 1800,
            last_request_at: Some(fixed_now() - Duration::from_secs(minutes * 60)),
            warm_until: None,
            rewarm_cost_usd: None,
            recorded: false,
            assumed: false,
        });
    }
    let theme = Theme::fixed(false);
    let lines = group_lines(&snapshot, &theme, usize::MAX);
    assert!(
        lines
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.content == "20m"),
        "{}",
        line_texts(&lines).join("\n")
    );
}

#[test]
fn render_inactive_header_dims_the_label_while_live_header_stays_full_tone() {
    let theme = Theme::fixed(false);
    let mut snapshot =
        pristine_worktree_with_pr_state(Some(crate::store::snapshot::WorktreePrState::Merged));
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].inactive =
        Some(crate::store::snapshot::SidebarInactive::Landed);

    let finished = group_lines(&snapshot, &theme, 0);
    let finished_label = finished[0]
        .spans
        .iter()
        .find(|span| span.content.contains("feature-migration"))
        .expect("inactive worktree label");
    assert_eq!(
        finished_label.style,
        theme.muted().add_modifier(Modifier::BOLD)
    );

    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].inactive = None;
    let live = group_lines(&snapshot, &theme, 0);
    let live_label = live[0]
        .spans
        .iter()
        .find(|span| span.content.contains("feature-migration"))
        .expect("live worktree label");
    assert_eq!(
        live_label.style,
        theme.styled(Component::WorktreeHeader, Modifier::BOLD)
    );
}

#[test]
fn render_pr_badge_drops_before_ci_as_the_name_shortens() {
    let theme = Theme::fixed(false);
    let mut snapshot =
        pristine_worktree_with_pr_state(Some(crate::store::snapshot::WorktreePrState::Open));
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_number = Some(91);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].ci =
        Some(crate::store::snapshot::WorktreeCi::Passing);

    let admitted: Vec<_> = (1..=54)
        .map(|width| {
            let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))[0].clone();
            (text.contains('✓'), text.contains("#91"))
        })
        .collect();
    for (index, &(ci, badge)) in admitted.iter().enumerate() {
        assert!(!badge || ci, "badge without CI at width {}", index + 1);
        if index > 0 {
            let (previous_ci, previous_badge) = admitted[index - 1];
            assert!(!previous_ci || ci, "CI lost at width {}", index + 1);
            assert!(
                !previous_badge || badge,
                "badge lost at width {}",
                index + 1
            );
        }
    }
    let ci_threshold = admitted.iter().position(|&(ci, _)| ci).unwrap() + 1;
    let badge_threshold = admitted.iter().position(|&(_, badge)| badge).unwrap() + 1;
    assert_eq!((ci_threshold, badge_threshold), (12, 16));
    assert_eq!(badge_threshold - ci_threshold, text_width(" #91"));
    for width in [11, 12, 13, 15, 16, 17] {
        assert_eq!(
            admitted[width - 1],
            (width >= 12, width >= 16),
            "width {width}"
        );
    }
    let threshold = group_lines_at_width(&snapshot, &theme, 0, 16);
    let band = group_lines_at_width(&snapshot, &theme, 0, 15);
    assert_eq!(text_width(&threshold[0].spans[1].content), 1);
    assert_eq!(text_width(&band[0].spans[1].content), 4);
}

#[test]
fn render_pr_badge_link_and_header_fill_follow_admission() {
    let theme = Theme::fixed(false);
    let mut snapshot =
        pristine_worktree_with_pr_state(Some(crate::store::snapshot::WorktreePrState::Open));
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_number = Some(91);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].ci =
        Some(crate::store::snapshot::WorktreeCi::Passing);
    let url = "https://github.com/org/repo/pull/91";
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_url = Some(url.to_owned());
    let open = format!("\x1b]8;;{url}\x1b\\");
    for width in 11..=17 {
        for selected in [0, usize::MAX] {
            let lines = group_lines_at_width(&snapshot, &theme, selected, width);
            let header = &lines[0];
            let content = &header.spans[1..header.spans.len() - 1];
            assert_eq!(
                spans_width(content),
                width - 2,
                "width {width}, selected {selected}"
            );
            let text = line_texts(&lines)[0].clone();
            assert!(
                text.contains("⑃ main"),
                "right cluster stays intact: {text:?}"
            );
        }
        // The link range the renderer hands the painter is the decision point
        // for where the link lands: it covers the admitted `#91` exactly and
        // never the CI glyph beside it. Painting it is `paint_hyperlinks`' job,
        // and at these widths a wrapped line above the header offsets its rows,
        // so the bytes are asserted at a realistic width in
        // `render_pr_badge_is_a_diff_safe_sanitized_hyperlink`.
        let links = group_hyperlinks_at_width(&snapshot, &theme, 0, width);
        let bytes = snapshot_to_bytes_with_alert_and_ui(
            &snapshot,
            None,
            &selected_ui(),
            &UiState::default(),
            width as u16,
            14,
        );
        let raw = String::from_utf8_lossy(&bytes);
        if width < 16 {
            assert!(links.is_empty(), "no link at width {width}: {links:?}");
            assert!(!raw.contains(&open), "no link at width {width}: {raw:?}");
            continue;
        }
        let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))[0].clone();
        let hash = text.find('#').expect("admitted badge");
        let start = u16::try_from(text_width(&text[..hash])).unwrap();
        assert_eq!(
            links,
            vec![(
                0,
                start..start + u16::try_from(text_width("#91")).unwrap(),
                url.to_owned()
            )],
            "width {width}"
        );
        assert!(
            text[..hash].ends_with("✓ "),
            "the CI glyph stays outside the link: {text:?}"
        );
        assert!(raw.contains(&open), "admitted badge is linked: {raw:?}");
    }
}

#[test]
fn render_bare_branch_ci_yields_to_the_name_at_extreme_width() {
    let theme = Theme::fixed(false);
    let mut snapshot = pristine_worktree_with_pr_state(None);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].ci =
        Some(crate::store::snapshot::WorktreeCi::Passing);

    for width in [11, 12, 13] {
        let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))[0].clone();
        assert_eq!(text.contains('✓'), width >= 12, "width {width}: {text:?}");
        assert!(text.contains('…'), "the name keeps its slot: {text:?}");
    }
}

#[test]
fn render_bare_pr_number_yields_to_the_name_at_extreme_width() {
    let theme = Theme::fixed(false);
    let mut snapshot =
        pristine_worktree_with_pr_state(Some(crate::store::snapshot::WorktreePrState::Open));
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_number = Some(91);

    for width in [13, 14, 15] {
        let text = line_texts(&group_lines_at_width(&snapshot, &theme, 0, width))[0].clone();
        assert_eq!(text.contains("#91"), width >= 14, "width {width}: {text:?}");
        assert!(text.contains('…'), "the name keeps its slot: {text:?}");
    }
}

#[test]
fn render_worktree_equal_to_trunk() {
    // A worktree that IS the trunk tip — zero ahead, zero behind, zero diff,
    // and a proven-clean working tree — collapses the header's git cluster
    // to `≡ <trunk>`: this checkout is `main`, nothing of its own anywhere.
    let snapshot = pristine_worktree_with_pr_state(None);

    let rendered = snapshot_to_screen(&snapshot, 38, 14);

    assert!(rendered.contains("≡ main"), "header:\n{rendered}");
    assert!(
        rendered.contains("⑂ feature-migration"),
        "PR-less pristine branch keeps branch prefix:\n{rendered}"
    );
    assert!(
        !rendered.contains("+0 -0"),
        "the landed marker replaces the zero diff"
    );
}

#[test]
fn render_pr_merged_pristine_worktree_uses_merge_glyphs() {
    let snapshot =
        pristine_worktree_with_pr_state(Some(crate::store::snapshot::WorktreePrState::Merged));

    let rendered = snapshot_to_screen(&snapshot, 38, 14);

    assert!(
        rendered.contains("↩ feature-migration"),
        "merged PR swaps the left prefix:\n{rendered}"
    );
    assert!(rendered.contains("✓ main"), "header:\n{rendered}");
    assert!(
        !rendered.contains("≡ main"),
        "merged PR outranks pristine equal marker:\n{rendered}"
    );
}

#[test]
fn render_pristine_worktree_pr_state_outranks_equal_marker() {
    let mut snapshot =
        pristine_worktree_with_pr_state(Some(crate::store::snapshot::WorktreePrState::Open));
    let rendered = snapshot_to_screen(&snapshot, 38, 14);
    assert!(rendered.contains("⑃ main"), "header:\n{rendered}");
    assert!(!rendered.contains("≡ main"), "header:\n{rendered}");

    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state =
        Some(crate::store::snapshot::WorktreePrState::Closed);
    let rendered = snapshot_to_screen(&snapshot, 38, 14);
    assert!(rendered.contains("✕ main"), "header:\n{rendered}");
    assert!(!rendered.contains("≡ main"), "header:\n{rendered}");
}

#[test]
fn render_worktree_clear_removable() {
    // A content-landed worktree with a clean status whose trunk has moved on
    // collapses to `✓ <trunk>`: done, safe to remove. Behind picks the marker,
    // never paints a `⇣` of its own.
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Idle,
        Some("/home/me/query-engine-wt/feature-migration"),
        Some("feature-migration"),
        None,
    );
    codex.last_activity = fixed_now() - Duration::from_secs(30);
    let mut snapshot = snapshot_with(vec![codex]);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].diff_added = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].diff_removed = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].commits_ahead = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].commits_behind = Some(5);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk = Some("main".to_owned());
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].clean = Some(true);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].landed = Some(true);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk_sync =
        Some(crate::store::snapshot::WorktreeTrunkSync::Merged);

    let rendered = snapshot_to_screen(&snapshot, 38, 14);

    assert!(rendered.contains("✓ main"), "header:\n{rendered}");
    assert!(
        !rendered.contains("≡"),
        "behind keeps the equal marker off:\n{rendered}"
    );
    assert!(
        !rendered.contains('⇣'),
        "behind stays out of the clear header"
    );
}

#[test]
fn render_merged_worktree_pr_open_or_closed_outranks_merge_marker() {
    let codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Idle,
        Some("/home/me/query-engine-wt/feature-migration"),
        Some("feature-migration"),
        None,
    );
    let mut snapshot = snapshot_with(vec![codex]);
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.trunk = Some("main".to_owned());
    group.clean = Some(true);
    group.landed = Some(true);
    group.trunk_sync = Some(crate::store::snapshot::WorktreeTrunkSync::Merged);
    group.pr_state = Some(crate::store::snapshot::WorktreePrState::Open);

    let rendered = snapshot_to_screen(&snapshot, 38, 14);
    assert!(
        rendered.contains("⑃ main"),
        "open PR outranks local merge:\n{rendered}"
    );
    assert!(
        !rendered.contains("✓ main"),
        "local merge marker is gone:\n{rendered}"
    );

    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state =
        Some(crate::store::snapshot::WorktreePrState::Closed);
    let rendered = snapshot_to_screen(&snapshot, 38, 14);
    assert!(
        rendered.contains("✕ main"),
        "closed PR outranks local merge:\n{rendered}"
    );
    assert!(
        !rendered.contains("✓ main"),
        "local merge marker is gone:\n{rendered}"
    );
}

#[test]
fn render_content_landed_worktree_uses_marker_over_ancestry_delta() {
    // Content, not raw ancestry, drives the landed marker: a clean branch can
    // still be commits ahead of the trunk by ancestry after squash/rebase/merge
    // landings, and the header should call it removable instead of showing the
    // delta cluster.
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Idle,
        Some("/home/me/query-engine-wt/feature-migration"),
        Some("feature-migration"),
        None,
    );
    codex.last_activity = fixed_now() - Duration::from_secs(30);
    let mut snapshot = snapshot_with(vec![codex]);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].diff_added = Some(14);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].diff_removed = Some(3);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].commits_ahead = Some(2);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].commits_behind = Some(5);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk = Some("main".to_owned());
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].clean = Some(true);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].landed = Some(true);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk_sync =
        Some(crate::store::snapshot::WorktreeTrunkSync::Merged);

    let rendered = snapshot_to_screen(&snapshot, 38, 14);

    assert!(rendered.contains("✓ main"), "header:\n{rendered}");
    assert!(
        !rendered.contains('⇡') && !rendered.contains("+14"),
        "the marker replaces ancestry and diff clusters:\n{rendered}"
    );
}

#[test]
fn render_worktree_dirty_tree_keeps_the_cluster() {
    // A dirty tree — here an untracked binary the line count can't see, so
    // every numeric column still reads zero — blocks both landed markers:
    // the header falls back to the plain cluster (`⇣5` is all that's left)
    // rather than calling an unremovable worktree done.
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Idle,
        Some("/home/me/query-engine-wt/feature-migration"),
        Some("feature-migration"),
        None,
    );
    codex.last_activity = fixed_now() - Duration::from_secs(30);
    let mut snapshot = snapshot_with(vec![codex]);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].diff_added = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].diff_removed = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].commits_ahead = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].commits_behind = Some(5);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk = Some("main".to_owned());
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].clean = Some(false);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].landed = Some(true);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk_sync =
        Some(crate::store::snapshot::WorktreeTrunkSync::Diverged);

    let rendered = snapshot_to_screen(&snapshot, 38, 14);

    assert!(
        !rendered.contains("≡") && !rendered.contains("✓ main"),
        "a dirty tree wears no landed marker:\n{rendered}"
    );
    assert!(rendered.contains("⇣5"), "header:\n{rendered}");
}
#[test]
fn render_trunk_worktree_skips_the_landed_marker() {
    // The trunk worktree is trivially "landed on itself," so the landed
    // markers would be noise there: a clean main-branch group with zero
    // stats keeps a bare header, and the markers stay reserved for a
    // removable feature worktree.
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Idle,
        Some("/home/me/query-engine"),
        Some("main"),
        None,
    );
    codex.last_activity = fixed_now() - Duration::from_secs(30);
    let mut snapshot = snapshot_with(vec![codex]);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].diff_added = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].diff_removed = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].commits_ahead = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].commits_behind = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk = Some("main".to_owned());
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].clean = Some(true);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].landed = Some(true);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk_sync = None;

    let rendered = snapshot_to_screen(&snapshot, 38, 14);

    assert!(
        !rendered.contains('≡') && !rendered.contains("✓ main"),
        "no landed marker on the trunk worktree:\n{rendered}"
    );
    assert!(
        rendered.contains("⑂ query-engine · main"),
        "header:\n{rendered}"
    );
}

#[test]
fn render_trunk_worktree_pr_state_keeps_plain_cluster() {
    let mut codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Idle,
        Some("/home/me/query-engine"),
        Some("main"),
        None,
    );
    codex.last_activity = fixed_now() - Duration::from_secs(30);
    let mut snapshot = snapshot_with(vec![codex]);
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.diff_added = Some(3);
    group.diff_removed = Some(1);
    group.commits_ahead = Some(2);
    group.trunk = Some("main".to_owned());
    group.trunk_sync = None;
    group.pr_state = Some(crate::store::snapshot::WorktreePrState::Open);

    let rendered = snapshot_to_screen(&snapshot, 42, 14);

    assert!(rendered.contains("⇡2"), "header:\n{rendered}");
    assert!(rendered.contains("+3 -1"), "header:\n{rendered}");
    assert!(
        !rendered.contains("⑃ main"),
        "trunk worktree keeps the plain cluster:\n{rendered}"
    );
}

#[test]
fn render_merged_worktree_uses_merge_glyph_on_left() {
    let codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Idle,
        Some("/home/me/query-engine-wt/feature-migration"),
        Some("feature-migration"),
        None,
    );
    let mut snapshot = snapshot_with(vec![codex]);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk = Some("main".to_owned());
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk_sync =
        Some(crate::store::snapshot::WorktreeTrunkSync::Merged);

    let rendered = snapshot_to_screen(&snapshot, 38, 14);

    assert!(
        rendered.contains("↩ feature-migration"),
        "header:\n{rendered}"
    );
    assert!(
        !rendered.contains("⑂ feature-migration"),
        "merged header swaps the branch glyph:\n{rendered}"
    );
}

#[test]
fn render_reconciling_worktree_keeps_stats_and_reconciling_marker() {
    let codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Idle,
        Some("/home/me/query-engine-wt/feature-migration"),
        Some("feature-migration"),
        None,
    );
    let mut snapshot = snapshot_with(vec![codex]);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].diff_added = Some(3);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].diff_removed = Some(1);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].commits_ahead = Some(1);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].commits_behind = Some(0);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk = Some("main".to_owned());
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk_sync =
        Some(crate::store::snapshot::WorktreeTrunkSync::Reconciling);

    let rendered = snapshot_to_screen(&snapshot, 48, 14);

    assert!(rendered.contains("⇡1"), "header:\n{rendered}");
    assert!(rendered.contains("+3 -1"), "header:\n{rendered}");
    assert!(rendered.contains("⟳ main"), "header:\n{rendered}");
}

#[test]
fn render_diverged_worktree_uses_pr_state_marker() {
    let codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Idle,
        Some("/home/me/query-engine-wt/feature-migration"),
        Some("feature-migration"),
        None,
    );
    let mut snapshot = snapshot_with(vec![codex]);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk = Some("main".to_owned());
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].trunk_sync =
        Some(crate::store::snapshot::WorktreeTrunkSync::Diverged);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].commits_ahead = Some(2);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state =
        Some(crate::store::snapshot::WorktreePrState::Open);

    let rendered = snapshot_to_screen(&snapshot, 42, 14);
    assert!(rendered.contains("⇡2"), "header:\n{rendered}");
    assert!(rendered.contains("⑃ main"), "header:\n{rendered}");

    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state =
        Some(crate::store::snapshot::WorktreePrState::Closed);
    let rendered = snapshot_to_screen(&snapshot, 42, 14);
    assert!(rendered.contains("✕ main"), "header:\n{rendered}");
}

#[test]
fn render_diverged_merged_pr_drops_spent_stats_but_closed_keeps_them() {
    let codex = agent(
        "codex-1",
        "codex",
        AgentStatus::Idle,
        Some("/home/me/query-engine-wt/feature-migration"),
        Some("feature-migration"),
        None,
    );
    let mut snapshot = snapshot_with(vec![codex]);
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.trunk = Some("main".to_owned());
    group.trunk_sync = Some(crate::store::snapshot::WorktreeTrunkSync::Diverged);
    group.commits_ahead = Some(2);
    group.commits_behind = Some(1);
    group.diff_added = Some(12);
    group.diff_removed = Some(3);
    group.pr_state = Some(crate::store::snapshot::WorktreePrState::Merged);

    let merged = snapshot_to_screen(&snapshot, 48, 14);
    assert!(merged.contains("✓ main"), "header:\n{merged}");
    assert!(
        !merged.contains('⇡') && !merged.contains("+12"),
        "a merged verdict leaves only its marker:\n{merged}"
    );

    std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].pr_state =
        Some(crate::store::snapshot::WorktreePrState::Closed);
    let closed = snapshot_to_screen(&snapshot, 48, 14);
    assert!(closed.contains("✕ main"), "header:\n{closed}");
    assert!(closed.contains("⇡2"), "header:\n{closed}");
    assert!(closed.contains("+12 -3"), "header:\n{closed}");
}
/// The borderless repo header (dashboard L1): the workspace name behind `⌘`
/// on the left, then the project path pinned to the right edge of the same
/// line — no `⌂` glyph, the dim path opposite the name reads as a path.
#[test]
fn repo_header_shows_name_then_path() {
    let mut snapshot = snapshot_with(Vec::new());
    snapshot.project_root = Some(std::path::PathBuf::from("/srv/code/query-engine"));
    let rendered = snapshot_to_screen(&snapshot, 44, 12);
    let first = rendered.lines().next().unwrap_or_default();
    let name_at = first.find("⌘ query-engine").expect("name on line 1");
    let path_at = first
        .find("/srv/code/query-engine")
        .expect("path on line 1");
    assert!(name_at < path_at, "name leads, path pins right: {first:?}");
    assert!(
        !rendered.contains('⌂'),
        "the ⌂ path glyph is gone:\n{rendered}"
    );
}
