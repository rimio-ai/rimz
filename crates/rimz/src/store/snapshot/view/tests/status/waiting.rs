use super::*;

fn promoted_launched_child(mut child: AgentState, parent_kind: &str) -> AgentState {
    child.parent_agent_id = Some("parent-gone".into());
    child.parent_agent_kind = Some(AgentKind::new_unchecked(parent_kind));
    child.launch_depth = Some(1);
    child.in_pane("%2")
}

#[test]
fn completed_permission_cell_projects_root_and_child_as_running() {
    for age in [59, 60, 90] {
        let mut session = agent("codex", "review", AgentStatus::Waiting, 0)
            .worktree("/repo/main")
            .active_ago(age);
        session.mode = Some(crate::agents::PermissionMode::Auto);
        session.waiting_since = Some(ago(age));
        session.open_ask = Some(crate::agents::OpenAsk {
            extra_questions: 0,
            id: crate::ids::AskId::new(),
            kind: crate::agents::AskKind::Permission,
            detail: None,
            native_key: None,
            since: ago(age),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        });
        session.context = Some(crate::agents::AgentContext {
            permission_settle: Some(crate::agents::context::PermissionSettle {
                ask_since: ago(age),
                at: ago(age - 2),
            }),
            ..Default::default()
        });
        let snapshot = room_with_agent_panes(vec![session.clone()]);
        assert_eq!(
            row(&snapshot, "review").status(),
            Some(AgentStatus::Running)
        );

        let parent = agent("codex", "root", AgentStatus::Success, 0).worktree("/repo/main");
        let mut child = child_state("root", "child", AgentStatus::Waiting, age);
        child.kind = session.kind.clone();
        child.launch_depth = Some(1);
        child.mode = session.mode;
        child.waiting_since = session.waiting_since;
        child.open_ask = session.open_ask.clone();
        child.context = session.context.clone();
        let snapshot = room_with_agent_panes(vec![parent, child]);
        let parent = row(&snapshot, "root");
        assert_eq!(
            parent.sub_agents()[0].status,
            AgentStatus::Running,
            "child at {age}s"
        );
        assert_ne!(parent.attention_status(), Some(AgentStatus::Waiting));

        let mut promoted = promoted_launched_child(session, "codex");
        promoted.agent_id = "promoted".into();
        let snapshot = room_with_agent_panes(vec![promoted]);
        let card = row(&snapshot, "promoted");
        assert_eq!(
            (
                card.status(),
                rollup_agent(&snapshot, "promoted").effective_status(epoch()),
            ),
            (Some(AgentStatus::Running), AgentStatus::Running),
            "promoted child at {age}s"
        );
        assert_eq!(
            card.phase(),
            TurnPhase::Reasoning,
            "promoted child phase at {age}s"
        );
        assert_ne!(card.attention_status(), Some(AgentStatus::Waiting));
    }
}

#[test]
fn turn_ending_capacity_error_releases_root_permission() {
    let mut session = agent("codex", "review", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .active_ago(90);
    session.mode = Some(crate::agents::PermissionMode::Auto);
    session.waiting_since = Some(session.last_activity);
    session.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: crate::agents::AskKind::Permission,
        detail: Some("shell: cargo test".to_owned()),
        native_key: None,
        since: session.last_activity,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let label = "Selected model is at capacity. Please try a different model.";
    session.context = Some(crate::agents::AgentContext {
        turn_error: Some(crate::agents::AgentTurnError {
            model: None,
            class: crate::agents::TurnErrorClass::PausedOverloaded,
            at: ago(83),
            label: Some(label.to_owned()),
            ended_turn: true,
            refill_at: None,
        }),
        ..Default::default()
    });
    let snapshot = room_with_agent_panes(vec![session]);
    let row = row(&snapshot, "review");
    assert_eq!(row.status(), Some(AgentStatus::Paused));
    assert_eq!(row.turn_error_label(), Some(label));
    assert_ne!(row.attention_status(), Some(AgentStatus::Waiting));
}

#[test]
fn codex_auto_permission_card_and_ladder_wait_for_review() {
    for (age, expected, phase) in [
        (59, AgentStatus::Running, TurnPhase::Reasoning),
        (60, AgentStatus::Waiting, TurnPhase::Idle),
    ] {
        let mut session = agent("codex", "review", AgentStatus::Waiting, 0)
            .worktree("/repo/main")
            .active_ago(age);
        session.mode = Some(crate::agents::PermissionMode::Auto);
        session.waiting_since = Some(ago(age));
        session.open_ask = Some(crate::agents::OpenAsk {
            extra_questions: 0,
            id: crate::ids::AskId::new(),
            kind: crate::agents::AskKind::Permission,
            detail: Some("shell: cargo test".to_owned()),
            native_key: None,
            since: ago(age),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        });
        let seed = crate::store::snapshot::AgentCard::from_agent(&session, epoch());
        assert_eq!(seed.status, expected, "seed at {age}s");
        assert_eq!(seed.phase, phase);
        assert_eq!(seed.open_ask().is_some(), age == 60);

        let mut child = child_state("review", "child", AgentStatus::Running, 0);
        child.kind = AgentKind::new_unchecked("codex");
        let snapshot = room_with_agent_panes(vec![session, child]);
        let row = row(&snapshot, "review");
        if age == 59 {
            assert_eq!(row.last_activity, epoch());
        }
        assert_eq!(row.status(), Some(expected), "ladder at {age}s");
        assert_eq!(row.phase(), phase);
        let source = snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id == "review")
            .unwrap();
        let needs = crate::store::snapshot::needs_you(
            source,
            Some(row),
            None,
            &crate::agents::ParkDemotion::default(),
            epoch(),
        );
        assert_eq!(needs.is_some(), age == 60);
        if let Some(needs) = needs {
            assert_eq!(needs.since, epoch());
        }
    }
}

