use super::*;
use crate::agents::{PendingWait, PendingWaitTrigger, TurnErrorClass};
use crate::store::snapshot::SubAgentTokens;

const CAPACITY_LABEL: &str = "Selected model is at capacity. Please try a different model.";

fn turn_ended_waiting_pair(wait_age_secs: i64, class: TurnErrorClass) -> (AgentState, AgentState) {
    let parent = agent("codex", "root", AgentStatus::Success, 0)
        .worktree("/repo/main")
        .active_ago(120);
    let mut child = child_state("root", "child", AgentStatus::Waiting, wait_age_secs);
    child.kind = AgentKind::new_unchecked("codex");
    child.launch_depth = Some(1);
    child.name = Some("child".to_owned());
    child.registered_at = Some(ago(180));
    child.turn_started_at = Some(ago(150));
    child.mode = Some(crate::agents::PermissionMode::Auto);
    child.waiting_since = Some(child.last_activity);
    child.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: crate::agents::AskKind::Permission,
        detail: Some("shell: cargo test".to_owned()),
        native_key: None,
        since: child.last_activity,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let error_at = ago(wait_age_secs - 7);
    child.context = Some(crate::agents::AgentContext {
        turn_error: Some(crate::agents::AgentTurnError {
            model: None,
            class,
            at: error_at,
            label: Some(CAPACITY_LABEL.to_owned()),
            ended_turn: true,
            refill_at: None,
        }),
        ..crate::agents::AgentContext::new("codex", error_at)
    });
    (parent, child)
}

#[test]
fn turn_ending_capacity_error_pauses_waiting_child_and_parent() {
    let modes = [
        Some(crate::agents::PermissionMode::Auto),
        Some(crate::agents::PermissionMode::Ask),
        None,
    ];
    for (age, mode) in [59, 61, 90]
        .into_iter()
        .flat_map(|age| modes.map(|mode| (age, mode)))
    {
        let (parent, mut child) = turn_ended_waiting_pair(age, TurnErrorClass::PausedOverloaded);
        child.mode = mode;
        let snapshot = room_with_agent_panes(vec![parent, child]);
        let parent = row(&snapshot, "root");
        let child = &parent.sub_agents()[0];
        assert_eq!(child.status, AgentStatus::Paused, "at {age}s, {mode:?}");
        assert_eq!(child.turn_error_label.as_deref(), Some(CAPACITY_LABEL));
        assert_eq!(
            parent.status(),
            Some(AgentStatus::Paused),
            "at {age}s, {mode:?}"
        );
        assert_eq!(
            parent.turn_error_label(),
            Some(format!("@child: {CAPACITY_LABEL}").as_str())
        );
        assert_ne!(parent.attention_status(), Some(AgentStatus::Waiting));
    }
}

#[test]
fn turn_ending_plain_error_fails_waiting_child_without_parking_parent() {
    let (parent, child) = turn_ended_waiting_pair(90, TurnErrorClass::Failed);
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let parent = row(&snapshot, "root");
    let child = &parent.sub_agents()[0];
    assert_eq!(child.status, AgentStatus::Failed);
    assert_eq!(child.turn_error_label.as_deref(), Some(CAPACITY_LABEL));
    assert_eq!(parent.status(), Some(AgentStatus::Success));
    assert_eq!(parent.turn_error_label(), None);
    assert_ne!(parent.attention_status(), Some(AgentStatus::Waiting));
}

#[test]
fn launched_child_fast_uses_its_own_live_reading_and_never_marks_native_children() {
    let mut child = child_state("root", "child", AgentStatus::Running, 0);
    child.launch_depth = Some(1);
    child.record = Some(Box::new(crate::agents::LaunchRecord {
        fast: Some(true),
        ..Default::default()
    }));
    child.context = None;
    let projected = sub_agent_from_state(&child, epoch(), false, 1_800);
    assert!(
        projected.fast,
        "a fast launch fills an unknown live reading"
    );
    let encoded = serde_json::to_value(&projected).unwrap();
    assert_eq!(encoded["fast"], true);
    assert!(
        serde_json::from_value::<crate::store::snapshot::SidebarSubAgent>(encoded)
            .unwrap()
            .fast
    );

    child.context = Some(crate::agents::AgentContext {
        fast: Some(false),
        ..Default::default()
    });
    let projected = sub_agent_from_state(&child, epoch(), false, 1_800);
    assert!(
        !projected.fast,
        "the child's live reading wins over its launch"
    );
    assert!(
        serde_json::to_value(projected)
            .unwrap()
            .get("fast")
            .is_none()
    );

    child.launch_depth = None;
    child.context.as_mut().unwrap().fast = Some(true);
    let projected = sub_agent_from_state(&child, epoch(), false, 1_800);
    assert!(
        !projected.fast,
        "provider-native children never carry the badge"
    );
    let mut encoded = serde_json::to_value(projected).unwrap();
    assert!(encoded.get("fast").is_none());
    assert!(
        !serde_json::from_value::<crate::store::snapshot::SidebarSubAgent>(encoded.clone())
            .unwrap()
            .fast
    );
    encoded["fast"] = serde_json::json!(false);
    let decoded: crate::store::snapshot::SidebarSubAgent = serde_json::from_value(encoded).unwrap();
    assert!(serde_json::to_value(decoded).unwrap().get("fast").is_none());
}

#[test]
fn subagent_projection_carries_the_child_kind_and_completed_compactions() {
    for (kind, launched) in [("claude", false), ("codex", false), ("codex", true)] {
        let mut child = child_state("root", "child", AgentStatus::Running, 0);
        child.kind = AgentKind::new_unchecked(kind);
        child.launch_depth = launched.then_some(1);
        child.compaction_count = 12;
        let sub = sub_agent_from_state(&child, epoch(), false, 1_800);
        let encoded = serde_json::to_value(sub).unwrap();
        assert_eq!(encoded["kind"], kind);
        assert_eq!(encoded["compaction_count"], 12);
    }
}

#[test]
fn subagent_projection_marks_compaction_and_an_owed_compaction_continue() {
    use crate::agents::state::SoftCompactMark;
    for (compacting, owed, expected) in [
        (true, None, true),
        (false, Some(true), true),
        (true, Some(false), true),
        (false, Some(false), false),
        (false, None, false),
    ] {
        let mut child = child_state("root", "child", AgentStatus::Success, 5);
        child.launch_depth = Some(1);
        child.compacting_since = compacting.then(|| ago(5));
        child.soft_compact = owed.map(|owed| SoftCompactMark {
            compactions: Some(0),
            continue_owed: owed.then(|| crate::agents::state::OwedContinue {
                message_id: crate::ids::MessageId::new(),
                queued_at: ago(5),
                past_stop: false,
            }),
            ..SoftCompactMark::default()
        });
        let label = format!("compacting={compacting} owed={owed:?}");
        let sub = sub_agent_from_state(&child, epoch(), false, 1_800);
        assert_eq!(sub.compacting, expected, "{label}");
        let encoded = serde_json::to_value(&sub).unwrap();
        assert_eq!(
            encoded.get("compacting"),
            expected.then_some(&serde_json::Value::Bool(true)),
            "{label}"
        );
    }
}

#[test]
fn silent_native_child_is_labelled_and_recovers_on_a_fresh_heartbeat() {
    let parent = agent("claude", "root", AgentStatus::Idle, 0).worktree("/repo/main");
    let mut child = child_state("root", "child", AgentStatus::Running, 1_800);
    child.phase = TurnPhase::Reasoning;
    child.subagent_started_at = Some(ago(2_000));
    let heartbeat = AgentActivity {
        kind: child.kind.clone(),
        agent_id: child.agent_id.clone(),
        at: epoch(),
        tool_at: None,
        repeat: None,
        running_tool: None,
        running_tool_at: None,
    };
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let projected = &row(&snapshot, "root").sub_agents()[0];
    assert_eq!(projected.status, AgentStatus::Failed);
    assert!(projected.stalled);
    assert!(projected.provider_native);
    assert_eq!(projected.phase, TurnPhase::Idle);
    assert_eq!(projected.turn_error_label.as_deref(), Some("silent 30m"));
    assert_eq!(projected.elapsed_secs, Some(200));

    let recovered = snapshot.with_agent_activity(&[heartbeat]);
    let recovered = room_with_agent_panes(std::sync::Arc::unwrap_or_clone(recovered.agents));
    let projected = &row(&recovered, "root").sub_agents()[0];
    assert_eq!(projected.status, AgentStatus::Running);
    assert_eq!(projected.phase, TurnPhase::Reasoning);
    assert_eq!(projected.turn_error_label, None);
    assert!(!projected.stalled);
    assert_eq!(projected.elapsed_secs, Some(2_000));
}

#[test]
fn silent_launched_child_is_labelled_and_recovers_on_a_fresh_heartbeat() {
    let parent = agent("claude", "root", AgentStatus::Idle, 0).worktree("/repo/main");
    let mut child = child_state("root", "child", AgentStatus::Running, 1_920);
    child.launch_depth = Some(1);
    child.phase = TurnPhase::Reasoning;
    child.registered_at = Some(ago(2_000));
    let heartbeat = AgentActivity {
        kind: child.kind.clone(),
        agent_id: child.agent_id.clone(),
        at: epoch(),
        tool_at: None,
        repeat: None,
        running_tool: None,
        running_tool_at: None,
    };
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let projected = &row(&snapshot, "root").sub_agents()[0];
    assert_eq!(projected.status, AgentStatus::Failed);
    assert_eq!(projected.phase, TurnPhase::Idle);
    assert_eq!(projected.turn_error_label.as_deref(), Some("silent 32m"));
    assert_eq!(projected.elapsed_secs, Some(80));
    assert_eq!(serde_json::to_value(projected).unwrap()["stalled"], true);

    let recovered = snapshot.with_agent_activity(&[heartbeat]);
    let recovered = room_with_agent_panes(std::sync::Arc::unwrap_or_clone(recovered.agents));
    let projected = &row(&recovered, "root").sub_agents()[0];
    assert_eq!(projected.status, AgentStatus::Running);
    assert_eq!(projected.phase, TurnPhase::Reasoning);
    assert_eq!(projected.turn_error_label, None);
    assert!(
        serde_json::to_value(projected)
            .unwrap()
            .get("stalled")
            .is_none()
    );
}

#[test]
fn projected_subagent_quiet_since_tracks_wait_release_and_open_turn_request() {
    // Wait release later than last_activity projects quiet_since while keeping
    // last_activity raw.
    let mut released = child_state("root", "droid-child", AgentStatus::Running, 2_400);
    released.kind = AgentKind::new_unchecked("droid");
    released.launch_depth = Some(1);
    let release_at = ago(60);
    let mut released_ctx = crate::agents::AgentContext::new("droid", release_at);
    released_ctx.wait_released_at = Some(release_at);
    released.attach_context(Some(released_ctx));
    let projected = sub_agent_from_state(&released, epoch(), false, 1_800);
    assert_eq!(projected.quiet_since, Some(release_at));
    assert_eq!(projected.effective_quiet_since(), release_at);
    assert_eq!(projected.last_activity, ago(2_400));
    assert!(!projected.stalled);

    // Claude child with a recorded open-turn request projects quiet_since at
    // that request while keeping last_activity raw.
    let mut claude = child_state("root", "claude-child", AgentStatus::Running, 2_400);
    claude.launch_depth = Some(1);
    claude.turn_started_at = Some(ago(2_400));
    let request_at = ago(120);
    let mut claude_ctx = crate::agents::AgentContext::new("claude", request_at);
    claude_ctx.agent_version = Some("2.1.300".to_owned());
    claude_ctx.recorded_request_at = Some(request_at);
    claude.attach_context(Some(claude_ctx));
    let projected = sub_agent_from_state(&claude, epoch(), false, 1_800);
    assert_eq!(projected.quiet_since, Some(request_at));
    assert_eq!(projected.effective_quiet_since(), request_at);
    assert_eq!(projected.last_activity, ago(2_400));
    assert!(!projected.stalled);

    // Plain child with neither carries no quiet_since field and omits it on
    // the wire; an older wait_released_at likewise stays omitted.
    let mut plain = child_state("root", "plain-child", AgentStatus::Running, 60);
    plain.launch_depth = Some(1);
    let projected = sub_agent_from_state(&plain, epoch(), false, 1_800);
    assert_eq!(projected.quiet_since, None);
    assert_eq!(projected.effective_quiet_since(), ago(60));
    assert!(
        serde_json::to_value(&projected)
            .unwrap()
            .get("quiet_since")
            .is_none()
    );

    let mut older_release = plain;
    let mut older_ctx = crate::agents::AgentContext::new("droid", ago(300));
    older_ctx.wait_released_at = Some(ago(300));
    older_release.attach_context(Some(older_ctx));
    let projected = sub_agent_from_state(&older_release, epoch(), false, 1_800);
    assert_eq!(projected.quiet_since, None);
    assert_eq!(projected.effective_quiet_since(), ago(60));
}

