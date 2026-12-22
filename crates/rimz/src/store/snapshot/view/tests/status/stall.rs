use super::*;

#[test]
fn wait_and_shell_lifts_are_exempt_from_the_foreground_stall_window() {
    for shell in [false, true] {
        let mut resting = agent("claude", "rest", AgentStatus::Success, 0)
            .worktree("/repo/main")
            .active_ago(default_stall_secs() + 60);
        if shell {
            resting
                .background_shells
                .push(crate::agents::BackgroundShell {
                    id: "gate".into(),
                    command: None,
                    description: None,
                    started_at: ago(3600),
                });
        } else {
            resting.pending_waits.push(crate::agents::PendingWait {
                name: "gate".into(),
                trigger: crate::agents::PendingWaitTrigger::Command {
                    command: "cargo xtask gate".into(),
                    label: None,
                },
                armed_at: Some(ago(3600)),
                class: crate::agents::PendingWaitClass::Working,
            });
        }
        let foreground = agent("claude", "foreground", AgentStatus::Running, 1)
            .worktree("/repo/main")
            .active_ago(default_stall_secs() + 60);
        let snapshot = room_with_agent_panes(vec![resting, foreground]);
        assert_eq!(
            row(&snapshot, "rest").status(),
            Some(AgentStatus::Running),
            "shell={shell}"
        );
        assert_eq!(
            row(&snapshot, "foreground").status(),
            Some(AgentStatus::Failed)
        );
    }
}