#[test]
fn awaiting_input_outranks_derived_statuses() {
    let mut session = agent("claude", "claude-ask", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .active_ago(default_stall_secs() + 60)
        .turn_error(10, "API Error: Bad Request");
    session.budget_park = Some(crate::agents::BudgetPark {
        cap_usd: 5.0,
        spend_usd: 5.25,
        window: crate::agents::BudgetWindow::Session,
        at: epoch(),
        scope: crate::agents::BudgetScope::Agent,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    });

    let snapshot = room_with_agent_panes(vec![session]);
    let row = row(&snapshot, "claude-ask");
    assert_eq!(
        row.status(),
        Some(AgentStatus::Waiting),
        "a current native prompt outranks budget, turn-error, and stall projections"
    );
    assert_eq!(
        row.turn_error_label(),
        None,
        "an untouched waiting row receives no derived error label"
    );
}

#[test]
fn answered_waiting_reads_running() {
    let mut session = agent("claude", "claude-ask", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .active_ago(5);
    session.waiting_since = Some(ago(60));

    let snapshot = room_with_agent_panes(vec![session]);
    let row = row(&snapshot, "claude-ask");
    assert_eq!(
        row.status(),
        Some(AgentStatus::Running),
        "newer activity proves the keyless ask was answered"
    );
    assert_eq!(
        row.phase(),
        TurnPhase::Reasoning,
        "an answered ask resumes reasoning until a durable clear arrives"
    );

    let mut promoted = promoted_launched_child(
        agent("codex", "child-ask", AgentStatus::Waiting, 0)
            .worktree("/repo/child")
            .active_ago(5),
        "codex",
    );
    promoted.waiting_since = Some(ago(60));
    let snapshot = room_with_agent_panes(vec![promoted]);
    let card = super::row(&snapshot, "child-ask");
    assert_eq!(
        (
            card.status(),
            rollup_agent(&snapshot, "child-ask").effective_status(epoch()),
        ),
        (Some(AgentStatus::Running), AgentStatus::Running),
        "promoted child card and rollup both release a keyless wait answered by later activity"
    );
    assert_eq!(
        card.phase(),
        TurnPhase::Reasoning,
        "promoted child resumes reasoning after an answered keyless wait"
    );
}

#[test]
fn stale_waiting_with_live_child_projects_running() {
    let mut session = agent("claude", "root", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .active_ago(5);
    session.waiting_since = Some(ago(60));

    let snapshot = room_with_agent_panes(vec![
        session,
        child_state("root", "child", AgentStatus::Running, 5),
    ]);
    let row = row(&snapshot, "root");
    assert_eq!(row.status(), Some(AgentStatus::Running));
    assert_eq!(
        row.phase(),
        TurnPhase::Reasoning,
        "the live-child rung makes stale Waiting's Running promotion observable"
    );
}

#[test]
fn stale_waiting_uses_running_stall_outcome() {
    let stalled_secs = default_stall_secs() + 60;
    let mut session = agent("claude", "failed", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .active_ago(stalled_secs);
    session.waiting_since = Some(ago(stalled_secs + 60));

    let failed = room_with_agent_panes(vec![session]);
    assert_eq!(
        row(&failed, "failed").status(),
        Some(AgentStatus::Failed),
        "stale waiting without a spent window fails like stalled running"
    );
}

#[test]
fn promoted_answered_wait_stalls_from_quiet_since() {
    let stall = default_stall_secs();
    let project = |child: AgentState| {
        let id = child.agent_id.to_string();
        let quiet = child.quiet_since();
        let snapshot = room_with_agent_panes(vec![child]);
        (quiet, row(&snapshot, &id).status())
    };

    let permission_at = |proof_age| {
        let mut child = promoted_launched_child(
            agent("codex", "child-perm", AgentStatus::Waiting, 0)
                .worktree("/repo/child")
                .active_ago(stall + 120),
            "codex",
        );
        child.mode = Some(crate::agents::PermissionMode::Auto);
        child.waiting_since = Some(ago(stall + 120));
        child.open_ask = Some(crate::agents::OpenAsk {
            extra_questions: 0,
            id: crate::ids::AskId::new(),
            kind: crate::agents::AskKind::Permission,
            detail: Some("shell: cargo test".to_owned()),
            native_key: None,
            since: ago(stall + 120),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        });
        child.context = Some(crate::agents::AgentContext {
            permission_settle: Some(crate::agents::context::PermissionSettle {
                ask_since: ago(stall + 120),
                at: ago(proof_age),
            }),
            ..Default::default()
        });
        child
    };

    let keyless_at = |activity_age| {
        let mut child = promoted_launched_child(
            agent("codex", "child-keyless", AgentStatus::Waiting, 0)
                .worktree("/repo/child")
                .active_ago(activity_age),
            "codex",
        );
        child.waiting_since = Some(ago(stall + 120));
        child
    };

    let actual = vec![
        ("permission before stall", project(permission_at(stall - 1))),
        ("permission at stall", project(permission_at(stall))),
        ("keyless before stall", project(keyless_at(stall - 1))),
        ("keyless at stall", project(keyless_at(stall))),
    ];
    let expected = vec![
        (
            "permission before stall",
            (ago(stall - 1), Some(AgentStatus::Running)),
        ),
        (
            "permission at stall",
            (ago(stall), Some(AgentStatus::Failed)),
        ),
        (
            "keyless before stall",
            (ago(stall - 1), Some(AgentStatus::Running)),
        ),
        ("keyless at stall", (ago(stall), Some(AgentStatus::Failed))),
    ];
    assert_eq!(actual, expected);
}

#[test]
fn promoted_unanswered_wait_stays_waiting() {
    let stall = default_stall_secs();
    let project = |child: AgentState| {
        let id = child.agent_id.to_string();
        let snapshot = room_with_agent_panes(vec![child]);
        (
            row(&snapshot, &id).status(),
            rollup_agent(&snapshot, &id).effective_status(epoch()),
        )
    };

    let mut unproved_permission = promoted_launched_child(
        agent("codex", "child-perm", AgentStatus::Waiting, 0)
            .worktree("/repo/child")
            .active_ago(90),
        "codex",
    );
    unproved_permission.mode = Some(crate::agents::PermissionMode::Auto);
    unproved_permission.waiting_since = Some(ago(90));
    unproved_permission.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: crate::agents::AskKind::Permission,
        detail: Some("shell: cargo test".to_owned()),
        native_key: None,
        since: ago(90),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });

    let mut silent_keyless = promoted_launched_child(
        agent("codex", "child-keyless", AgentStatus::Waiting, 0)
            .worktree("/repo/child")
            .active_ago(stall + 60),
        "codex",
    );
    silent_keyless.waiting_since = Some(ago(stall + 60));

    let mut keyed_with_activity = promoted_launched_child(
        agent("codex", "child-keyed", AgentStatus::Waiting, 0)
            .worktree("/repo/child")
            .active_ago(5),
        "codex",
    );
    keyed_with_activity.waiting_since = Some(ago(60));
    keyed_with_activity.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: crate::agents::AskKind::Permission,
        detail: Some("shell: cargo test".to_owned()),
        native_key: Some("call-1".to_owned()),
        since: ago(60),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });

    for (label, child) in [
        (
            "permission without proof past review window",
            unproved_permission,
        ),
        (
            "keyless wait without later activity past stall window",
            silent_keyless,
        ),
        ("keyed ask with newer activity", keyed_with_activity),
    ] {
        assert_eq!(
            project(child),
            (Some(AgentStatus::Waiting), AgentStatus::Waiting),
            "{label}"
        );
    }
}