#[test]
fn never_started_launched_child_uses_the_same_stall_label_and_window() {
    let parent = agent("claude", "root", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .active_ago(3_600)
        .in_pane("%1");
    let mut child = child_state("root", "child", AgentStatus::Idle, 119);
    child.launch_depth = Some(1);
    child.prompt = Some("gate the release".to_owned());
    let project = |child: AgentState| {
        let mut snapshot = room(vec![parent.clone(), child]);
        snapshot.attention.stalled_after_secs = std::num::NonZeroU32::new(120).unwrap();
        snapshot.with_live_panes(vec![pane("%1", "claude", "/repo/main")], None)
    };
    let snapshot = project(child.clone());
    let projected = &row(&snapshot, "root").sub_agents()[0];
    assert_eq!(projected.status, AgentStatus::Idle);
    assert!(!projected.stalled);
    assert_eq!(projected.turn_error_label, None);
    child.last_activity = ago(120);
    let snapshot = project(child);
    let projected = &row(&snapshot, "root").sub_agents()[0];
    assert_eq!(projected.status, AgentStatus::Failed);
    assert!(projected.stalled);
    assert_eq!(projected.turn_error_label.as_deref(), Some("silent 2m"));
    assert_eq!(
        row(&snapshot, "root").status(),
        Some(AgentStatus::Failed),
        "a silent child releases the parent's delegated turn"
    );
}

#[test]
fn child_stall_uses_the_configured_window_but_not_sleep_or_errors() {
    let parent = agent("claude", "root", AgentStatus::Idle, 0)
        .worktree("/repo/main")
        .in_pane("%1");
    let mut child = child_state("root", "child", AgentStatus::Running, 120);
    child.launch_depth = Some(1);
    let project = |child: AgentState| {
        let mut snapshot = room(vec![parent.clone(), child]);
        snapshot.attention.stalled_after_secs = std::num::NonZeroU32::new(120).unwrap();
        snapshot.with_live_panes(vec![pane("%1", "claude", "/repo/main")], None)
    };
    assert_eq!(
        row(&project(child.clone()), "root").sub_agents()[0].status,
        AgentStatus::Failed
    );
    child.last_activity = ago(119);
    assert_eq!(
        row(&project(child.clone()), "root").sub_agents()[0].status,
        AgentStatus::Running
    );
    child.last_activity = ago(3_600);
    for status in [AgentStatus::Idle, AgentStatus::Success] {
        let mut resting = child.clone();
        resting.status = status;
        resting.pending_waits.push(PendingWait {
            class: crate::agents::PendingWaitClass::Working,
            name: "wait-command".to_owned(),
            trigger: PendingWaitTrigger::Command {
                command: "cargo test".to_owned(),
                label: None,
            },
            armed_at: Some(ago(3_600)),
        });
        let snapshot = project(resting);
        let projected = &row(&snapshot, "root").sub_agents()[0];
        assert_eq!(projected.status, AgentStatus::Running);
        assert_eq!(projected.turn_error_label, None);
        assert!(
            serde_json::to_value(projected)
                .unwrap()
                .get("stalled")
                .is_none()
        );
    }
    for (child, status, label) in [
        (
            child.clone().paused_turn_error(0, "usage limit reached"),
            AgentStatus::Paused,
            "usage limit reached",
        ),
        (
            child.turn_error(0, "API error"),
            AgentStatus::Failed,
            "API error",
        ),
    ] {
        let snapshot = project(child);
        let projected = &row(&snapshot, "root").sub_agents()[0];
        assert_eq!(projected.status, status);
        assert_eq!(projected.turn_error_label.as_deref(), Some(label));
        assert!(
            serde_json::to_value(projected)
                .unwrap()
                .get("stalled")
                .is_none()
        );
    }
}

#[test]
fn launched_child_projects_displayed_status_and_label() {
    let mut child = child_state("root", "child", AgentStatus::Running, 5)
        .paused_turn_error(0, "usage limit reached");
    child.launch_depth = Some(1);
    child.phase = TurnPhase::Reasoning;
    let projected = sub_agent_from_state(&child, epoch(), false, 1_800);
    assert_eq!(projected.status, AgentStatus::Paused);
    assert_eq!(projected.phase, TurnPhase::Idle);
    assert_eq!(
        projected.turn_error_label.as_deref(),
        Some("usage limit reached")
    );

    child
        .context
        .as_mut()
        .unwrap()
        .turn_error
        .as_mut()
        .unwrap()
        .label = None;
    assert_eq!(
        sub_agent_from_state(&child, epoch(), false, 1_800)
            .turn_error_label
            .as_deref(),
        Some("rate limit")
    );
    child.last_activity = epoch();
    child
        .context
        .as_mut()
        .unwrap()
        .turn_error
        .as_mut()
        .unwrap()
        .at = ago(1);
    let projected = sub_agent_from_state(&child, epoch(), false, 1_800);
    assert_eq!(projected.status, AgentStatus::Running);
    assert_eq!(projected.phase, TurnPhase::Reasoning);
    assert_eq!(projected.turn_error_label, None);
}

#[test]
fn paused_child_parks_parent_card() {
    for status in [
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Running,
    ] {
        let parent = agent("claude", "root", status, 0).worktree("/repo/main");
        let child = launched_parked_child("child", "usage limit reached");
        let snapshot = room_with_agent_panes(vec![parent, child]);
        let row = row(&snapshot, "root");
        assert_eq!(row.status(), Some(AgentStatus::Paused));
        assert_eq!(row.phase(), TurnPhase::Idle);
        assert_eq!(row.turn_error_label(), Some("@child: usage limit reached"));
        assert_eq!(row.sub_agents()[0].status, AgentStatus::Paused);
        assert_eq!(row.sub_agents()[0].phase, TurnPhase::Idle);
        assert_eq!(
            row.sub_agents()[0].turn_error_label.as_deref(),
            Some("usage limit reached")
        );
        assert_eq!(snapshot.agents[0].status, status);
    }
}

fn launched_parked_child(id: &str, label: &str) -> AgentState {
    let mut child = child_state("root", id, AgentStatus::Running, 5).paused_turn_error(0, label);
    child.launch_depth = Some(1);
    child.name = Some(id.to_owned());
    child.registered_at = Some(ago(100));
    child
}

#[test]
fn a_child_gives_one_reason_on_its_line_to_needs_you_and_to_its_parent() {
    let limited = launched_parked_child("child", "provider parked");
    let mut waiting = limited.clone().settle(0, TurnSettleOutcome::NativeWait);
    waiting.description = Some("reviewing the diff".to_owned());
    let park = crate::agents::BudgetPark {
        cap_usd: 5.0,
        spend_usd: 5.5,
        window: crate::agents::BudgetWindow::Session,
        at: limited.last_activity,
        scope: crate::agents::BudgetScope::Agent,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    };
    let mut budget = limited;
    budget.budget_park = Some(park.clone());
    let park = park.label();
    let on_parent = format!("@child: {park}");

    for (child, line_label, reason, parent_label) in [
        (waiting, None, "reviewing the diff", None),
        (
            budget,
            Some(park.as_str()),
            park.as_str(),
            Some(on_parent.as_str()),
        ),
    ] {
        let parent = agent("claude", "root", AgentStatus::Idle, 0).worktree("/repo/main");
        let snapshot = room_with_agent_panes(vec![parent, child]);
        let parent_row = row(&snapshot, "root");
        let line = &parent_row.sub_agents()[0];
        assert_eq!(line.turn_error_label.as_deref(), line_label);
        for nested in [Some(line), None] {
            let needs = crate::store::snapshot::needs_you(
                rollup_agent(&snapshot, "child"),
                None,
                nested,
                &Default::default(),
                epoch(),
            )
            .expect("the child needs the user");
            assert_eq!(needs.reason.as_deref(), Some(reason));
        }
        assert_eq!(parent_row.turn_error_label(), parent_label);
    }
}

#[test]
fn resumed_or_ended_child_clears_parent_park() {
    let parent = agent("claude", "root", AgentStatus::Idle, 0).worktree("/repo/main");
    let child = launched_parked_child("child", "usage limit reached");
    let parked = room_with_agent_panes(vec![parent.clone(), child.clone()]);
    assert_eq!(row(&parked, "root").status(), Some(AgentStatus::Paused));
    let mut resumed = child.clone();
    resumed.last_activity = epoch();
    resumed
        .context
        .as_mut()
        .unwrap()
        .turn_error
        .as_mut()
        .unwrap()
        .at = ago(1);
    let resumed = room_with_agent_panes(vec![parent.clone(), resumed]);
    assert_eq!(row(&resumed, "root").status(), Some(AgentStatus::Running));
    assert_eq!(row(&resumed, "root").turn_error_label(), None);
    let mut ended = child;
    ended.ended_at = Some(epoch());
    ended.status = AgentStatus::Success;
    let ended = room_with_agent_panes(vec![parent, ended]);
    assert_eq!(row(&ended, "root").status(), Some(AgentStatus::Idle));
    assert_eq!(row(&ended, "root").turn_error_label(), None);
}

#[test]
fn parent_own_attention_outranks_child_park() {
    for (parent, status, label) in [
        (
            agent("claude", "root", AgentStatus::Waiting, 0),
            AgentStatus::Waiting,
            None,
        ),
        (
            agent("claude", "root", AgentStatus::Running, 0).turn_error(0, "own failure"),
            AgentStatus::Failed,
            Some("own failure"),
        ),
        (
            agent("claude", "root", AgentStatus::Running, 0)
                .overloaded_turn_error(0, "own overload"),
            AgentStatus::Paused,
            Some("own overload"),
        ),
    ] {
        let snapshot =
            room_with_agent_panes(vec![parent, launched_parked_child("child", "child limit")]);
        assert_eq!(row(&snapshot, "root").status(), Some(status));
        assert_eq!(row(&snapshot, "root").turn_error_label(), label);
    }
}

#[test]
fn dead_and_native_children_do_not_park_parent() {
    let parent = agent("claude", "root", AgentStatus::Idle, 0);
    let mut native = launched_parked_child("native", "limit");
    native.launch_depth = None;
    let native = room_with_agent_panes(vec![parent.clone(), native]);
    assert_eq!(row(&native, "root").status(), Some(AgentStatus::Running));
    assert_eq!(row(&native, "root").turn_error_label(), None);
    let dead = launched_parked_child("dead", "limit").turn_error(0, "dead turn");
    let dead = room_with_agent_panes(vec![parent, dead]);
    assert_eq!(row(&dead, "root").status(), Some(AgentStatus::Idle));
    assert_eq!(row(&dead, "root").turn_error_label(), None);
}

fn launched_waiting_child(id: &str) -> AgentState {
    let mut child = child_state("root", id, AgentStatus::Waiting, 5);
    child.launch_depth = Some(1);
    child.name = Some(id.to_owned());
    child.registered_at = Some(ago(100));
    child.waiting_since = Some(ago(5));
    child
}

fn launched_asking_child(id: &str) -> AgentState {
    let mut child = child_state("root", id, AgentStatus::Success, 5);
    child.launch_depth = Some(1);
    child.name = Some(id.to_owned());
    child.registered_at = Some(ago(100));
    child.raised_ask = Some(open_raised_ask("Ship now?", ago(5)));
    child
}

#[test]
fn waiting_child_turns_non_actionable_parent_to_waiting_with_mark() {
    let mut sleeping = agent("claude", "root", AgentStatus::Idle, 0).worktree("/repo/main");
    sleeping.pending_waits.push(crate::agents::PendingWait {
        name: "timer".to_owned(),
        class: crate::agents::PendingWaitClass::Sleeping,
        trigger: crate::agents::PendingWaitTrigger::Timer {
            due: epoch() + jiff::SignedDuration::from_secs(60),
            delay: None,
        },
        armed_at: Some(ago(10)),
    });
    let mut budget_parked = agent("claude", "root", AgentStatus::Running, 0).worktree("/repo/main");
    budget_parked.budget_park = Some(crate::agents::BudgetPark {
        cap_usd: 5.0,
        spend_usd: 5.5,
        window: crate::agents::BudgetWindow::Session,
        at: ago(10),
        scope: crate::agents::BudgetScope::Agent,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    });
    let parents: Vec<(&str, AgentState, AgentStatus)> = vec![
        (
            "idle",
            agent("claude", "root", AgentStatus::Idle, 0).worktree("/repo/main"),
            AgentStatus::Idle,
        ),
        (
            "success",
            agent("claude", "root", AgentStatus::Success, 0).worktree("/repo/main"),
            AgentStatus::Success,
        ),
        (
            "running",
            agent("claude", "root", AgentStatus::Running, 0).worktree("/repo/main"),
            AgentStatus::Running,
        ),
        (
            "paused_raw",
            agent("claude", "root", AgentStatus::Paused, 0).worktree("/repo/main"),
            AgentStatus::Paused,
        ),
        ("paused_budget", budget_parked, AgentStatus::Paused),
        (
            "paused_overload",
            agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .overloaded_turn_error(0, "own overload"),
            AgentStatus::Paused,
        ),
        (
            "sleeping_raw",
            agent("claude", "root", AgentStatus::Sleeping, 0).worktree("/repo/main"),
            AgentStatus::Sleeping,
        ),
        ("sleeping_wait", sleeping, AgentStatus::Sleeping),
    ];

    for (label, parent, resting_status) in parents {
        for (origin, child, expect_handle) in [
            ("launched", launched_waiting_child("scout"), "scout"),
            ("raised", launched_asking_child("asker"), "asker"),
            (
                "native",
                child_state("root", "native-1", AgentStatus::Waiting, 5),
                "Explore",
            ),
        ] {
            let raw_status = parent.status;
            let snapshot = room_with_agent_panes(vec![parent.clone(), child.clone()]);
            let parent_row = row(&snapshot, "root");
            assert_eq!(
                parent_row.status(),
                Some(AgentStatus::Waiting),
                "{label}/{origin}: waiting child turns parent to waiting"
            );
            assert_eq!(parent_row.phase(), TurnPhase::Idle, "{label}/{origin}");
            let mark = parent_row
                .delegated_wait()
                .unwrap_or_else(|| panic!("{label}/{origin}: expected delegated_wait mark"));
            assert_eq!(mark.handle, expect_handle, "{label}/{origin}");
            assert_eq!(
                mark.pane.is_some(),
                origin != "native",
                "{label}/{origin}: launched carries child pane, native does not"
            );
            if origin == "raised" {
                assert_eq!(mark.detail.as_deref(), Some("Ship now?"), "{label}");
                let line = parent_row
                    .as_agent()
                    .unwrap()
                    .sub_agents
                    .iter()
                    .find(|line| line.id == "asker");
                assert_eq!(
                    line.map(|line| line.status),
                    Some(AgentStatus::Waiting),
                    "{label}"
                );
            }
            assert_eq!(snapshot.agents[0].status, raw_status, "{label}/{origin}");

            // Once the last waiting child stops, the parent returns to its own ladder status
            // without a delegated_wait mark.
            let mut finished = child;
            finished.status = AgentStatus::Success;
            finished.waiting_since = None;
            finished.ended_at = Some(epoch());
            let settled = room_with_agent_panes(vec![parent.clone(), finished]);
            let settled_row = row(&settled, "root");
            assert_eq!(
                settled_row.status(),
                Some(resting_status),
                "{label}/{origin}: returns to own status once waiting child stops"
            );
            assert_eq!(
                settled_row.delegated_wait(),
                None,
                "{label}/{origin}: mark clears once waiting child stops"
            );
        }
    }
}

#[test]
fn parent_own_waiting_or_failed_outranks_waiting_child() {
    let mut alert_parent = agent("claude", "root", AgentStatus::Idle, 0);
    alert_parent.alert = Some(crate::agents::state::CardAlert {
        text: "manual alert".to_owned(),
        raised_at: ago(2),
        raised_by: None,
    });
    let mut raised_parent = agent("claude", "root", AgentStatus::Idle, 0);
    raised_parent.raised_ask = Some(crate::agents::state::RaisedAsk {
        ask_id: crate::ids::AskId::new(),
        state: crate::agents::state::RaisedAskState::Open,
        raised_at: ago(2),
        basis_at: ago(2),
        opened_at: Some(ago(2)),
        raised_by: None,
        text: Some("Parent question?".to_owned()),
        brief: None,
    });
    let mut native_wait_parent = agent("claude", "root", AgentStatus::Running, 20);
    let mut ctx = crate::agents::AgentContext::new("claude", ago(2));
    ctx.settle = Some(crate::agents::TurnSettle::new(
        ago(2),
        crate::agents::TurnSettleOutcome::NativeWait,
    ));
    native_wait_parent.context = Some(ctx);

    for (label, parent, expected) in [
        (
            "own_waiting",
            agent("claude", "root", AgentStatus::Waiting, 0),
            AgentStatus::Waiting,
        ),
        ("own_native_wait", native_wait_parent, AgentStatus::Waiting),
        ("own_raised_ask", raised_parent, AgentStatus::Waiting),
        (
            "own_failed_raw",
            agent("claude", "root", AgentStatus::Failed, 0),
            AgentStatus::Failed,
        ),
        (
            "own_failed_error",
            agent("claude", "root", AgentStatus::Running, 0).turn_error(0, "own failure"),
            AgentStatus::Failed,
        ),
        ("own_alert", alert_parent, AgentStatus::Failed),
    ] {
        let snapshot = room_with_agent_panes(vec![parent, launched_waiting_child("scout")]);
        let parent_row = row(&snapshot, "root");
        assert_eq!(parent_row.status(), Some(expected), "{label}");
        assert_eq!(
            parent_row.delegated_wait(),
            None,
            "{label}: own waiting/failed must carry no delegated_wait mark"
        );
    }
}

#[test]
fn waiting_child_beats_delegated_park_including_spent_park() {
    let parent = agent("claude", "root", AgentStatus::Idle, 0).worktree("/repo/main");
    let paused_park = launched_parked_child("parked", "usage limit reached");
    let mut waiting = launched_waiting_child("scout");
    waiting.registered_at = Some(ago(50));

    // Case 1: waiting child beats a paused delegated park.
    let snapshot =
        room_with_agent_panes(vec![parent.clone(), paused_park.clone(), waiting.clone()]);
    let parent_row = row(&snapshot, "root");
    assert_eq!(parent_row.status(), Some(AgentStatus::Waiting));
    assert_eq!(parent_row.turn_error_label(), None);
    assert_eq!(
        parent_row.delegated_wait().map(|w| w.handle.as_str()),
        Some("scout")
    );

    // Case 2: waiting child beats a spent (demoted to Failed) delegated park.
    let exhausted = BTreeSet::from([(paused_park.kind.clone(), paused_park.agent_id.clone())]);
    let demotion = crate::agents::ParkDemotion::new(&BTreeMap::new(), exhausted, epoch());
    let snapshot = room(vec![parent.clone(), paused_park, waiting]);
    let groups =
        snapshot.build_worktree_groups(vec![row_from_agent(&parent, epoch())], &demotion, &[], &[]);
    let parent_row = &groups[0].rows[0];
    assert_eq!(
        parent_row.sub_agents()[0].status,
        AgentStatus::Failed,
        "confirm the parked child itself demoted to Failed"
    );
    assert_eq!(parent_row.status(), Some(AgentStatus::Waiting));
    assert_eq!(parent_row.turn_error_label(), None);
    assert_eq!(
        parent_row.delegated_wait().map(|w| w.handle.as_str()),
        Some("scout")
    );
}

#[test]
fn several_waiting_children_mark_first_in_registration_order_then_hand_over() {
    let parent = agent("claude", "root", AgentStatus::Idle, 0);
    let mut first = launched_waiting_child("alpha");
    first.registered_at = Some(ago(100));
    let mut second = launched_waiting_child("beta");
    second.registered_at = Some(ago(50));

    let snapshot = room_with_agent_panes(vec![parent.clone(), second.clone(), first.clone()]);
    let parent_row = row(&snapshot, "root");
    assert_eq!(parent_row.status(), Some(AgentStatus::Waiting));
    assert_eq!(
        parent_row.delegated_wait().map(|w| w.handle.as_str()),
        Some("alpha")
    );

    first.status = AgentStatus::Running;
    first.waiting_since = None;
    let handed = room_with_agent_panes(vec![parent.clone(), second.clone(), first.clone()]);
    let handed_row = row(&handed, "root");
    assert_eq!(handed_row.status(), Some(AgentStatus::Waiting));
    assert_eq!(
        handed_row.delegated_wait().map(|w| w.handle.as_str()),
        Some("beta")
    );

    second.status = AgentStatus::Success;
    second.waiting_since = None;
    second.ended_at = Some(epoch());
    let done = room_with_agent_panes(vec![parent, second, first]);
    let done_row = row(&done, "root");
    assert_eq!(done_row.status(), Some(AgentStatus::Running));
    assert_eq!(done_row.delegated_wait(), None);
}

#[test]
fn delegated_park_prefers_spawn_order_and_outranks_running_sibling() {
    let parent = agent("claude", "root", AgentStatus::Idle, 0);
    let first = launched_parked_child("a", "first limit");
    let mut later = launched_parked_child("b", "later limit");
    later.registered_at = Some(ago(50));
    let running = child_state("root", "running", AgentStatus::Running, 0);
    for children in [
        vec![later.clone(), first.clone()],
        vec![first.clone(), later],
        vec![first, running],
    ] {
        let snapshot = room_with_agent_panes([vec![parent.clone()], children].concat());
        assert_eq!(row(&snapshot, "root").status(), Some(AgentStatus::Paused));
        assert_eq!(
            row(&snapshot, "root").turn_error_label(),
            Some("@a: first limit")
        );
    }
}

#[test]
fn delegated_park_breaks_registration_ties_by_id_and_uses_type_fallback() {
    let parent = agent("claude", "root", AgentStatus::Idle, 0);
    let mut first = launched_parked_child("a", "first limit");
    first.name = None;
    first.profile = Some("review".to_owned());
    let second = launched_parked_child("b", "second limit");
    let snapshot = room_with_agent_panes(vec![parent, second, first]);
    assert_eq!(row(&snapshot, "root").status(), Some(AgentStatus::Paused));
    assert_eq!(
        row(&snapshot, "root").turn_error_label(),
        Some("@review: first limit")
    );
}

#[test]
fn exhausted_child_demotes_entry_and_parent_before_paused_sibling() {
    let parent = agent("claude", "root", AgentStatus::Idle, 0);
    let first = launched_parked_child("first", "first limit");
    let mut spent = launched_parked_child("spent", "spent limit");
    spent.registered_at = Some(ago(50));
    let exhausted = BTreeSet::from([(spent.kind.clone(), spent.agent_id.clone())]);
    let snapshot = room(vec![parent.clone(), first, spent]);
    let demotion = crate::agents::ParkDemotion::new(&BTreeMap::new(), exhausted, epoch());
    let groups =
        snapshot.build_worktree_groups(vec![row_from_agent(&parent, epoch())], &demotion, &[], &[]);
    let row = &groups[0].rows[0];
    assert_eq!(row.status(), Some(AgentStatus::Failed));
    assert_eq!(row.turn_error_label(), Some("@spent: spent limit"));
    assert_eq!(row.sub_agents()[1].status, AgentStatus::Failed);
    assert_eq!(
        row.sub_agents()[1].turn_error_label.as_deref(),
        Some("spent limit")
    );
}

#[test]
fn reset_child_login_demotes_entry_and_parent() {
    let parent = agent("claude", "root", AgentStatus::Idle, 0);
    let mut child = launched_parked_child("child", "usage limit reached");
    child.login = Some("work".parse().unwrap());
    let capacities = BTreeMap::from([(
        child.login_key(),
        crate::agents::ProviderCapacity::from_windows(vec![RateLimitWindow {
            used_percentage: Some(100),
            resets_at: Some(ago(1)),
            ..Default::default()
        }]),
    )]);
    let snapshot = room_with_agent_panes_and_capacities(vec![parent, child], capacities);
    let row = row(&snapshot, "root");
    assert_eq!(row.status(), Some(AgentStatus::Failed));
    assert_eq!(row.turn_error_label(), Some("@child: usage limit reached"));
    assert_eq!(row.sub_agents()[0].status, AgentStatus::Failed);
    assert_eq!(
        row.sub_agents()[0].turn_error_label.as_deref(),
        Some("usage limit reached")
    );
}

#[test]
fn displayed_errors_and_ended_children_keep_raw_projection() {
    let mut child = child_state("root", "child", AgentStatus::Running, 5)
        .paused_turn_error(0, "usage limit reached");
    child.phase = TurnPhase::Reasoning;
    for ended in [false, true] {
        if ended {
            child.launch_depth = Some(1);
            child.ended_at = Some(epoch());
            child.last_activity = ago(2_000);
        }
        let projected = sub_agent_from_state(&child, epoch(), false, 1_800);
        assert_eq!(projected.status, AgentStatus::Running);
        assert_eq!(projected.phase, TurnPhase::Reasoning);
        assert_eq!(projected.turn_error_label, None);
    }
}

#[test]
fn displayed_child_failure_freezes_runtime_at_last_activity() {
    let mut child =
        child_state("root", "child", AgentStatus::Running, 60).turn_error(0, "API error");
    child.launch_depth = Some(1);
    child.subagent_started_at = Some(ago(600));
    let projected = sub_agent_from_state(&child, epoch(), false, 1_800);
    assert_eq!(projected.status, AgentStatus::Failed);
    assert_eq!(projected.elapsed_secs, Some(540));
    assert!(!projected.stalled);
}

#[test]
fn sub_agent_projection_carries_enrichment_and_freezes_finished_elapsed() {
    let now = epoch();
    let started = ago(100);

    // Running: elapsed counts to `now` (100s), enrichment projects through.
    let mut running = child_state("sess-root", "child-1", AgentStatus::Running, 5);
    running.phase = TurnPhase::Reasoning;
    running.subagent_description = Some("locate the render seam".to_owned());
    running.subagent_started_at = Some(started);
    running.subagent_cost_usd = Some(0.42);
    running
        .usage
        .set_call_split(Some(400), Some(2_000), Some(10_000), Some(99));
    running.model = Some("claude-opus-4-8".to_owned());
    running.effort = Some("high".to_owned());
    let sub = sub_agent_from_state(&running, now, false, 1_800);
    assert_eq!(sub.phase, TurnPhase::Reasoning);
    assert_eq!(sub.description.as_deref(), Some("locate the render seam"));
    assert_eq!(sub.tokens, Some(SubAgentTokens::Window(12_400)));
    assert_eq!(sub.cost_usd, Some(0.42));
    assert_eq!(sub.elapsed_secs, Some(100));
    assert_eq!(sub.model.as_deref(), Some("claude-opus-4-8"));
    assert_eq!(sub.effort.as_deref(), Some("high"));

    // Finished: elapsed freezes at `last_activity` (40s after start), never `now`.
    let mut finished = child_state("sess-root", "child-2", AgentStatus::Success, 0);
    finished.last_activity = ago(60);
    finished.subagent_started_at = Some(started);
    let sub = sub_agent_from_state(&finished, now, false, 1_800);
    assert_eq!(sub.elapsed_secs, Some(40));

    finished.pending_waits.push(PendingWait {
        class: crate::agents::PendingWaitClass::Working,
        name: "wait-command".to_owned(),
        trigger: PendingWaitTrigger::Command {
            command: "cargo test".to_owned(),
            label: None,
        },
        armed_at: Some(ago(60)),
    });
    let sub = sub_agent_from_state(&finished, now, false, 1_800);
    assert_eq!(sub.status, AgentStatus::Running);
    assert_eq!(sub.elapsed_secs, Some(40));
    assert_eq!(finished.status, AgentStatus::Success);
    finished.pending_waits.clear();
    assert_eq!(
        sub_agent_from_state(&finished, now, false, 1_800).status,
        AgentStatus::Success
    );

    // Codex has no statusline start time, so registration supplies elapsed.
    let mut bare = child_state("sess-root", "child-3", AgentStatus::Running, 5);
    bare.registered_at = Some(ago(5));
    bare.description = Some("adapter task description".to_owned());
    let sub = sub_agent_from_state(&bare, now, false, 1_800);
    assert_eq!(sub.phase, TurnPhase::Idle);
    assert_eq!(sub.description.as_deref(), Some("adapter task description"));
    assert_eq!(sub.tokens, None);
    assert_eq!(sub.cost_usd, None);
    assert_eq!(sub.elapsed_secs, Some(5));
    assert_eq!(sub.model, None);
    assert_eq!(sub.effort, None);

    let mut named = child_state("sess-root", "child-4", AgentStatus::Running, 5);
    named.name = Some("Atlas".to_owned());
    named.name_explicit = true;
    named.task = Some("research/explore_hooks".to_owned());
    let sub = sub_agent_from_state(&named, now, false, 1_800);
    assert_eq!(sub.name, "Atlas");
    assert_eq!(sub.petname, None);
    assert_eq!(sub.task.as_deref(), Some("research/explore_hooks"));
}

#[test]
fn sub_agent_projection_freezes_at_finish_and_carries_the_first_prompt() {
    let mut child = child_state("root", "child", AgentStatus::Success, 5);
    child.subagent_started_at = Some(ago(100));
    child.first_prompt = Some("audit the trust hash".to_owned());
    let mut wire = serde_json::to_value(child).unwrap();
    wire["finished_at"] = serde_json::json!(ago(60));
    let child = serde_json::from_value(wire).unwrap();
    let projected = sub_agent_from_state(&child, epoch(), false, 1_800);
    assert_eq!(projected.elapsed_secs, Some(40));
    let wire = serde_json::to_value(projected).unwrap();
    assert_eq!(wire["finished_at"], serde_json::json!(ago(60)));
    assert_eq!(wire["first_prompt"], "audit the trust hash");
}

#[test]
fn launched_child_projects_profile_cost_and_lifetime_delegated_spend() {
    let mut parent = agent("claude", "root", AgentStatus::Running, 100);
    parent.turn_started_at = Some(ago(30));
    parent.user_turn_started_at = parent.turn_started_at;
    let mut child = agent("codex", "child", AgentStatus::Success, 0);
    child.name = Some("helper".to_owned());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.profile = Some("explorer".to_owned());
    child.last_activity = ago(60);
    child.ended_at = Some(ago(60));
    let mut context = crate::agents::AgentContext::new("codex", epoch());
    context.cost = Some(crate::agents::AgentCost {
        total_cost_usd: Some(0.42),
        ..crate::agents::AgentCost::default()
    });
    child.context = Some(context);

    let projected = sub_agent_from_state(&child, epoch(), true, 1_800);
    assert!(projected.prior_turn);
    assert_eq!(projected.name, "explorer");
    assert_eq!(projected.petname.as_deref(), Some("helper"));
    assert_eq!(projected.profile.as_deref(), Some("explorer"));
    assert_eq!(projected.cost_usd, Some(0.42));

    let mut bare = child.clone();
    bare.profile = None;
    assert_eq!(
        sub_agent_from_state(&bare, epoch(), true, 1_800).name,
        "codex"
    );

    let mut native = child_state("root", "native", AgentStatus::Success, 5);
    native.subagent_cost_usd = Some(0.25);
    let mut rows = vec![row_from_agent(&parent, epoch())];
    attach_sub_agents(&mut rows, &[parent, child, native], epoch());
    let card = rows[0].as_agent().expect("parent card");
    assert!(
        card.sub_agents
            .iter()
            .any(|child| child.id == "child" && child.prior_turn)
    );
    assert!(card.current_sub_agents().all(|child| child.id != "child"));
    let child_cost: f64 = card
        .sub_agents
        .iter()
        .filter_map(|child| child.cost_usd)
        .sum();
    assert!((child_cost - 0.67).abs() < 1e-9);
    assert_eq!(card.delegated_cost_usd, Some(0.42));
}

#[test]
fn child_tokens_prefer_window_then_session_then_run_total_never_bare_total() {
    let project_with_usage = |usage: serde_json::Value, with_session: bool| {
        let mut child = agent("codex", "child", AgentStatus::Running, 0);
        child.parent_agent_id = Some("root".into());
        child.launch_depth = Some(1);
        child.usage = serde_json::from_value(usage).unwrap();
        if with_session {
            let mut context = crate::agents::AgentContext::new("codex", epoch());
            context.tokens = Some(
                crate::agents::AgentTokenUsage::default().with_session_usage(Some(
                    crate::agents::AgentSessionUsage {
                        input_tokens: Some(30_000),
                        output_tokens: Some(5_000),
                        cache_creation_input_tokens: Some(2_000),
                        cache_read_input_tokens: Some(200_000),
                        ..crate::agents::AgentSessionUsage::default()
                    },
                )),
            );
            child.context = Some(context);
        }
        sub_agent_from_state(&child, epoch(), false, 1_800).tokens
    };

    let actual = [
        project_with_usage(
            serde_json::json!({
                "total_tokens": 12_000,
                "fresh_input_tokens": 3_000,
                "run_total_tokens": 22_116,
            }),
            true,
        ),
        project_with_usage(
            serde_json::json!({
                "total_tokens": 12_000,
                "run_total_tokens": 22_116,
            }),
            true,
        ),
        project_with_usage(
            serde_json::json!({
                "total_tokens": 12_000,
                "run_total_tokens": 22_116,
            }),
            false,
        ),
        project_with_usage(serde_json::json!({ "total_tokens": 12_000 }), false),
        project_with_usage(
            serde_json::json!({
                "total_tokens": 12_000,
                "fresh_input_tokens": 0,
            }),
            false,
        ),
        project_with_usage(
            serde_json::json!({
                "total_tokens": 12_000,
                "run_total_tokens": 0,
            }),
            false,
        ),
        project_with_usage(
            serde_json::json!({
                "total_tokens": 12_000,
                "fresh_input_tokens": 0,
                "run_total_tokens": 42,
            }),
            false,
        ),
    ];
    assert_eq!(
        actual,
        [
            Some(SubAgentTokens::Window(3_000)),
            Some(SubAgentTokens::Total(37_000)),
            Some(SubAgentTokens::Total(22_116)),
            None,
            None,
            None,
            Some(SubAgentTokens::Total(42)),
        ]
    );
}

#[test]
fn child_context_window_uses_only_reported_window_occupancy() {
    let mut child = agent("claude", "child", AgentStatus::Running, 0);
    child.usage.set_call_split(Some(190_000), None, None, None);
    assert!(child.context_window().is_some(), "kind has a default");
    for (sidecar, usage, window_tokens, expected) in [
        (None, None, true, None),
        (None, Some(200_000), true, Some(200_000)),
        (Some(1_000_000), Some(200_000), true, Some(1_000_000)),
        (Some(0), Some(200_000), true, Some(0)),
        (Some(200_000), Some(200_000), false, None),
    ] {
        let mut context = crate::agents::AgentContext::new("claude", epoch());
        context.tokens =
            Some(crate::agents::AgentTokenUsage::default().with_context_window(sidecar));
        child.context = Some(context);
        child.usage.context_window = usage;
        if window_tokens {
            child.usage.set_call_split(Some(190_000), None, None, None);
        } else {
            child.usage.clear_reading();
        }
        child.usage.run_total_tokens = Some(250_000);
        let projected = sub_agent_from_state(&child, epoch(), false, 1_800);
        let value = serde_json::to_value(projected).unwrap();
        assert_eq!(value.get("context_window").is_some(), expected.is_some());
        assert_eq!(value["context_window"], serde_json::json!(expected));
    }
}

#[test]
fn live_descendant_projects_clean_resting_parents_to_delegating_running() {
    for status in [
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Running,
    ] {
        let parent = agent("codex", "sess-root", status, 100).worktree("/repo/main");
        let mut child = child_state("sess-root", "child-1", AgentStatus::Running, 5);
        child.kind = AgentKind::new_unchecked("codex");
        let snapshot = room_with_agent_panes(vec![parent, child]);
        assert_eq!(
            row(&snapshot, "sess-root").status(),
            Some(AgentStatus::Running)
        );
    }

    let parent = agent("codex", "sess-root", AgentStatus::Success, 100).worktree("/repo/main");
    let mut child = child_state("sess-root", "child-1", AgentStatus::Success, 5);
    child.kind = AgentKind::new_unchecked("codex");
    let snapshot = room_with_agent_panes(vec![parent, child]);
    assert_eq!(
        row(&snapshot, "sess-root").status(),
        Some(AgentStatus::Success),
        "the durable resting state returns after the final child stops"
    );
}

#[test]
fn sub_agent_retention_tracks_the_parent_turn_boundary() {
    for (label, parent_turn_started_secs, child_status, child_secs, expect_kept) in [
        (
            "finished child becomes prior once parent starts next turn",
            30,
            AgentStatus::Success,
            60,
            true,
        ),
        (
            "running child of current turn is kept",
            90,
            AgentStatus::Running,
            30,
            true,
        ),
        (
            "running child from past turn is reaped",
            30,
            AgentStatus::Running,
            60,
            false,
        ),
        (
            "finished child of current turn is kept",
            90,
            AgentStatus::Success,
            30,
            true,
        ),
        (
            "finished child of known same turn survives ghost ttl",
            GHOST_SESSION_TTL_SECS + 20,
            AgentStatus::Success,
            GHOST_SESSION_TTL_SECS + 10,
            true,
        ),
    ] {
        let mut parent = agent("claude", "sess-root", AgentStatus::Running, 100);
        parent.turn_started_at = Some(ago(parent_turn_started_secs));
        parent.user_turn_started_at = parent.turn_started_at;
        let child = child_state("sess-root", "child-1", child_status, child_secs);
        let mut rows = vec![row_from_agent(&parent, epoch())];
        attach_sub_agents(&mut rows, &[parent.clone(), child], epoch());
        assert_eq!(!rows[0].sub_agents().is_empty(), expect_kept, "{label}");
        let card = rows[0].as_agent().expect("parent card");
        assert_eq!(card.user_turn_started_at, parent.user_turn_started_at);
        if let Some(child) = card.sub_agents.first() {
            assert_eq!(
                child.prior_turn,
                child_secs > parent_turn_started_secs,
                "{label}"
            );
        }
    }
}

#[test]
fn launched_cross_kind_child_nests_without_losing_its_pane() {
    let parent = agent("claude", "root", AgentStatus::Running, 10)
        .worktree("/repo/main")
        .in_pane("%root");
    let mut child = agent("codex", "child", AgentStatus::Running, 20)
        .worktree("/repo/main")
        .in_pane("%child");
    child.name = Some("helper".to_owned());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);

    let snapshot = room_with_agent_panes(vec![parent, child]);

    assert_eq!(rows(&snapshot).len(), 1);
    assert_eq!(snapshot.agent_panes.len(), 2);
    let children = row(&snapshot, "root").sub_agents();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, "child");
    assert_eq!(children[0].name, "codex");
    assert!(snapshot.agent_panes.iter().any(|pane| {
        pane.agent_id
            .as_ref()
            .is_some_and(|agent_id| agent_id == "child")
            && pane.pane_id.raw() == "%child"
    }));
    let target = crate::address::resolve_targets(
        &snapshot,
        "@helper",
        None,
        &crate::address::AddressContext {
            channel: None,
            origin: crate::address::ChannelOrigin::Stamped,
        },
    )
    .expect("launched child remains addressable");
    assert_eq!(target.len(), 1);
    assert_eq!(target[0].pane_id.raw(), "%child");
}