#[test]
fn exhausted_default_does_not_pause_a_live_named_login() {
    let default = agent("claude", "default", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(default_stall_secs() + 60);
    let mut work = default.clone();
    work.agent_id = "work".into();
    work.login = Some("work".parse().unwrap());
    work = work.in_pane("%2");
    let snapshot = room(vec![default, work]).with_live_panes_and_provider_capacities(
        vec![
            pane("%1", "claude", "/repo/main"),
            pane("%2", "claude", "/repo/main"),
        ],
        None,
        &provider_capacity(
            "claude",
            vec![RateLimitWindow {
                used_percentage: Some(100),
                duration_mins: Some(300),
                resets_at: Some(epoch() + jiff::SignedDuration::from_secs(3600)),
                ..Default::default()
            }],
        ),
    );
    assert_eq!(
        row(&snapshot, "default").status(),
        Some(AgentStatus::Paused)
    );
    assert_eq!(row(&snapshot, "work").status(), Some(AgentStatus::Failed));
}

#[test]
fn repeated_tool_loop_escalates_and_self_clears() {
    let mut session = agent("claude", "live-claude", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1");
    let repeat = crate::agent_activity::ToolRepeat {
        digest: "digest".to_owned(),
        tool: "Bash".to_owned(),
        count: 20,
        since: ago(20),
    };
    let touch = AgentActivity {
        kind: session.kind.clone(),
        agent_id: session.agent_id.clone(),
        at: epoch(),
        tool_at: None,
        repeat: Some(repeat),
        running_tool: None,
        running_tool_at: None,
    };

    for last_activity in [ago(1), epoch()] {
        session.last_activity = last_activity;
        let looping = room(vec![session.clone()])
            .with_agent_activity(std::slice::from_ref(&touch))
            .with_live_panes(vec![pane("%1", "claude", "/repo/main")], None);
        let row = &looping.worktree_groups[0].rows[0];
        assert_eq!(row.status(), Some(AgentStatus::Failed));
        assert_eq!(row.turn_error_label(), Some("loop: Bash ×20"));
    }

    session.tool_repeat = None;
    let recovered =
        room(vec![session]).with_live_panes(vec![pane("%1", "claude", "/repo/main")], None);
    let row = &recovered.worktree_groups[0].rows[0];
    assert_eq!(row.status(), Some(AgentStatus::Running));
    assert_eq!(row.turn_error_label(), None);
}

#[test]
fn stale_activity_repeat_does_not_override_a_newer_turn_boundary() {
    let session = agent("claude", "live-claude", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(0);
    let stale_touch = AgentActivity {
        kind: session.kind.clone(),
        agent_id: session.agent_id.clone(),
        at: ago(1),
        tool_at: Some(ago(2)),
        repeat: Some(crate::agent_activity::ToolRepeat {
            digest: "stale".to_owned(),
            tool: "Bash".to_owned(),
            count: 20,
            since: ago(21),
        }),
        running_tool: None,
        running_tool_at: None,
    };

    let snapshot = room(vec![session])
        .with_agent_activity(&[stale_touch])
        .with_live_panes(vec![pane("%1", "claude", "/repo/main")], None);
    let row = &snapshot.worktree_groups[0].rows[0];
    assert_eq!(row.status(), Some(AgentStatus::Running));
    assert_eq!(row.turn_error_label(), None);
    assert_eq!(snapshot.agents[0].last_tool_at, Some(ago(2)));
    assert_eq!(snapshot.agents[0].last_activity, epoch());
}

#[test]
fn stalled_running_agent_recovers_when_activity_resumes() {
    // The stall escalation is self-healing: once the agent's next completed
    // tool touches the activity heartbeat, the fold readvances
    // `last_activity`, `is_stalled` goes false, and the row drops back out
    // of attention with no human action.
    let session = agent("claude", "live-claude", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1")
        // Silent past the stall window.
        .active_ago(default_stall_secs() + 60);

    // A fresh heartbeat lands (the agent's next tool completed).
    let touch = AgentActivity {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "live-claude".into(),
        at: epoch(),
        tool_at: None,
        repeat: None,
        running_tool: None,
        running_tool_at: None,
    };
    let snapshot = room(vec![session])
        .with_agent_activity(&[touch])
        .with_live_panes(vec![pane("%1", "claude", "/repo/main")], None);

    let row = &snapshot.worktree_groups[0].rows[0];
    assert_eq!(
        row.status(),
        Some(AgentStatus::Running),
        "a fresh heartbeat readvances last_activity, so the stalled row recovers"
    );
}

#[test]
fn configured_stall_window_controls_running_attention_escalation() {
    let project = |age_secs| {
        let session = agent("claude", "live-claude", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .in_pane("%1")
            .active_ago(age_secs);
        let mut snapshot = room(vec![session]);
        snapshot.attention.stalled_after_secs =
            std::num::NonZeroU32::new(120).expect("non-zero test window");
        snapshot.with_live_panes(vec![pane("%1", "claude", "/repo/main")], None)
    };

    assert_eq!(
        project(119).worktree_groups[0].rows[0].status(),
        Some(AgentStatus::Running),
        "a running agent below the configured window stays live"
    );
    assert_eq!(
        project(120).worktree_groups[0].rows[0].status(),
        Some(AgentStatus::Failed),
        "a running agent at the configured window escalates to `!`"
    );
}

#[test]
fn parked_agent_settles_immediately_and_keeps_phase() {
    let project = |age_secs| {
        let session = agent("claude", "live-claude", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .in_pane("%1")
            .parked()
            .active_ago(age_secs);
        room(vec![session]).with_live_panes(vec![pane("%1", "claude", "/repo/main")], None)
    };

    let fresh = project(60);
    let fresh_row = &fresh.worktree_groups[0].rows[0];
    assert_eq!(fresh_row.status(), Some(AgentStatus::Success));
    assert_eq!(fresh_row.phase(), TurnPhase::Parked);

    let stalled = project(default_stall_secs() + 60);
    let stalled_row = &stalled.worktree_groups[0].rows[0];
    assert_eq!(stalled_row.status(), Some(AgentStatus::Success));
    assert_eq!(stalled_row.phase(), TurnPhase::Parked);
}

// ── The precedence ladder, pinned as an ordering ─────────────────────────────
//
// docs/internals/agents/model.md commits to a strict order among the derived display
// states: a human-blocked `waiting` outranks them all, then a paused-class
// marker, then a failed marker, then the live-subagent exemption, then settled
// completion/interruption markers, then the parked settle, then the no-request
// alert (needs-you), then the stalled-running fallback (paused when the kind's
// window is spent, failed otherwise).
// The single-cause cases each prove one rung; this grid pins the error/stall
// order by stacking causes, and the turn_complete/turn_interrupted modules pin
// the settle rungs.
#[test]
fn displayed_status_precedence_ladder_holds() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for rung in displayed_status_rungs() {
        let mut agents = vec![rung.agent.in_pane("%1")];
        if rung.with_waiting_child {
            agents.push(child_state("root", "child-wait", AgentStatus::Waiting, 5));
        }
        if rung.with_live_child {
            agents.push(child_state("root", "child-1", AgentStatus::Running, 5));
        }
        let snapshot = room(agents).with_live_panes_and_provider_capacities(
            vec![pane("%1", "claude", "/repo/main")],
            None,
            &provider_capacity("claude", rung.budget_windows),
        );
        let row = row(&snapshot, "root");
        actual.push((
            rung.name,
            row.status(),
            row.turn_error_label().is_some(),
            row.delegated_wait().is_some(),
            row.as_agent().unwrap().stalled,
        ));
        expected.push((
            rung.name,
            Some(rung.expect),
            rung.expect_error_label,
            rung.expect_delegated_wait,
            rung.expect_stalled,
        ));
    }
    assert_eq!(actual, expected);
}

struct StatusRung {
    name: &'static str,
    agent: AgentState,
    with_waiting_child: bool,
    with_live_child: bool,
    budget_windows: Vec<RateLimitWindow>,
    expect: AgentStatus,
    expect_error_label: bool,
    expect_delegated_wait: bool,
    expect_stalled: bool,
}

fn displayed_status_rungs() -> Vec<StatusRung> {
    let stalled_secs = default_stall_secs() + 60;
    vec![
        StatusRung {
            name: "own waiting outranks waiting child + paused marker + child exemption + stall",
            agent: agent("claude", "root", AgentStatus::Waiting, 0)
                .worktree("/repo/main")
                .active_ago(stalled_secs)
                .limits(spent_windows())
                .paused_turn_error(10, "You've hit your usage limit"),
            with_waiting_child: true,
            with_live_child: true,
            budget_windows: spent_windows(),
            expect: AgentStatus::Waiting,
            expect_error_label: false,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "own failed marker outranks waiting child + child exemption + stall",
            agent: agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .active_ago(stalled_secs)
                .turn_error(10, "API Error: Bad Request"),
            with_waiting_child: true,
            with_live_child: true,
            budget_windows: Vec::new(),
            expect: AgentStatus::Failed,
            expect_error_label: true,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "waiting child beats own paused marker + child exemption + stall",
            agent: agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .active_ago(stalled_secs)
                .limits(spent_windows())
                .paused_turn_error(10, "You've hit your usage limit"),
            with_waiting_child: true,
            with_live_child: true,
            budget_windows: spent_windows(),
            expect: AgentStatus::Waiting,
            expect_error_label: false,
            expect_delegated_wait: true,
            expect_stalled: false,
        },
        StatusRung {
            name: "paused marker beats child exemption + stall",
            agent: agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .active_ago(stalled_secs)
                .limits(spent_windows())
                .paused_turn_error(10, "You've hit your usage limit"),
            with_waiting_child: false,
            with_live_child: true,
            budget_windows: spent_windows(),
            expect: AgentStatus::Paused,
            expect_error_label: true,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "overloaded marker parks without budget data",
            agent: agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .active_ago(60)
                .overloaded_turn_error(10, "API Error: Overloaded"),
            with_waiting_child: false,
            with_live_child: false,
            budget_windows: Vec::new(),
            expect: AgentStatus::Paused,
            expect_error_label: true,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "rate-limit marker fails after reset",
            agent: agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .active_ago(stalled_secs)
                .limits(vec![window(100, -60)])
                .paused_turn_error(10, "You've hit your usage limit"),
            with_waiting_child: false,
            with_live_child: false,
            budget_windows: vec![unprojectable_spent_window(-60)],
            expect: AgentStatus::Failed,
            expect_error_label: true,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "failed marker beats child exemption + stall",
            agent: agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .active_ago(stalled_secs)
                .turn_error(10, "API Error: Bad Request"),
            with_waiting_child: false,
            with_live_child: true,
            budget_windows: Vec::new(),
            expect: AgentStatus::Failed,
            expect_error_label: true,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "failed marker beats stall",
            agent: agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .active_ago(stalled_secs)
                .turn_error(10, "API Error: Bad Request"),
            with_waiting_child: false,
            with_live_child: false,
            budget_windows: Vec::new(),
            expect: AgentStatus::Failed,
            expect_error_label: true,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "failed marker beats parked settle",
            agent: agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .parked()
                .active_ago(stalled_secs)
                .turn_error(10, "API Error: Bad Request"),
            with_waiting_child: false,
            with_live_child: false,
            budget_windows: Vec::new(),
            expect: AgentStatus::Failed,
            expect_error_label: true,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "live child beats parked settle",
            agent: agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .parked()
                .active_ago(60),
            with_waiting_child: false,
            with_live_child: true,
            budget_windows: Vec::new(),
            expect: AgentStatus::Running,
            expect_error_label: false,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "parked settle beats stalled spent fallback",
            agent: agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .parked()
                .active_ago(stalled_secs)
                .limits(spent_windows()),
            with_waiting_child: false,
            with_live_child: false,
            budget_windows: spent_windows(),
            expect: AgentStatus::Success,
            expect_error_label: false,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "stalled spent fallback pauses",
            agent: agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .active_ago(stalled_secs)
                .limits(spent_windows()),
            with_waiting_child: false,
            with_live_child: false,
            budget_windows: spent_windows(),
            expect: AgentStatus::Paused,
            expect_error_label: false,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "promoted child's stalled spent fallback pauses",
            agent: {
                let mut child = agent("claude", "root", AgentStatus::Running, 0)
                    .worktree("/repo/main")
                    .active_ago(stalled_secs)
                    .limits(spent_windows());
                child.parent_agent_id = Some("parent-gone".into());
                child.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
                child.launch_depth = Some(1);
                child
            },
            with_waiting_child: false,
            with_live_child: false,
            budget_windows: spent_windows(),
            expect: AgentStatus::Paused,
            expect_error_label: false,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "failed marker beats no-request alert",
            agent: records_request_starts(
                agent("claude", "root", AgentStatus::Running, 0)
                    .worktree("/repo/main")
                    .active_ago(stalled_secs)
                    .turn_started_ago(stalled_secs)
                    .turn_error(10, "API Error: Bad Request"),
            ),
            with_waiting_child: false,
            with_live_child: false,
            budget_windows: Vec::new(),
            expect: AgentStatus::Failed,
            expect_error_label: true,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "paused marker beats no-request alert",
            agent: records_request_starts(
                agent("claude", "root", AgentStatus::Running, 0)
                    .worktree("/repo/main")
                    .active_ago(stalled_secs)
                    .turn_started_ago(stalled_secs)
                    .limits(spent_windows())
                    .paused_turn_error(10, "You've hit your usage limit"),
            ),
            with_waiting_child: false,
            with_live_child: false,
            budget_windows: spent_windows(),
            expect: AgentStatus::Paused,
            expect_error_label: true,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "waiting child beats no-request alert",
            agent: records_request_starts(
                agent("claude", "root", AgentStatus::Running, 0)
                    .worktree("/repo/main")
                    .active_ago(stalled_secs)
                    .turn_started_ago(stalled_secs),
            ),
            with_waiting_child: true,
            with_live_child: false,
            budget_windows: Vec::new(),
            expect: AgentStatus::Waiting,
            expect_error_label: false,
            expect_delegated_wait: true,
            expect_stalled: false,
        },
        StatusRung {
            name: "live child beats no-request alert",
            agent: records_request_starts(
                agent("claude", "root", AgentStatus::Running, 0)
                    .worktree("/repo/main")
                    .active_ago(stalled_secs)
                    .turn_started_ago(stalled_secs),
            ),
            with_waiting_child: false,
            with_live_child: true,
            budget_windows: Vec::new(),
            expect: AgentStatus::Running,
            expect_error_label: false,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "settled completion beats no-request alert",
            agent: records_request_starts(
                agent("claude", "root", AgentStatus::Running, 0)
                    .worktree("/repo/main")
                    .active_ago(stalled_secs)
                    .turn_started_ago(stalled_secs)
                    .settle(10, TurnSettleOutcome::Complete),
            ),
            with_waiting_child: false,
            with_live_child: false,
            budget_windows: Vec::new(),
            expect: AgentStatus::Success,
            expect_error_label: false,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "parked settle beats no-request alert",
            agent: records_request_starts(
                agent("claude", "root", AgentStatus::Running, 0)
                    .worktree("/repo/main")
                    .active_ago(stalled_secs)
                    .turn_started_ago(stalled_secs)
                    .parked(),
            ),
            with_waiting_child: false,
            with_live_child: false,
            budget_windows: Vec::new(),
            expect: AgentStatus::Success,
            expect_error_label: false,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "no-request alert beats stall",
            agent: records_request_starts(
                agent("claude", "root", AgentStatus::Running, 0)
                    .worktree("/repo/main")
                    .active_ago(stalled_secs)
                    .turn_started_ago(stalled_secs),
            ),
            with_waiting_child: false,
            with_live_child: false,
            budget_windows: Vec::new(),
            expect: AgentStatus::Waiting,
            expect_error_label: true,
            expect_delegated_wait: false,
            expect_stalled: false,
        },
        StatusRung {
            name: "stall is the backstop",
            agent: agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .active_ago(stalled_secs),
            with_waiting_child: false,
            with_live_child: false,
            budget_windows: Vec::new(),
            expect: AgentStatus::Failed,
            expect_error_label: false,
            expect_delegated_wait: false,
            expect_stalled: true,
        },
    ]
}

fn spent_windows() -> Vec<RateLimitWindow> {
    vec![window(100, 3_600)]
}

#[test]
fn model_sub_caps_cannot_park_stalled_sibling_models() {
    let sub_cap = RateLimitWindow {
        scope: Some(crate::agents::RateLimitWindowScope {
            id: "model:fable".to_owned(),
            label: "Fable".to_owned(),
        }),
        duration_mins: Some(10_080),
        ..window(100, 86_400)
    };
    for (parent_used, expected) in [(37, AgentStatus::Failed), (100, AgentStatus::Paused)] {
        let session = agent("claude", "root", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .in_pane("%1")
            .active_ago(default_stall_secs() + 60);
        let windows = vec![
            RateLimitWindow {
                duration_mins: Some(10_080),
                ..window(parent_used, 86_400)
            },
            sub_cap.clone(),
        ];
        let snapshot = room_with_agent_panes_and_capacities(
            vec![session],
            provider_capacity("claude", windows),
        );
        assert_eq!(
            row(&snapshot, "root").status(),
            Some(expected),
            "parent used {parent_used}"
        );
    }
}

#[test]
fn card_stalled_is_true_only_when_the_stall_rung_decides_failed() {
    use crate::agents::{BudgetPark, BudgetScope, BudgetWindow};
    use crate::store::snapshot::SidebarPipeline;

    let stale = default_stall_secs() + 60;
    let project_single = |session: AgentState| {
        let snapshot = room(vec![session.in_pane("%1")])
            .with_live_panes(vec![pane("%1", "claude", "/repo/main")], None);
        let card = row(&snapshot, "root").as_agent().unwrap();
        (card.status, card.stalled)
    };

    let native_wait = project_single(
        agent("claude", "root", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .active_ago(stale)
            .settle(10, TurnSettleOutcome::NativeWait),
    );
    let budget_park = {
        let mut session = agent("claude", "root", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .active_ago(stale);
        session.budget_park = Some(BudgetPark {
            cap_usd: 1.0,
            spend_usd: 1.0,
            window: BudgetWindow::Day,
            at: ago(10),
            scope: BudgetScope::Agent,
            account_kind: None,
            resets_at: None,
            reset_window: None,
        });
        project_single(session)
    };
    let delegated_park = {
        let parent = agent("claude", "root", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .in_pane("%1")
            .active_ago(stale);
        let mut child = child_state("root", "child", AgentStatus::Running, stale)
            .paused_turn_error(10, "You've hit your usage limit");
        child.launch_depth = Some(1);
        child = child.in_pane("%2");
        let snapshot = room(vec![parent, child]).with_live_panes(
            vec![
                pane("%1", "claude", "/repo/main"),
                pane("%2", "claude", "/repo/main"),
            ],
            None,
        );
        let card = row(&snapshot, "root").as_agent().unwrap();
        (card.status, card.stalled)
    };
    let settled_interrupted = project_single(
        agent("claude", "root", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .active_ago(stale)
            .settle(10, TurnSettleOutcome::Interrupted),
    );
    let tool_loop = {
        let mut session = agent("claude", "root", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .active_ago(stale);
        session.tool_repeat = Some(crate::agent_activity::ToolRepeat {
            digest: "digest".to_owned(),
            tool: "Bash".to_owned(),
            count: 20,
            since: ago(stale),
        });
        project_single(session)
    };
    let stuck_stage = {
        let mut owner = agent("claude", "coder", AgentStatus::Success, 0)
            .worktree("/repo/main")
            .active_ago(stale + 600);
        owner.team = Some("crew".into());
        owner.role = Some("coder".into());
        let mut snapshot = room_with_agent_panes(vec![owner]);
        let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
        group.pipeline = Some(SidebarPipeline {
            stages: vec!["Build".into()],
            stage: "Build".into(),
            owner: Some("coder".into()),
            started_at: Some(ago(stale + 600)),
            stage_started_at: Some(ago(stale + 600)),
            stage_prior_secs: 0,
            visited: Default::default(),
            done_at: None,
        });
        snapshot.project_stuck_stages();
        let card = row(&snapshot, "coder").as_agent().unwrap();
        (card.status, card.stalled)
    };
    let stalled = project_single(
        agent("claude", "root", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .active_ago(stale),
    );

    assert_eq!(
        [
            ("native wait", native_wait),
            ("budget park", budget_park),
            ("delegated park", delegated_park),
            ("settled interrupted", settled_interrupted),
            ("tool loop", tool_loop),
            ("stuck stage", stuck_stage),
            ("stall rung", stalled),
        ],
        [
            ("native wait", (AgentStatus::Waiting, false)),
            ("budget park", (AgentStatus::Paused, false)),
            ("delegated park", (AgentStatus::Paused, false)),
            ("settled interrupted", (AgentStatus::Idle, false)),
            ("tool loop", (AgentStatus::Failed, false)),
            ("stuck stage", (AgentStatus::Failed, false)),
            ("stall rung", (AgentStatus::Failed, true)),
        ]
    );
}

#[test]
fn resting_card_with_newer_recorded_request_projects_reasoning_and_stalls_from_request() {
    let stall_secs = default_stall_secs();
    let old_stop = stall_secs + 600;

    let mut parked = agent("claude", "root", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .active_ago(old_stop);
    parked.phase = TurnPhase::Parked;

    let mut waiting_interrupted = agent("claude", "root", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .active_ago(old_stop)
        .settle(old_stop - 60, TurnSettleOutcome::Interrupted);
    waiting_interrupted.waiting_since = Some(ago(old_stop));
    waiting_interrupted.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: crate::agents::AskKind::Question,
        detail: Some("Continue?".to_owned()),
        native_key: Some("toolu_wait".to_owned()),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
        since: ago(old_stop),
    });

    for (label, mut session) in [
        (
            "success",
            agent("claude", "root", AgentStatus::Success, 0)
                .worktree("/repo/main")
                .active_ago(old_stop),
        ),
        (
            "idle",
            agent("claude", "root", AgentStatus::Idle, 0)
                .worktree("/repo/main")
                .active_ago(old_stop),
        ),
        ("parked", parked),
        (
            "running-interrupted-with-old-error",
            agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .active_ago(old_stop)
                .paused_turn_error(old_stop - 120, "Rate limit reached")
                .settle(old_stop - 60, TurnSettleOutcome::Interrupted),
        ),
        ("waiting-interrupted", waiting_interrupted),
    ] {
        session.turn_started_at = None;
        session.context.get_or_insert_default().recorded_request_at = Some(ago(stall_secs - 1));
        let snapshot = room_with_agent_panes(vec![session]);
        let projected = row(&snapshot, "root");
        let card = projected.as_agent().unwrap();
        assert_eq!(
            (
                card.status,
                card.phase,
                card.stalled,
                card.turn_error_label.as_deref(),
                card.ask_detail.as_deref(),
            ),
            (
                AgentStatus::Running,
                TurnPhase::Reasoning,
                false,
                None,
                None
            ),
            "{label}"
        );
    }

    let mut stalled_from_request = agent("claude", "root", AgentStatus::Success, 0)
        .worktree("/repo/main")
        .active_ago(old_stop);
    stalled_from_request.turn_started_at = None;
    stalled_from_request
        .context
        .get_or_insert_default()
        .recorded_request_at = Some(ago(stall_secs));
    let snapshot = room_with_agent_panes(vec![stalled_from_request]);
    let card = row(&snapshot, "root").as_agent().unwrap();
    assert_eq!((card.status, card.stalled), (AgentStatus::Failed, true));

    let mut with_fresher_child = agent("claude", "root", AgentStatus::Success, 0)
        .worktree("/repo/main")
        .active_ago(120);
    with_fresher_child.turn_started_at = None;
    with_fresher_child
        .context
        .get_or_insert_default()
        .recorded_request_at = Some(ago(60));
    let child = child_state("root", "child-1", AgentStatus::Success, 10);
    let snapshot = room_with_agent_panes(vec![with_fresher_child, child]);
    let card = row(&snapshot, "root").as_agent().unwrap();
    assert_eq!(
        (card.status, card.phase),
        (AgentStatus::Running, TurnPhase::Reasoning)
    );
}

#[test]
fn lifted_resting_card_uses_recorded_request_for_activity_and_attention() {
    let attention = crate::config::AttentionConfig::default();
    let past_inactive = i64::from(attention.inactive_after_secs.get()) + 60;
    let past_archive = i64::from(attention.archive_after_secs.get()) + 60;

    for (label, rest_age, expect_archived_without_request) in [
        ("past-inactive", past_inactive, false),
        ("past-archive", past_archive, true),
    ] {
        let mut lifted = agent("claude", "root", AgentStatus::Success, 0)
            .worktree("/repo/main")
            .active_ago(rest_age);
        lifted.context.get_or_insert_default().recorded_request_at = Some(ago(10));
        let snapshot = room_with_agent_panes(vec![lifted]);
        let projected = row(&snapshot, "root");
        assert_eq!(
            (
                projected.status(),
                projected.inactive,
                projected.archived,
                projected.last_activity,
            ),
            (Some(AgentStatus::Running), false, false, ago(10)),
            "{label} with fresh request"
        );

        let resting = agent("claude", "root", AgentStatus::Success, 0)
            .worktree("/repo/main")
            .active_ago(rest_age);
        let snapshot = room_with_agent_panes(vec![resting]);
        let projected = row(&snapshot, "root");
        assert_eq!(
            (
                projected.status(),
                projected.inactive,
                projected.archived,
                projected.last_activity,
            ),
            (
                Some(AgentStatus::Success),
                true,
                expect_archived_without_request,
                ago(rest_age),
            ),
            "{label} without request"
        );
    }

    let parent = agent("claude", "parent", AgentStatus::Success, 0)
        .worktree("/repo/main")
        .active_ago(past_archive);
    let mut child = agent("claude", "child", AgentStatus::Success, 0)
        .worktree("/repo/main")
        .active_ago(past_archive);
    child.parent_agent_id = Some(crate::ids::AgentSessionId::from("parent"));
    child.launch_id = Some(crate::ids::AgentSessionId::from("launch-child"));
    child.launch_depth = Some(1);
    child.subagent_started_at = Some(ago(past_archive + 60));
    child.finished_at = Some(ago(past_archive));
    child.context.get_or_insert_default().recorded_request_at = Some(ago(10));
    assert_eq!(
        crate::store::snapshot::agent_idle_since(&child, None),
        ago(10)
    );
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let parent_row = row(&snapshot, "parent");
    let sub = &parent_row.as_agent().unwrap().sub_agents[0];
    assert_eq!(
        (
            sub.status,
            sub.last_activity,
            sub.elapsed_secs,
            parent_row.last_activity,
            parent_row.inactive,
            parent_row.archived,
        ),
        (
            AgentStatus::Running,
            ago(10),
            Some(past_archive + 60),
            ago(10),
            false,
            false,
        )
    );

    let mut older_lifted = agent("claude", "lifted", AgentStatus::Success, 0)
        .worktree("/repo/main")
        .active_ago(past_archive);
    older_lifted.registered_at = Some(ago(past_archive + 60));
    older_lifted
        .context
        .get_or_insert_default()
        .recorded_request_at = Some(ago(10));
    let mut newer_resting = agent("claude", "resting", AgentStatus::Success, 0)
        .worktree("/repo/main")
        .active_ago(past_inactive);
    newer_resting.registered_at = Some(ago(past_inactive + 60));
    let snapshot = room_with_agent_panes(vec![newer_resting.clone(), older_lifted.clone()]);
    let groups = crate::store::snapshot::group_live_agents_by_worktree(
        &[&newer_resting, &older_lifted],
        &snapshot,
    );
    let order: Vec<&str> = groups[0]
        .agents
        .iter()
        .map(|agent| agent.agent_id.as_str())
        .collect();
    assert_eq!(order, vec!["lifted", "resting"]);
}