#[test]
fn parent_own_ask_and_pane_backed_child_ask_stay_separate() {
    let mut parent = agent("claude", "parent", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .active_ago(120);
    parent.waiting_since = Some(ago(120));
    parent.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: crate::agents::AskKind::Question,
        detail: Some("approve merge?".to_owned()),
        native_key: None,
        since: ago(120),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });

    let mut child = child_state("parent", "child", AgentStatus::Waiting, 60).in_pane("%9");
    child.kind = AgentKind::new_unchecked("claude");
    child.launch_depth = Some(1);
    child.waiting_since = Some(ago(60));
    child.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: crate::agents::AskKind::Question,
        detail: Some("which module?".to_owned()),
        native_key: None,
        since: ago(60),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });

    let snapshot = room_with_agent_panes(vec![parent, child]);
    let parent_row = row(&snapshot, "parent");
    assert_eq!(parent_row.attention_status(), Some(AgentStatus::Waiting));
    assert!(parent_row.delegated_wait().is_none());
    assert_eq!(
        parent_row.attention_pane(),
        parent_row.pane.as_ref().map(|pane| &pane.pane_id)
    );
    assert_eq!(parent_row.sub_agents().len(), 1);
    assert_eq!(parent_row.sub_agents()[0].status, AgentStatus::Waiting);
    assert!(parent_row.sub_agents()[0].pane.is_some());
}