#[test]
fn launched_child_nests_under_the_rendered_parent_launch() {
    let mut parent = agent("claude", "NEW", AgentStatus::Success, 20)
        .worktree("/repo/main")
        .in_pane("%root");
    parent.launch_id = Some("L".into());
    let mut child = agent("codex", "child", AgentStatus::Running, 30)
        .worktree("/repo/main")
        .in_pane("%child");
    child.parent_agent_id = Some("L".into());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);

    for keep_live_predecessor in [false, true] {
        let mut agents = Vec::new();
        if keep_live_predecessor {
            let mut old = agent("claude", "OLD", AgentStatus::Success, 10)
                .worktree("/repo/main")
                .in_pane("%root");
            old.launch_id = parent.launch_id.clone();
            agents.push(old);
        }
        agents.extend([parent.clone(), child.clone()]);
        let snapshot = room(agents).with_live_panes(
            vec![
                pane("%root", "claude", "/repo/main"),
                pane("%child", "codex", "/repo/main"),
            ],
            None,
        );
        if keep_live_predecessor {
            assert!(rollup_agent(&snapshot, "OLD").ended_at.is_none());
        }
        assert_eq!(rows(&snapshot).len(), 1);
        assert_eq!(row(&snapshot, "NEW").sub_agents()[0].id, "child");
        assert_eq!(row(&snapshot, "NEW").status(), Some(AgentStatus::Running));
        assert_eq!(snapshot.agent_panes.len(), 2);
        assert!(snapshot.agent_panes.iter().any(|pane| {
            pane.agent_id.as_ref() == Some(&child.agent_id) && pane.pane_id.raw() == "%child"
        }));
    }

    let orphan = room_with_agent_panes(vec![child]);
    assert_eq!(rows(&orphan).len(), 1);
    assert_eq!(
        row(&orphan, "child").pane.as_ref().unwrap().pane_id.raw(),
        "%child"
    );
}

#[test]
fn mixed_children_attach_to_rendered_successor_not_live_predecessor() {
    let mut old = agent("claude", "OLD", AgentStatus::Success, 10);
    old.launch_id = Some("L".into());
    let mut parent = agent("claude", "NEW", AgentStatus::Success, 20);
    parent.launch_id = old.launch_id.clone();
    parent.turn_started_at = Some(ago(30));
    parent.user_turn_started_at = parent.turn_started_at;
    let mut child = agent("codex", "launched", AgentStatus::Success, 30);
    child.parent_agent_id = Some("L".into());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.last_activity = ago(5);
    let mut context = crate::agents::AgentContext::new("codex", epoch());
    context.cost = Some(crate::agents::AgentCost {
        total_cost_usd: Some(0.5),
        ..crate::agents::AgentCost::default()
    });
    child.context = Some(context);
    let mut native = child_state("NEW", "native", AgentStatus::Success, 5);
    native.subagent_cost_usd = Some(0.25);
    let old_native = child_state("OLD", "old-native", AgentStatus::Running, 5);

    let agents = [old, parent.clone(), child, native, old_native];
    assert!(agents.iter().all(|agent| agent.ended_at.is_none()));
    let mut rows = vec![row_from_agent(&parent, epoch())];
    attach_sub_agents(&mut rows, &agents, epoch());
    let card = rows[0].as_agent().expect("rendered successor");
    assert_eq!(card.sub_agents.len(), 2);
    assert!(card.sub_agents.iter().any(|child| child.id == "launched"));
    assert!(card.sub_agents.iter().any(|child| child.id == "native"));
    let child_cost: f64 = card
        .sub_agents
        .iter()
        .filter_map(|child| child.cost_usd)
        .sum();
    assert!((child_cost - 0.75).abs() < 1e-9);
    assert_eq!(card.delegated_cost_usd, Some(0.5));
}

#[test]
fn host_pane_reap_drops_launch_linked_children_but_not_other_launches() {
    let mut parent = agent("claude", "NEW", AgentStatus::Success, 20).in_pane("%host");
    parent.launch_id = Some("L".into());
    let mut child = agent("codex", "launched", AgentStatus::Running, 30);
    child.parent_agent_id = Some("L".into());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    let native = child_state("NEW", "native", AgentStatus::Running, 5);
    let mut unrelated = child.clone();
    unrelated.agent_id = "unrelated".into();
    unrelated.parent_agent_id = Some("M".into());
    let mut snapshot = room(vec![parent, child, native, unrelated.clone()]);
    let panes = [pane(
        "%host",
        "claude remote-control --spawn worktree",
        "/repo/main",
    )];
    snapshot.reap_runtime(crate::store::snapshot::view::RuntimeReapInputs {
        daemon_pids: &BTreeSet::new(),
        loaded: None,
        frame_panes: Some(&panes),
        exclude_pane: None,
    });
    assert_eq!(*snapshot.agents, vec![unrelated]);
}

#[test]
fn host_pane_reap_keeps_children_with_a_live_parent_launch_sibling() {
    for (kind, ended, keeps_child) in [
        ("claude", false, true),
        ("claude", true, false),
        ("codex", false, true),
    ] {
        let mut parent = agent("claude", "OLD", AgentStatus::Running, 20).in_pane("%host");
        parent.launch_id = Some("L".into());
        let mut sibling = agent(kind, "NEW", AgentStatus::Running, 10).in_pane("%work");
        sibling.launch_id = parent.launch_id.clone();
        sibling.ended_at = ended.then(|| ago(5));
        let mut child = agent("codex", "launched", AgentStatus::Running, 5);
        child.parent_agent_id = parent.launch_id.clone();
        child.parent_agent_kind = Some(parent.kind.clone());
        child.launch_depth = Some(1);
        let native = child_state("OLD", "native", AgentStatus::Running, 5);
        let mut snapshot = room(vec![parent, sibling.clone(), child, native]);
        let panes = [
            pane(
                "%host",
                "claude remote-control --spawn worktree",
                "/repo/main",
            ),
            pane("%work", kind, "/repo/main"),
        ];
        snapshot.reap_runtime(crate::store::snapshot::view::RuntimeReapInputs {
            daemon_pids: &BTreeSet::new(),
            loaded: None,
            frame_panes: Some(&panes),
            exclude_pane: None,
        });
        let ids = snapshot
            .agents
            .iter()
            .map(|agent| agent.agent_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            if keeps_child {
                vec!["NEW", "launched"]
            } else {
                vec!["NEW"]
            },
            "sibling kind={kind}, ended={ended}"
        );
        if keeps_child {
            let mut rows = vec![row_from_agent(&sibling, epoch())];
            attach_sub_agents(&mut rows, &snapshot.agents, epoch());
            assert_eq!(rows[0].sub_agents().len(), 1);
            assert_eq!(rows[0].sub_agents()[0].id, "launched");
        }
    }
}

fn fold_event(
    secs: u64,
    source: &str,
    event_type: &str,
    params: serde_json::Value,
) -> crate::store::event::EventEnvelope {
    let mut event = crate::store::event::EventEnvelope::new(
        workspace(),
        "session",
        source,
        "agent-hook",
        event_type,
        params,
    );
    event.timestamp = epoch() + std::time::Duration::from_secs(secs);
    event
}

fn project_folded_parent(
    events: &[crate::store::event::EventEnvelope],
    now: jiff::Timestamp,
) -> SidebarRow {
    let states = reduce_agent_states(events);
    let parent = states
        .iter()
        .find(|agent| agent.agent_id == "root")
        .expect("parent state")
        .clone();
    let mut rows = vec![row_from_agent(&parent, now)];
    attach_sub_agents(&mut rows, &states, now);
    rows.remove(0)
}

#[test]
fn launched_child_stays_while_live_and_retires_at_the_parents_next_turn() {
    let at = |secs: u64| epoch() + std::time::Duration::from_secs(secs);
    let mut events = vec![
        fold_event(
            0,
            "claude",
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "root",
                "pane_id": "tmux:%parent",
                "worktree_path": "/repo/main",
                "signal": { "signal": "registered" },
            }),
        ),
        fold_event(
            10,
            "claude",
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "root",
                "prompt": "round 1",
                "signal": { "signal": "turn_started" },
            }),
        ),
        fold_event(
            11,
            "codex",
            "agent.launched",
            serde_json::json!({
                "agent_id": "child",
                "agent_name": "child",
                "state": "bound",
                "pane_id": "tmux:%child",
                "worktree_path": "/repo/main",
                "parent_agent_id": "root",
                "parent_agent_kind": "claude",
                "launch_depth": 2,
                "prompt": "check the build",
            }),
        ),
        fold_event(
            12,
            "codex",
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "child",
                "signal": { "signal": "registered" },
            }),
        ),
    ];

    // A prompted child that has only launched and registered has not opened its
    // first turn yet; a parent prompt must treat it as working and keep it current.
    events.push(fold_event(
        15,
        "claude",
        "agent.lifecycle",
        serde_json::json!({
            "agent_id": "root",
            "prompt": "round 2",
            "signal": { "signal": "turn_started" },
        }),
    ));
    let row = project_folded_parent(&events, at(15));
    assert_eq!(row.sub_agents().len(), 1);
    assert!(
        !row.sub_agents()[0].prior_turn,
        "a prompted child whose first turn never started must not fold at a parent prompt"
    );

    // Once working, the child stays current across the parent's next prompt.
    events.push(fold_event(
        16,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "agent_id": "child",
            "signal": { "signal": "turn_started" },
        }),
    ));
    events.push(fold_event(
        20,
        "claude",
        "agent.lifecycle",
        serde_json::json!({
            "agent_id": "root",
            "prompt": "round 3",
            "signal": { "signal": "turn_started" },
        }),
    ));
    let row = project_folded_parent(&events, at(20));
    assert_eq!(row.sub_agents().len(), 1);
    assert!(!row.sub_agents()[0].prior_turn);

    // A live finished child stays current before the parent's next prompt, then
    // folds at the parent's next headerless prompt even while its pane stays open.
    events.push(fold_event(
        25,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "agent_id": "child",
            "signal": {
                "signal": "turn_ended",
                "errored": false,
                "parked_on_background": false,
            },
        }),
    ));
    let row = project_folded_parent(&events, at(25));
    assert!(!row.sub_agents()[0].prior_turn);
    assert_eq!(row.sub_agents()[0].rested_at, Some(at(25)));

    events.push(fold_event(
        30,
        "claude",
        "agent.lifecycle",
        serde_json::json!({
            "agent_id": "root",
            "prompt": "round 4",
            "signal": { "signal": "turn_started" },
        }),
    ));
    let row = project_folded_parent(&events, at(30));
    assert_eq!(row.sub_agents().len(), 1);
    assert!(row.sub_agents()[0].prior_turn);
    assert_eq!(row.as_agent().unwrap().current_sub_agents().count(), 0);

    // Taking a new turn brings the folded child back to the current list, and
    // finishing + ending in this round keeps it current.
    events.push(fold_event(
        35,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "agent_id": "child",
            "signal": { "signal": "turn_started" },
        }),
    ));
    let row = project_folded_parent(&events, at(35));
    assert!(!row.sub_agents()[0].prior_turn);

    events.push(fold_event(
        40,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "agent_id": "child",
            "signal": {
                "signal": "turn_ended",
                "errored": false,
                "parked_on_background": false,
            },
        }),
    ));
    events.push(fold_event(
        45,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "event_name": "rimz.agent-ended",
            "agent_id": "child",
            "signal": { "signal": "ended" },
        }),
    ));
    let row = project_folded_parent(&events, at(45));
    assert!(!row.sub_agents()[0].prior_turn);
    assert_eq!(row.sub_agents()[0].rested_at, Some(at(40)));

    // Without a parent user_turn_started_at, a launched child stays current (no ghost-TTL fold).
    let no_turn_events = vec![
        fold_event(
            0,
            "claude",
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "root",
                "pane_id": "tmux:%parent",
                "worktree_path": "/repo/main",
                "signal": { "signal": "registered" },
            }),
        ),
        fold_event(
            10,
            "codex",
            "agent.launched",
            serde_json::json!({
                "agent_id": "child",
                "agent_name": "child",
                "state": "bound",
                "pane_id": "tmux:%child",
                "worktree_path": "/repo/main",
                "parent_agent_id": "root",
                "parent_agent_kind": "claude",
                "launch_depth": 1,
                "prompt": "check",
            }),
        ),
        fold_event(
            11,
            "codex",
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "child",
                "signal": { "signal": "turn_started" },
            }),
        ),
        fold_event(
            12,
            "codex",
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "child",
                "signal": {
                    "signal": "turn_ended",
                    "errored": false,
                    "parked_on_background": false,
                },
            }),
        ),
        fold_event(
            13,
            "codex",
            "agent.lifecycle",
            serde_json::json!({
                "event_name": "rimz.agent-ended",
                "agent_id": "child",
                "signal": { "signal": "ended" },
            }),
        ),
    ];
    let row = project_folded_parent(&no_turn_events, at((GHOST_SESSION_TTL_SECS + 100) as u64));
    assert_eq!(row.sub_agents().len(), 1);
    assert!(!row.sub_agents()[0].prior_turn);
}

#[test]
fn prior_launched_children_stay_listed_with_recorded_rest_status_and_reopenable_flag() {
    let mut parent = agent("claude", "root", AgentStatus::Idle, 200);
    parent.user_turn_started_at = Some(ago(10));

    let make_launched = |kind: &str, id: &str, status: AgentStatus| {
        let mut child = agent(kind, id, status, 120).worktree("/repo/wt");
        child.parent_agent_id = Some(parent.agent_id.clone());
        child.parent_agent_kind = Some(parent.kind.clone());
        child.launch_depth = Some(1);
        child.ended_at = Some(ago(50));
        child
    };

    let stopped = make_launched("claude", "stopped", AgentStatus::Failed);
    let mut reaped = make_launched("droid", "reaped", AgentStatus::Idle);
    // An attached wait on an ended prior child must not lift it to Running or Sleeping.
    reaped.pending_waits.push(crate::agents::PendingWait {
        name: "@sibling".into(),
        trigger: crate::agents::PendingWaitTrigger::Subagent {
            active_at: ago(60),
            target: None,
            deadline_at: None,
            settled: None,
        },
        armed_at: Some(ago(60)),
        class: crate::agents::PendingWaitClass::Working,
    });
    let unknown_kind = make_launched("no-such-provider", "unknown", AgentStatus::Success);
    let native_idle = child_state("root", "native-idle", AgentStatus::Idle, 60);
    let native_done = child_state("root", "native-done", AgentStatus::Success, 60);

    let mut rows = vec![row_from_agent(&parent, epoch())];
    attach_sub_agents(
        &mut rows,
        &[
            parent.clone(),
            stopped,
            reaped,
            unknown_kind,
            native_idle,
            native_done,
        ],
        epoch(),
    );
    let subs = rows[0].sub_agents();
    let by_id = |id: &str| subs.iter().find(|entry| entry.id == id);

    let stopped = by_id("stopped").expect("stopped prior launched child kept");
    assert!(stopped.prior_turn);
    assert_eq!(stopped.status, AgentStatus::Failed);
    assert!(stopped.reopenable);

    let reaped = by_id("reaped").expect("reaped prior launched child kept");
    assert!(reaped.prior_turn);
    assert_eq!(reaped.status, AgentStatus::Idle);
    assert!(reaped.reopenable, "droid answers a resume command");

    let unknown = by_id("unknown").expect("unknown-kind prior launched child kept");
    assert!(unknown.prior_turn);
    assert!(!unknown.reopenable);

    assert!(
        by_id("native-idle").is_none(),
        "provider-native prior child not on Success|Failed stays dropped"
    );
    let native_done = by_id("native-done").expect("provider-native finished prior child kept");
    assert!(native_done.prior_turn);
    assert!(!native_done.reopenable);
}

#[test]
fn launched_child_is_reopenable_only_when_its_recorded_session_can_resume() {
    let parent = agent("claude", "root", AgentStatus::Idle, 200);
    let launched = |kind: &str, id: &str, worktree: Option<&str>| {
        let mut child = agent(kind, id, AgentStatus::Success, 120);
        child.parent_agent_id = Some(parent.agent_id.clone());
        child.parent_agent_kind = Some(parent.kind.clone());
        child.launch_depth = Some(1);
        child.ended_at = Some(ago(50));
        child.worktree_path = worktree.map(str::to_owned);
        child
    };
    let agents = [
        parent.clone(),
        launched("claude", "real", Some("/repo/wt")),
        launched("antigravity", "launch_provisional", Some("/repo/wt")),
        launched("claude", "no-worktree", None),
        launched("claude", "empty-worktree", Some("")),
        launched("antigravity", "-dash-led", Some("/repo/wt")),
        launched("no-such-provider", "unknown-kind", Some("/repo/wt")),
    ];

    let mut rows = vec![row_from_agent(&parent, epoch())];
    attach_sub_agents(&mut rows, &agents, epoch());
    let mut reopenable: Vec<_> = rows[0]
        .sub_agents()
        .iter()
        .map(|entry| (entry.id.to_string(), entry.reopenable))
        .collect();
    reopenable.sort_unstable();
    assert_eq!(
        reopenable,
        [
            ("-dash-led".to_owned(), false),
            ("empty-worktree".to_owned(), false),
            ("launch_provisional".to_owned(), false),
            ("no-worktree".to_owned(), false),
            ("real".to_owned(), true),
            ("unknown-kind".to_owned(), false),
        ]
    );
}

#[test]
fn idle_close_reopen_and_heartbeats_do_not_move_round_and_mid_turn_reap_uses_ended_at() {
    let at = |secs: u64| epoch() + std::time::Duration::from_secs(secs);
    // Every child here registered at 11, and its runtime ends where it rests.
    let assert_runtime_ends_at_rest = |row: &SidebarRow| {
        let child = &row.sub_agents()[0];
        let rested = child.rested_at.expect("rest instant");
        assert_eq!(
            child.elapsed_secs,
            Some(rested.duration_since(at(11)).as_secs()),
            "{}",
            child.id
        );
    };
    let seed_parent_and_child = |child_id: &str| {
        vec![
            fold_event(
                0,
                "claude",
                "agent.lifecycle",
                serde_json::json!({
                    "agent_id": "root",
                    "pane_id": "tmux:%parent",
                    "worktree_path": "/repo/main",
                    "signal": { "signal": "registered" },
                }),
            ),
            fold_event(
                10,
                "claude",
                "agent.lifecycle",
                serde_json::json!({
                    "agent_id": "root",
                    "prompt": "round 1",
                    "signal": { "signal": "turn_started" },
                }),
            ),
            fold_event(
                11,
                "codex",
                "agent.launched",
                serde_json::json!({
                    "agent_id": child_id,
                    "agent_name": child_id,
                    "state": "bound",
                    "pane_id": "tmux:%child",
                    "worktree_path": "/repo/main",
                    "parent_agent_id": "root",
                    "parent_agent_kind": "claude",
                    "launch_depth": 1,
                    "prompt": "investigate",
                }),
            ),
            fold_event(
                12,
                "codex",
                "agent.lifecycle",
                serde_json::json!({
                    "agent_id": child_id,
                    "signal": { "signal": "registered" },
                }),
            ),
        ]
    };

    // Case A: completed child -> fold -> idle close -> promptless reopen ->
    // heartbeat/snapshot -> idle close after reopen -> user prompt re-enters current.
    let mut events = seed_parent_and_child("completed");
    events.push(fold_event(
        13,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "agent_id": "completed",
            "signal": { "signal": "turn_started" },
        }),
    ));
    events.push(fold_event(
        20,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "agent_id": "completed",
            "signal": {
                "signal": "turn_ended",
                "errored": false,
                "parked_on_background": false,
            },
        }),
    ));
    events.push(fold_event(
        30,
        "claude",
        "agent.lifecycle",
        serde_json::json!({
            "agent_id": "root",
            "prompt": "round 2",
            "signal": { "signal": "turn_started" },
        }),
    ));
    let row = project_folded_parent(&events, at(30));
    assert!(row.sub_agents()[0].prior_turn);
    assert_eq!(row.sub_agents()[0].rested_at, Some(at(20)));
    assert_runtime_ends_at_rest(&row);

    // Idle close at t=40 leaves rest instant at finished_at=20.
    events.push(fold_event(
        40,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "event_name": "rimz.agent-ended",
            "agent_id": "completed",
            "signal": { "signal": "ended" },
        }),
    ));
    let row = project_folded_parent(&events, at(40));
    assert!(row.sub_agents()[0].prior_turn);
    assert_eq!(row.sub_agents()[0].rested_at, Some(at(20)));
    assert_runtime_ends_at_rest(&row);

    // Promptless reopen at t=50 restamps turn_started_at=50 and clears finished_at,
    // but must keep the child in the fold at rested_at=20.
    events.push(fold_event(
        50,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "event_name": "rimz.agent-resumed",
            "agent_id": "completed",
            "pane_id": "tmux:%child-2",
            "signal": { "signal": "registered" },
        }),
    ));
    let row = project_folded_parent(&events, at(50));
    assert!(
        row.sub_agents()[0].prior_turn,
        "promptless reopen of a folded finished child must stay in the fold"
    );
    assert_eq!(row.sub_agents()[0].rested_at, Some(at(20)));
    assert_runtime_ends_at_rest(&row);

    // A heartbeat / state-snapshot observation leaves the round and rest instant alone.
    let mut states_with_hb = reduce_agent_states(&events);
    for agent in &mut states_with_hb {
        if agent.agent_id == "completed" {
            agent.last_activity = at(55);
            agent.last_seen = at(55);
        }
    }
    let parent = states_with_hb
        .iter()
        .find(|agent| agent.agent_id == "root")
        .unwrap()
        .clone();
    let mut rows = vec![row_from_agent(&parent, at(55))];
    attach_sub_agents(&mut rows, &states_with_hb, at(55));
    assert!(rows[0].sub_agents()[0].prior_turn);
    assert_eq!(rows[0].sub_agents()[0].rested_at, Some(at(20)));
    assert_runtime_ends_at_rest(&rows[0]);

    // Second idle close after reopen at t=60 still keeps the child folded at rested_at=20.
    events.push(fold_event(
        60,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "event_name": "rimz.agent-ended",
            "agent_id": "completed",
            "signal": { "signal": "ended" },
        }),
    ));
    let row = project_folded_parent(&events, at(60));
    assert!(
        row.sub_agents()[0].prior_turn,
        "idle close after promptless reopen must keep the child in the fold"
    );
    assert_eq!(row.sub_agents()[0].rested_at, Some(at(20)));
    assert_runtime_ends_at_rest(&row);

    // A prompt typed into the reopened child returns it to the current list, and
    // it stays current when that turn rests.
    events.push(fold_event(
        70,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "event_name": "rimz.agent-resumed",
            "agent_id": "completed",
            "pane_id": "tmux:%child-3",
            "signal": { "signal": "registered" },
        }),
    ));
    events.push(fold_event(
        75,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "agent_id": "completed",
            "signal": { "signal": "turn_started" },
        }),
    ));
    let row = project_folded_parent(&events, at(75));
    assert!(!row.sub_agents()[0].prior_turn);
    events.push(fold_event(
        80,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "agent_id": "completed",
            "signal": {
                "signal": "turn_ended",
                "errored": false,
                "parked_on_background": false,
            },
        }),
    ));
    let row = project_folded_parent(&events, at(80));
    assert!(!row.sub_agents()[0].prior_turn);
    assert_eq!(row.sub_agents()[0].rested_at, Some(at(80)));
    assert_runtime_ends_at_rest(&row);

    // Case B (stopped mid-turn -> Failed) and Case C (reaped mid-turn -> Idle):
    // both stay current when ended after the parent's latest prompt, fold on a
    // later parent prompt, and stay folded across a promptless reopen and the
    // idle close that follows it.
    for (child_id, end_event_name, expected_status, reopened_rest) in [
        ("stopped", "rimz.agent-ended", AgentStatus::Failed, 20),
        ("reaped", "ReapedDead", AgentStatus::Idle, 13),
    ] {
        let mut events = seed_parent_and_child(child_id);
        events.push(fold_event(
            13,
            "codex",
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": child_id,
                "signal": { "signal": "turn_started" },
            }),
        ));
        events.push(fold_event(
            15,
            "claude",
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "root",
                "prompt": "round 2",
                "signal": { "signal": "turn_started" },
            }),
        ));
        events.push(fold_event(
            20,
            "codex",
            "agent.lifecycle",
            serde_json::json!({
                "event_name": end_event_name,
                "agent_id": child_id,
                "signal": { "signal": "ended" },
            }),
        ));
        let row = project_folded_parent(&events, at(20));
        assert!(
            !row.sub_agents()[0].prior_turn,
            "{child_id}: ended mid-turn after parent prompt stays current"
        );
        assert_eq!(row.sub_agents()[0].status, expected_status, "{child_id}");
        assert_eq!(row.sub_agents()[0].rested_at, Some(at(20)), "{child_id}");
        assert_runtime_ends_at_rest(&row);

        events.push(fold_event(
            30,
            "claude",
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "root",
                "prompt": "round 3",
                "signal": { "signal": "turn_started" },
            }),
        ));
        let row = project_folded_parent(&events, at(30));
        assert!(
            row.sub_agents()[0].prior_turn,
            "{child_id}: folds at next prompt"
        );
        assert_eq!(row.sub_agents()[0].status, expected_status, "{child_id}");
        assert_eq!(row.sub_agents()[0].rested_at, Some(at(20)), "{child_id}");
        assert_runtime_ends_at_rest(&row);

        events.push(fold_event(
            50,
            "codex",
            "agent.lifecycle",
            serde_json::json!({
                "event_name": "rimz.agent-resumed",
                "agent_id": child_id,
                "pane_id": "tmux:%child-reopened",
                "signal": { "signal": "registered" },
            }),
        ));
        let row = project_folded_parent(&events, at(50));
        assert!(
            row.sub_agents()[0].prior_turn,
            "{child_id}: promptless reopen must stay in the fold"
        );
        assert_eq!(row.sub_agents()[0].status, expected_status, "{child_id}");
        assert_eq!(
            row.sub_agents()[0].rested_at,
            Some(at(reopened_rest)),
            "{child_id}"
        );
        assert_runtime_ends_at_rest(&row);

        events.push(fold_event(
            60,
            "codex",
            "agent.lifecycle",
            serde_json::json!({
                "event_name": "rimz.agent-ended",
                "agent_id": child_id,
                "signal": { "signal": "ended" },
            }),
        ));
        let row = project_folded_parent(&events, at(60));
        assert!(
            row.sub_agents()[0].prior_turn,
            "{child_id}: idle close after promptless reopen must stay in the fold"
        );
        assert_eq!(
            row.sub_agents()[0].rested_at,
            Some(at(reopened_rest)),
            "{child_id}"
        );
        assert_runtime_ends_at_rest(&row);
    }

    // Case D: a child in which no turn ever opened whose wrapper ended:
    // - after registration (Idle, no finished_at, no last_prompt_at): falls through to
    //   registered_at (not ended_at).
    let mut idle_unstarted = seed_parent_and_child("never-ran-idle");
    idle_unstarted.push(fold_event(
        15,
        "claude",
        "agent.lifecycle",
        serde_json::json!({
            "agent_id": "root",
            "prompt": "round 2",
            "signal": { "signal": "turn_started" },
        }),
    ));
    idle_unstarted.push(fold_event(
        20,
        "codex",
        "agent.lifecycle",
        serde_json::json!({
            "event_name": "rimz.agent-ended",
            "agent_id": "never-ran-idle",
            "signal": { "signal": "ended" },
        }),
    ));
    let row = project_folded_parent(&idle_unstarted, at(20));
    assert_eq!(
        row.sub_agents()[0].rested_at,
        Some(at(11)),
        "ended child with no prompt ever opened rests at registered_at, not ended_at"
    );
    assert!(row.sub_agents()[0].prior_turn);

    // - before registration (ended while still Running on prompted launch): ends Failed with
    //   finished_at at the end instant.
    let failed_unstarted = vec![
        fold_event(
            0,
            "claude",
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "root",
                "pane_id": "tmux:%parent",
                "worktree_path": "/repo/main",
                "signal": { "signal": "registered" },
            }),
        ),
        fold_event(
            11,
            "codex",
            "agent.launched",
            serde_json::json!({
                "agent_id": "never-ran-failed",
                "agent_name": "never-ran-failed",
                "state": "bound",
                "pane_id": "tmux:%child",
                "worktree_path": "/repo/main",
                "parent_agent_id": "root",
                "parent_agent_kind": "claude",
                "launch_depth": 1,
                "prompt": "investigate",
            }),
        ),
        fold_event(
            15,
            "claude",
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "root",
                "prompt": "round 2",
                "signal": { "signal": "turn_started" },
            }),
        ),
        fold_event(
            20,
            "codex",
            "agent.lifecycle",
            serde_json::json!({
                "event_name": "rimz.agent-ended",
                "agent_id": "never-ran-failed",
                "signal": { "signal": "ended" },
            }),
        ),
    ];
    let row = project_folded_parent(&failed_unstarted, at(20));
    assert_eq!(row.sub_agents()[0].status, AgentStatus::Failed);
    assert_eq!(row.sub_agents()[0].rested_at, Some(at(20)));
    assert!(!row.sub_agents()[0].prior_turn);
}

#[test]
fn a_promptless_reopen_keeps_a_finished_childs_verdict_band_order_round_and_runtime() {
    let at = |secs: u64| epoch() + std::time::Duration::from_secs(secs);
    let root = |secs, params| fold_event(secs, "claude", "agent.lifecycle", params);
    let child = |secs, event_name: &str, signal: serde_json::Value| {
        fold_event(
            secs,
            "codex",
            "agent.lifecycle",
            serde_json::json!({
                "event_name": event_name,
                "agent_id": "child",
                "signal": signal,
            }),
        )
    };
    let signal = |name: &str| serde_json::json!({ "signal": name });
    let turn_ended = |errored: bool| {
        serde_json::json!({
            "signal": "turn_ended",
            "errored": errored,
            "parked_on_background": false,
        })
    };
    let registered = || child(12, "SessionStart", signal("registered"));
    let turn_started = || child(13, "UserPromptSubmit", signal("turn_started"));
    let ended = |secs| child(secs, "rimz.agent-ended", signal("ended"));
    for (case, finish, status) in [
        (
            "finished",
            vec![
                registered(),
                turn_started(),
                child(20, "Stop", turn_ended(false)),
                ended(22),
            ],
            AgentStatus::Success,
        ),
        (
            "finished failed",
            vec![
                registered(),
                turn_started(),
                child(20, "StopFailure", turn_ended(true)),
                ended(22),
            ],
            AgentStatus::Failed,
        ),
        (
            "stopped or timed out mid-turn",
            vec![registered(), turn_started(), ended(20)],
            AgentStatus::Failed,
        ),
        (
            "ended before its first turn",
            vec![ended(20)],
            AgentStatus::Failed,
        ),
    ] {
        for folded in [false, true] {
            let mut events = vec![
                root(
                    0,
                    serde_json::json!({
                        "agent_id": "root",
                        "pane_id": "tmux:%parent",
                        "worktree_path": "/repo/main",
                        "signal": { "signal": "registered" },
                    }),
                ),
                root(
                    10,
                    serde_json::json!({
                        "agent_id": "root",
                        "prompt": "round 1",
                        "signal": { "signal": "turn_started" },
                    }),
                ),
                fold_event(
                    11,
                    "codex",
                    "agent.launched",
                    serde_json::json!({
                        "agent_id": "child",
                        "agent_name": "child",
                        "state": "bound",
                        "pane_id": "tmux:%child",
                        "worktree_path": "/repo/main",
                        "parent_agent_id": "root",
                        "parent_agent_kind": "claude",
                        "launch_depth": 1,
                        "prompt": "investigate",
                    }),
                ),
            ];
            events.extend(finish.iter().cloned());
            if folded {
                events.push(root(
                    30,
                    serde_json::json!({
                        "agent_id": "root",
                        "prompt": "round 2",
                        "signal": { "signal": "turn_started" },
                    }),
                ));
            }
            let entry = |events: &[crate::store::event::EventEnvelope], now: u64| {
                let row = project_folded_parent(events, at(now));
                let entry = &row.sub_agents()[0];
                (
                    entry.status,
                    entry.phase,
                    entry.stalled,
                    entry.prior_turn,
                    entry.finished_at,
                    entry.rested_at,
                    entry.elapsed_secs,
                )
            };
            let before = entry(&events, 35);
            assert_eq!(
                before,
                (
                    status,
                    TurnPhase::Idle,
                    false,
                    folded,
                    Some(at(20)),
                    Some(at(20)),
                    Some(9)
                ),
                "{case}, folded {folded}"
            );
            for (secs, event_name, rest) in [
                (40, "rimz.agent-resumed", signal("registered")),
                (41, "SessionStart", signal("registered")),
                (42, "PreCompact", signal("compacting")),
                (
                    43,
                    "PostCompact",
                    serde_json::json!({
                        "signal": "compaction_ended",
                        "auto": false,
                        "failed": false,
                    }),
                ),
                (44, "Interrupt", signal("turn_interrupted")),
                (50, "rimz.agent-ended", signal("ended")),
                (60, "rimz.agent-resumed", signal("registered")),
                (70, "rimz.agent-ended", signal("ended")),
            ] {
                events.push(child(secs, event_name, rest));
                let mut expected = before;
                // An entry that is compacting counts as working, so it is current until the close.
                expected.3 &= event_name != "PreCompact";
                assert_eq!(
                    entry(&events, secs + 1),
                    expected,
                    "{case}, folded {folded}, {event_name} at {secs}"
                );
                let states = reduce_agent_states(&events);
                let row = states
                    .iter()
                    .find(|agent| agent.agent_id == "child")
                    .unwrap();
                assert_eq!(
                    (row.status, row.finished_at),
                    (AgentStatus::Idle, None),
                    "{case}: the reopened row itself"
                );
            }
        }
    }
}

#[test]
fn a_kept_verdict_stays_off_native_entries_live_attention_and_root_rows() {
    let mut child = child_state("root", "child", AgentStatus::Idle, 60);
    child.kept_verdict = Some(crate::agents::KeptVerdict {
        status: AgentStatus::Failed,
        finished_at: Some(ago(90)),
    });
    let shown = |child: &AgentState| {
        let entry = sub_agent_from_state(child, epoch(), false, 1_800);
        (entry.status, entry.finished_at, entry.stalled)
    };
    assert_eq!(shown(&child), (AgentStatus::Idle, None, false), "native");

    child.launch_depth = Some(1);
    assert_eq!(
        shown(&child),
        (AgentStatus::Failed, Some(ago(90)), false),
        "launched"
    );

    let mut waiting = child.clone();
    waiting.pending_waits.push(PendingWait {
        name: "@sibling".into(),
        trigger: PendingWaitTrigger::Subagent {
            active_at: ago(30),
            target: None,
            deadline_at: None,
            settled: None,
        },
        armed_at: Some(ago(30)),
        class: crate::agents::PendingWaitClass::Sleeping,
    });
    assert_eq!(shown(&waiting), (AgentStatus::Sleeping, None, false));

    let mut silent = child.clone();
    silent.prompt = Some("investigate".to_owned());
    silent.last_activity = ago(2_000);
    assert_eq!(shown(&silent), (AgentStatus::Failed, None, true));

    let mut root = agent("claude", "root", AgentStatus::Idle, 60);
    root.kept_verdict = child.kept_verdict;
    let row = row_from_agent(&root, epoch());
    assert_eq!(row.status(), Some(AgentStatus::Idle));
}

/// A child names its lane only when its stored lane carries an explicit name: a named lane,
/// even its parent's, and never a checkout's own lane.
#[test]
fn a_child_names_only_an_explicitly_named_lane() {
    use crate::ids::{Lane, LaneHome, LaneName};
    let mut child = child_state("root", "child", AgentStatus::Running, 0);
    child.launch_depth = Some(1);
    let lane = |home: LaneHome| Lane::own(home, "/repo/feat-x");
    for home in [LaneHome::Trunk, LaneHome::Worktree, LaneHome::Foreign] {
        child.lane = Some(lane(home));
        let projected = sub_agent_from_state(&child, epoch(), false, 1_800);
        assert_eq!(projected.lane, None, "{home:?}'s own lane");
    }
    child.lane = Some(lane(LaneHome::Trunk).named(LaneName::dashed("docs")));
    let projected = sub_agent_from_state(&child, epoch(), false, 1_800);
    assert_eq!(projected.lane.as_deref(), Some("docs"));
    child.lane = None;
    let projected = sub_agent_from_state(&child, epoch(), false, 1_800);
    assert_eq!(projected.lane, None, "a lane-less row");
}

#[test]
fn parked_launched_child_projects_success_with_parked_phase_and_frozen_clock() {
    let mut child = child_state("root", "child", AgentStatus::Running, 30);
    child.launch_depth = Some(1);
    child.phase = TurnPhase::Parked;
    child.subagent_started_at = Some(ago(100));
    child.finished_at = Some(ago(40));
    let projected = sub_agent_from_state(&child, epoch(), false, 1_800);
    assert_eq!(
        (
            projected.status,
            projected.phase,
            projected.elapsed_secs,
            projected.finished_at,
            projected.stalled,
        ),
        (
            AgentStatus::Success,
            TurnPhase::Parked,
            Some(60),
            Some(ago(40)),
            false,
        )
    );

    // Silence past the stall window does not stall a parked child, whereas a
    // running reasoning child stalls with idle phase.
    child.last_activity = ago(2_000);
    let quiet_parked = sub_agent_from_state(&child, epoch(), false, 1_800);
    assert_eq!(
        (
            quiet_parked.status,
            quiet_parked.phase,
            quiet_parked.stalled
        ),
        (AgentStatus::Success, TurnPhase::Parked, false)
    );

    child.phase = TurnPhase::Reasoning;
    let stalled = sub_agent_from_state(&child, epoch(), false, 1_800);
    assert_eq!(
        (stalled.status, stalled.phase, stalled.stalled),
        (AgentStatus::Failed, TurnPhase::Idle, true)
    );
}

#[test]
fn delegated_wait_start_reads_wait_observed_at_under_marker_precedence() {
    use crate::agents::{AgentContext, DelegatedWaitStart, TurnSettle, TurnSettleOutcome};

    let parent = agent("claude", "root", AgentStatus::Idle, 0).worktree("/repo/main");
    let project_wait = |ctx: AgentContext| {
        let mut child = child_state("root", "child", AgentStatus::Running, 2_400);
        child.kind = AgentKind::new_unchecked("kiro");
        child.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
        child.launch_depth = Some(1);
        child.name = Some("child".to_owned());
        child.registered_at = Some(ago(2_500));
        child.attach_context(Some(ctx));
        let snapshot = room_with_agent_panes(vec![parent.clone(), child]);
        row(&snapshot, "root").delegated_wait().cloned()
    };

    // Standalone wait_observed_at yields Refreshed at its instant.
    let wait_at = ago(100);
    let mut standalone = AgentContext::new("kiro", wait_at);
    standalone.wait_observed_at = Some(wait_at);
    assert_eq!(
        project_wait(standalone).map(|wait| wait.start),
        Some(DelegatedWaitStart::Refreshed(wait_at)),
    );

    // Same-instant or later waiting settle wins over wait_observed_at.
    let settle_at = ago(90);
    let mut later_settle = AgentContext::new("kiro", settle_at);
    later_settle.wait_observed_at = Some(wait_at);
    later_settle.settle = Some(TurnSettle::new(settle_at, TurnSettleOutcome::NativeWait));
    assert_eq!(
        project_wait(later_settle).map(|wait| wait.start),
        Some(DelegatedWaitStart::Refreshed(settle_at)),
    );

    // wait_released_at takes no part at read time: a stored wait_observed_at
    // still produces a delegated wait even when wait_released_at is at or after it.
    let mut with_release = AgentContext::new("kiro", wait_at);
    with_release.wait_observed_at = Some(wait_at);
    with_release.wait_released_at = Some(ago(50));
    assert_eq!(
        project_wait(with_release).map(|wait| wait.start),
        Some(DelegatedWaitStart::Refreshed(wait_at)),
    );

    // Same-instant or later non-waiting settle outranks wait_observed_at.
    let mut completed = AgentContext::new("kiro", settle_at);
    completed.wait_observed_at = Some(wait_at);
    completed.settle = Some(TurnSettle::new(settle_at, TurnSettleOutcome::Complete));
    assert_eq!(project_wait(completed), None);
}
