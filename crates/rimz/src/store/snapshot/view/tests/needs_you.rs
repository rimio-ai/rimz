use super::*;
use crate::agents::{ParkDemotion, TurnErrorClass};
use crate::store::snapshot::view::model::{card_status, needs_you};

#[test]
fn opencode_parallel_tool_preserves_attention_and_pane_input() {
    let definition = crate::agents::registry::find_definition("opencode").unwrap();
    let observe = |name: &str, mut payload: serde_json::Value, age: u64| {
        payload["session_id"] = serde_json::json!("ses_ask");
        let mut observation = definition
            .decode_hook(name, &payload, &std::collections::BTreeMap::new())
            .unwrap()
            .lifecycle()
            .cloned()
            .unwrap();
        if let LifecycleSignal::AwaitingInput { ask_id, .. } = &mut observation.signal {
            *ask_id = Some(crate::ids::AskId::new());
        }
        let mut event = crate::store::event::EventEnvelope::agent_lifecycle(
            workspace(),
            "session",
            "opencode",
            name,
            &observation,
        );
        event.timestamp = epoch() - std::time::Duration::from_secs(age);
        event
    };
    let mut actual = Vec::new();
    for close in ["question_replied", "question_rejected", "session_idle"] {
        let mut events = vec![
            observe("chat_message", serde_json::json!({"prompt":"search"}), 4),
            observe(
                "question_ask",
                serde_json::json!({"request_id":"form-1"}),
                3,
            ),
            observe("tool_after", serde_json::json!({"tool_name":"webfetch"}), 2),
        ];
        let states = reduce_agent_states(&events);
        let state = &states[0];
        let row = row_from_agent(state, epoch());
        let attention =
            needs_you(state, Some(&row), None, &Default::default(), epoch()).map(|ask| ask.status);
        let reserves_input = state.is_awaiting_input();
        events.push(observe(
            close,
            serde_json::json!({"request_id":"form-1"}),
            1,
        ));
        let states = reduce_agent_states(&events);
        let state = &states[0];
        let row = row_from_agent(state, epoch());
        actual.push((
            attention,
            reserves_input,
            needs_you(state, Some(&row), None, &Default::default(), epoch()).map(|ask| ask.status),
            state.is_awaiting_input(),
        ));
    }
    assert_eq!(
        actual,
        vec![(Some(AgentStatus::Waiting), true, None, false); 3]
    );
}

#[test]
fn card_projection_status_honors_card_and_rowless_demotion() {
    let now = epoch();
    let mut state = agent("codex", "status", AgentStatus::Running, 0);
    let mut context = crate::agents::AgentContext::new("codex", now);
    context.turn_error = Some(crate::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: TurnErrorClass::PausedRateLimit,
        at: now + jiff::SignedDuration::from_secs(1),
        label: Some("limit reached".into()),
        refill_at: None,
    });
    state.context = Some(context);
    let demotion = ParkDemotion::default();
    let mut row = row_from_agent(&state, now);
    let card = row.as_agent_mut().unwrap();
    card.status = AgentStatus::Sleeping;
    card.phase = TurnPhase::Reasoning;
    assert_eq!(
        card_status(&state, Some(&row), None, &demotion, now),
        (AgentStatus::Sleeping, TurnPhase::Reasoning)
    );
    assert_eq!(
        card_status(&state, None, None, &demotion, now),
        (AgentStatus::Paused, TurnPhase::Idle)
    );
    let spent = ParkDemotion::new(
        &Default::default(),
        [(state.kind.clone(), state.agent_id.clone())].into(),
        now,
    );
    assert_eq!(
        card_status(&state, None, None, &spent, now),
        (AgentStatus::Failed, TurnPhase::Idle)
    );
    let mut child = sub_agent_from_state(&state, now, false, default_stall_secs() as u32);
    child.status = AgentStatus::Running;
    child.phase = TurnPhase::Acting;
    assert_eq!(
        card_status(&state, None, Some(&child), &spent, now),
        (AgentStatus::Running, TurnPhase::Acting)
    );
    assert_eq!(
        card_status(&state, Some(&row), Some(&child), &spent, now),
        (AgentStatus::Sleeping, TurnPhase::Reasoning)
    );
}

#[test]
fn attention_uses_ask_age_and_error_description() {
    let mut state = agent("claude", "ask", AgentStatus::Waiting, 0);
    state.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: "ask_0123456789abcdef".parse().unwrap(),
        kind: crate::agents::AskKind::Question,
        detail: Some("which strategy?".into()),
        native_key: None,
        since: ago(120),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let row = row_from_agent(&state, epoch());
    let attention = needs_you(&state, Some(&row), None, &Default::default(), epoch()).unwrap();
    assert_eq!(attention.reason.as_deref(), Some("which strategy?"));
    assert_eq!(attention.since, ago(120));

    let state = agent("claude", "error", AgentStatus::Failed, 0).turn_error(10, "bad request");
    let mut row = row_from_agent(&state, epoch());
    row.as_agent_mut().unwrap().status = AgentStatus::Failed;
    row.as_agent_mut().unwrap().turn_error_label = Some("bad request".into());
    let attention = needs_you(&state, Some(&row), None, &Default::default(), epoch()).unwrap();
    assert_eq!(attention.reason.as_deref(), Some("bad request"));
    assert_eq!(attention.since, row.last_activity);
}

#[test]
fn attention_lifts_native_child_waiting() {
    let state = agent("claude", "root", AgentStatus::Idle, 0).worktree("/repo/main");
    let snapshot = room_with_agent_panes(vec![
        state.clone(),
        child_state("root", "child", AgentStatus::Waiting, 0),
    ]);
    let attention = needs_you(
        &state,
        Some(row(&snapshot, "root")),
        None,
        &Default::default(),
        epoch(),
    )
    .unwrap();
    assert_eq!(attention.status, AgentStatus::Waiting);
}

#[test]
fn attention_membership_and_rowless_fallback() {
    for status in [
        AgentStatus::Waiting,
        AgentStatus::Failed,
        AgentStatus::Paused,
    ] {
        let state = agent("claude", "attention", status, 0);
        let mut row = row_from_agent(&state, epoch());
        row.as_agent_mut().unwrap().status = status;
        let attention = needs_you(&state, Some(&row), None, &Default::default(), epoch()).unwrap();
        assert_eq!(attention.status, status);
        assert_eq!(attention.since, row.last_activity);
    }
    for status in [
        AgentStatus::Running,
        AgentStatus::Idle,
        AgentStatus::Sleeping,
    ] {
        let state = agent("claude", "quiet", status, 0);
        let mut row = row_from_agent(&state, epoch());
        row.as_agent_mut().unwrap().status = status;
        assert!(needs_you(&state, Some(&row), None, &Default::default(), epoch()).is_none());
    }
    let state = agent("claude", "failed", AgentStatus::Failed, 0);
    assert_eq!(
        needs_you(&state, None, None, &Default::default(), epoch())
            .unwrap()
            .status,
        state.rowless_status(&Default::default(), epoch()).0,
    );
}

#[test]
fn needs_you_branch_table_sets_clock_and_ask_for_every_branch() {
    use crate::agents::state::{CardAlert, RaisedAsk, RaisedAskState};
    use crate::agents::{AskKind, OpenAsk, PermissionMode};
    use crate::store::snapshot::view::model::{NeedsYouAsk, WaitClock};

    let parent = agent("claude", "parent", AgentStatus::Idle, 50).worktree("/repo/main");
    let delegated_child = child_state("parent", "child", AgentStatus::Waiting, 10);
    let delegated_snapshot = room_with_agent_panes(vec![parent.clone(), delegated_child]);
    let parent_row = row(&delegated_snapshot, "parent");
    let delegated_handle = parent_row
        .delegated_wait()
        .expect("delegated wait")
        .handle
        .clone();
    let delegated = needs_you(
        rollup_agent(&delegated_snapshot, "parent"),
        Some(parent_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("delegated wait needs you");
    assert_eq!(
        (
            delegated.status,
            delegated.clock,
            delegated.ask,
            delegated.since
        ),
        (
            AgentStatus::Waiting,
            WaitClock::Activity,
            Some(NeedsYouAsk::Delegated {
                child: delegated_handle,
            }),
            parent_row.last_activity,
        )
    );

    let raised_with_detail = RaisedAsk {
        ask_id: crate::ids::AskId::new(),
        state: RaisedAskState::Open,
        raised_at: ago(25),
        basis_at: ago(30),
        opened_at: Some(ago(25)),
        text: Some("Which option?".into()),
        raised_by: Some("@lead".into()),
        brief: None,
    };
    let mut raised_state =
        agent("claude", "raised_detail", AgentStatus::Success, 40).worktree("/repo/main");
    raised_state.raised_ask = Some(raised_with_detail);
    let raised_snapshot = room_with_agent_panes(vec![raised_state]);
    let raised_row = row(&raised_snapshot, "raised_detail");
    let raised_expected_since = raised_row
        .as_agent()
        .and_then(|card| card.overlay_raised_at)
        .expect("raised overlay clock");
    let raised_attention = needs_you(
        rollup_agent(&raised_snapshot, "raised_detail"),
        Some(raised_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("raised ask with detail");
    assert_eq!(
        (
            raised_attention.status,
            raised_attention.clock,
            raised_attention.ask,
            raised_attention.since,
        ),
        (
            AgentStatus::Waiting,
            WaitClock::Raised,
            Some(NeedsYouAsk::Kind(AskKind::Question)),
            raised_expected_since,
        )
    );

    let raised_without_detail = RaisedAsk {
        ask_id: crate::ids::AskId::new(),
        state: RaisedAskState::Open,
        raised_at: ago(20),
        basis_at: ago(30),
        opened_at: Some(ago(20)),
        text: None,
        raised_by: None,
        brief: None,
    };
    let mut bare_raised_state =
        agent("claude", "raised_bare", AgentStatus::Idle, 40).worktree("/repo/main");
    bare_raised_state.raised_ask = Some(raised_without_detail.clone());
    let bare_raised_snapshot = room_with_agent_panes(vec![bare_raised_state]);
    let bare_raised_row = row(&bare_raised_snapshot, "raised_bare");
    assert_eq!(bare_raised_row.as_agent().unwrap().ask_detail, None);
    let bare_raised = needs_you(
        rollup_agent(&bare_raised_snapshot, "raised_bare"),
        Some(bare_raised_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("raised ask without detail");
    assert_eq!(
        (bare_raised.clock, bare_raised.ask),
        (
            WaitClock::Raised,
            Some(NeedsYouAsk::Kind(AskKind::Question)),
        )
    );

    let mut rowless_child_state = agent("claude", "rowless_raised", AgentStatus::Success, 40);
    rowless_child_state.raised_ask = Some(raised_without_detail.clone());
    let mut rowless_child = sub_agent_from_state(
        &rowless_child_state,
        epoch(),
        false,
        default_stall_secs() as u32,
    );
    rowless_child.status = AgentStatus::Waiting;
    let rowless_raised = needs_you(
        &rowless_child_state,
        None,
        Some(&rowless_child),
        &Default::default(),
        epoch(),
    )
    .expect("rowless raised ask");
    assert_eq!(
        (
            rowless_raised.clock,
            rowless_raised.ask,
            rowless_raised.since
        ),
        (
            WaitClock::Raised,
            Some(NeedsYouAsk::Kind(AskKind::Question)),
            ago(20),
        )
    );

    let no_req_state = super::status::records_request_starts(
        agent("claude", "no_req", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .active_ago(61)
            .turn_started_ago(61),
    );
    let mut no_req_with_undisplayed_raised = super::status::records_request_starts(
        agent("claude", "no_req_raised", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .active_ago(61)
            .turn_started_ago(61),
    );
    no_req_with_undisplayed_raised.raised_ask = Some(raised_without_detail);
    let no_req_snapshot = room_with_agent_panes(vec![no_req_state, no_req_with_undisplayed_raised]);
    for id in ["no_req", "no_req_raised"] {
        let nr_row = row(&no_req_snapshot, id);
        let nr = needs_you(
            rollup_agent(&no_req_snapshot, id),
            Some(nr_row),
            None,
            &Default::default(),
            epoch(),
        )
        .expect("no-request alert");
        assert_eq!(
            (nr.status, nr.clock, nr.ask, nr.since),
            (AgentStatus::Waiting, WaitClock::NoRequest, None, ago(1)),
            "{id}"
        );
    }

    let mut reviewed = agent("codex", "review_shown", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .active_ago(90);
    reviewed.mode = Some(PermissionMode::Auto);
    reviewed.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: AskKind::Permission,
        detail: Some("run cargo test".into()),
        native_key: None,
        since: ago(90),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let reviewed_snapshot = room_with_agent_panes(vec![reviewed]);
    let reviewed_row = row(&reviewed_snapshot, "review_shown");
    let reviewed_attention = needs_you(
        rollup_agent(&reviewed_snapshot, "review_shown"),
        Some(reviewed_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("auto-reviewed permission past deadline");
    assert_eq!(
        (
            reviewed_attention.status,
            reviewed_attention.clock,
            reviewed_attention.ask,
            reviewed_attention.since,
        ),
        (
            AgentStatus::Waiting,
            WaitClock::ReviewShown,
            Some(NeedsYouAsk::Kind(AskKind::Permission)),
            ago(30),
        )
    );

    for kind in [
        AskKind::Question,
        AskKind::Permission,
        AskKind::DiffReview,
        AskKind::PlanApproval,
    ] {
        let mut asked = agent("claude", "asked", AgentStatus::Waiting, 0)
            .worktree("/repo/main")
            .active_ago(120);
        asked.open_ask = Some(OpenAsk {
            extra_questions: 0,
            id: crate::ids::AskId::new(),
            kind,
            detail: Some("confirm".into()),
            native_key: None,
            since: ago(120),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        });
        let asked_snapshot = room_with_agent_panes(vec![asked]);
        let asked_row = row(&asked_snapshot, "asked");
        let attention = needs_you(
            rollup_agent(&asked_snapshot, "asked"),
            Some(asked_row),
            None,
            &Default::default(),
            epoch(),
        )
        .expect("open ask");
        assert_eq!(
            (
                attention.status,
                attention.clock,
                attention.ask,
                attention.since
            ),
            (
                AgentStatus::Waiting,
                WaitClock::Asked,
                Some(NeedsYouAsk::Kind(kind)),
                ago(120),
            ),
            "{kind:?}"
        );
    }

    let failed = agent("claude", "failed_plain", AgentStatus::Failed, 45).active_ago(45);
    let failed_row = row_from_agent(&failed, epoch());
    let failed_attention = needs_you(
        &failed,
        Some(&failed_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("failed plain");
    assert_eq!(
        (
            failed_attention.status,
            failed_attention.clock,
            failed_attention.ask,
            failed_attention.since,
        ),
        (
            AgentStatus::Failed,
            WaitClock::Activity,
            None,
            failed_row.last_activity
        )
    );

    let mut alerted = agent("claude", "alerted", AgentStatus::Running, 45)
        .worktree("/repo/main")
        .active_ago(45);
    alerted.alert = Some(CardAlert {
        text: "check output".into(),
        raised_at: ago(5),
        raised_by: None,
    });
    let alerted_snapshot = room_with_agent_panes(vec![alerted]);
    let alerted_row = row(&alerted_snapshot, "alerted");
    let alerted_attention = needs_you(
        rollup_agent(&alerted_snapshot, "alerted"),
        Some(alerted_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("alerted failed card");
    assert_eq!(
        (
            alerted_attention.status,
            alerted_attention.clock,
            alerted_attention.ask,
            alerted_attention.since,
        ),
        (
            AgentStatus::Failed,
            WaitClock::Activity,
            None,
            alerted_row.last_activity,
        )
    );

    let paused = agent("claude", "paused_plain", AgentStatus::Paused, 45).active_ago(45);
    let paused_row = row_from_agent(&paused, epoch());
    let paused_attention = needs_you(
        &paused,
        Some(&paused_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("paused");
    assert_eq!(
        (
            paused_attention.status,
            paused_attention.clock,
            paused_attention.ask,
            paused_attention.since,
        ),
        (
            AgentStatus::Paused,
            WaitClock::Activity,
            None,
            paused_row.last_activity
        )
    );

    let native_wait = agent("codex", "native_wait", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .active_ago(50)
        .settle(10, TurnSettleOutcome::NativeWait);
    let native_wait_snapshot = room_with_agent_panes(vec![native_wait]);
    let native_wait_row = row(&native_wait_snapshot, "native_wait");
    let native_wait_attention = needs_you(
        rollup_agent(&native_wait_snapshot, "native_wait"),
        Some(native_wait_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("native wait marker");
    assert_eq!(
        (
            native_wait_attention.status,
            native_wait_attention.clock,
            native_wait_attention.ask,
            native_wait_attention.since,
        ),
        (
            AgentStatus::Waiting,
            WaitClock::Activity,
            None,
            native_wait_row.last_activity,
        )
    );

    let plan_proposed = agent("codex", "plan_proposed", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .active_ago(50)
        .settle(10, TurnSettleOutcome::PlanProposed);
    let plan_snapshot = room_with_agent_panes(vec![plan_proposed]);
    let plan_row = row(&plan_snapshot, "plan_proposed");
    let plan_attention = needs_you(
        rollup_agent(&plan_snapshot, "plan_proposed"),
        Some(plan_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("plan proposed marker");
    assert_eq!(
        (
            plan_attention.status,
            plan_attention.clock,
            plan_attention.ask,
            plan_attention.since,
        ),
        (
            AgentStatus::Waiting,
            WaitClock::Activity,
            Some(NeedsYouAsk::Kind(AskKind::PlanApproval)),
            plan_row.last_activity,
        )
    );

    let nested_no_req_state =
        agent("claude", "nested_no_req", AgentStatus::Running, 0).active_ago(75);
    let mut nested_child = sub_agent_from_state(
        &nested_no_req_state,
        epoch(),
        false,
        default_stall_secs() as u32,
    );
    nested_child.status = AgentStatus::Waiting;
    nested_child.turn_error_label =
        Some("sent no request to the model 1m after the prompt; look at its pane".into());
    let nested_attention = needs_you(
        &nested_no_req_state,
        None,
        Some(&nested_child),
        &Default::default(),
        epoch(),
    )
    .expect("rowless nested child no-request line");
    assert_eq!(
        (
            nested_attention.status,
            nested_attention.clock,
            nested_attention.ask,
            nested_attention.since,
        ),
        (
            AgentStatus::Waiting,
            WaitClock::Activity,
            None,
            nested_no_req_state.last_activity,
        )
    );
}

#[test]
fn needs_you_raised_ask_covers_promoted_child_and_no_request_coexistence() {
    use crate::agents::AskKind;
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::store::snapshot::view::model::{NeedsYouAsk, WaitClock};

    let raised = RaisedAsk {
        ask_id: crate::ids::AskId::new(),
        state: RaisedAskState::Open,
        raised_at: ago(25),
        basis_at: ago(30),
        opened_at: Some(ago(20)),
        text: Some("Ship this path?".into()),
        raised_by: Some("@lead".into()),
        brief: None,
    };

    let mut promoted = agent("claude", "promoted", AgentStatus::Success, 0)
        .worktree("/repo/main")
        .active_ago(40)
        .in_pane("%2");
    promoted.parent_agent_id = Some("parent-gone".into());
    promoted.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    promoted.launch_depth = Some(1);
    promoted.turn_ended_at = Some(ago(12));
    promoted.raised_ask = Some(raised.clone());
    let promoted_snapshot = room_with_agent_panes(vec![promoted]);
    let promoted_row = row(&promoted_snapshot, "promoted");
    let promoted_card = promoted_row.as_agent().expect("promoted agent card");
    assert_eq!(promoted_card.overlay_raised_at, Some(ago(12)));
    let promoted_attention = needs_you(
        rollup_agent(&promoted_snapshot, "promoted"),
        Some(promoted_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("promoted child raised ask");
    assert_eq!(
        (
            promoted_attention.status,
            promoted_attention.clock,
            promoted_attention.ask,
            promoted_attention.since,
            promoted_attention.reason.as_deref(),
        ),
        (
            AgentStatus::Waiting,
            WaitClock::Raised,
            Some(NeedsYouAsk::Kind(AskKind::Question)),
            ago(12),
            Some("Ship this path?"),
        )
    );

    let mut no_req = super::status::records_request_starts(
        agent("claude", "no_req_with_raised", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .active_ago(61)
            .turn_started_ago(61),
    );
    no_req.raised_ask = Some(raised);
    let no_req_snapshot = room_with_agent_panes(vec![no_req]);
    let no_req_row = row(&no_req_snapshot, "no_req_with_raised");
    let no_req_attention = needs_you(
        rollup_agent(&no_req_snapshot, "no_req_with_raised"),
        Some(no_req_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("no-request alert with open raised ask");
    assert_eq!(
        (
            no_req_attention.status,
            no_req_attention.clock,
            no_req_attention.ask,
            no_req_attention.since,
        ),
        (AgentStatus::Waiting, WaitClock::NoRequest, None, ago(1))
    );
    assert_eq!(
        no_req_attention.reason.as_deref(),
        no_req_row.turn_error_label()
    );
}

#[test]
fn needs_you_rowless_native_wait_with_open_raised_ask_matches_row_path() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::store::snapshot::view::model::WaitClock;

    let mut state = agent("codex", "native_with_raised", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .active_ago(50)
        .settle(10, TurnSettleOutcome::NativeWait);
    state.raised_ask = Some(RaisedAsk {
        ask_id: crate::ids::AskId::new(),
        state: RaisedAskState::Open,
        raised_at: ago(20),
        basis_at: ago(30),
        opened_at: Some(ago(20)),
        text: Some("Proceed?".into()),
        raised_by: Some("@lead".into()),
        brief: None,
    });

    let snapshot = room_with_agent_panes(vec![state.clone()]);
    let card_row = row(&snapshot, "native_with_raised");
    let with_row = needs_you(
        rollup_agent(&snapshot, "native_with_raised"),
        Some(card_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("native wait row");
    assert_eq!(
        (
            with_row.status,
            with_row.clock,
            with_row.ask,
            with_row.since
        ),
        (
            AgentStatus::Waiting,
            WaitClock::Activity,
            None,
            card_row.last_activity,
        )
    );

    let rowless =
        needs_you(&state, None, None, &Default::default(), epoch()).expect("rowless native wait");
    assert_eq!(
        (rowless.status, rowless.clock, rowless.ask, rowless.since),
        (
            AgentStatus::Waiting,
            WaitClock::Activity,
            None,
            state.last_activity,
        )
    );

    let mut nested = sub_agent_from_state(&state, epoch(), false, default_stall_secs() as u32);
    nested.status = AgentStatus::Waiting;
    let via_child = needs_you(&state, None, Some(&nested), &Default::default(), epoch())
        .expect("nested native wait");
    assert_eq!(
        (
            via_child.status,
            via_child.clock,
            via_child.ask,
            via_child.since
        ),
        (
            AgentStatus::Waiting,
            WaitClock::Activity,
            None,
            state.last_activity,
        )
    );
}

#[test]
fn needs_you_plan_proposed_does_not_misclassify_auto_reviewed_permission() {
    use crate::agents::{AskKind, OpenAsk, PermissionMode};
    use crate::store::snapshot::view::model::{NeedsYouAsk, WaitClock};

    let mut in_review = agent("codex", "auto_in_review", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .active_ago(20)
        .settle(5, TurnSettleOutcome::PlanProposed);
    in_review.mode = Some(PermissionMode::Auto);
    in_review.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: AskKind::Permission,
        detail: Some("run cargo test".into()),
        native_key: None,
        since: ago(20),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let in_review_snapshot = room_with_agent_panes(vec![in_review]);
    let in_review_row = row(&in_review_snapshot, "auto_in_review");
    let in_review_attention = needs_you(
        rollup_agent(&in_review_snapshot, "auto_in_review"),
        Some(in_review_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("in-review permission with plan settle");
    assert_eq!(
        (
            in_review_attention.status,
            in_review_attention.clock,
            in_review_attention.ask,
            in_review_attention.since,
        ),
        (
            AgentStatus::Waiting,
            WaitClock::Activity,
            None,
            in_review_row.last_activity,
        )
    );

    let mut past_review = agent("codex", "auto_past_review", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .active_ago(90)
        .settle(5, TurnSettleOutcome::PlanProposed);
    past_review.mode = Some(PermissionMode::Auto);
    past_review.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: AskKind::Permission,
        detail: Some("run cargo test".into()),
        native_key: None,
        since: ago(90),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let past_review_snapshot = room_with_agent_panes(vec![past_review]);
    let past_review_row = row(&past_review_snapshot, "auto_past_review");
    let past_review_attention = needs_you(
        rollup_agent(&past_review_snapshot, "auto_past_review"),
        Some(past_review_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("past-review permission with plan settle");
    assert_eq!(
        (
            past_review_attention.status,
            past_review_attention.clock,
            past_review_attention.ask,
            past_review_attention.since,
        ),
        (
            AgentStatus::Waiting,
            WaitClock::ReviewShown,
            Some(NeedsYouAsk::Kind(AskKind::Permission)),
            ago(30),
        )
    );

    let held_without_ask = agent("codex", "held_wait", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .active_ago(50)
        .settle(10, TurnSettleOutcome::PlanProposed);
    let held_snapshot = room_with_agent_panes(vec![held_without_ask]);
    let held_row = row(&held_snapshot, "held_wait");
    let held_attention = needs_you(
        rollup_agent(&held_snapshot, "held_wait"),
        Some(held_row),
        None,
        &Default::default(),
        epoch(),
    )
    .expect("held waiting without ask");
    assert_eq!(
        (
            held_attention.status,
            held_attention.clock,
            held_attention.ask,
            held_attention.since,
        ),
        (
            AgentStatus::Waiting,
            WaitClock::Activity,
            None,
            held_row.last_activity,
        )
    );
}

fn row_inbox_key(
    row: &SidebarRow,
    needs: Option<&crate::store::snapshot::view::model::NeedsYou>,
    ordinal: usize,
) -> crate::store::snapshot::view::model::InboxKey {
    crate::store::snapshot::view::model::inbox_key(
        row.attention_status(),
        row.unread,
        row.last_activity,
        needs,
        ordinal,
    )
}

#[test]
fn inbox_key_ranks_tiers_statuses_ages_and_ordinals() {
    use crate::store::snapshot::view::model::{InboxTier, NeedsYou, WaitClock};

    let make_row = |id: &str, status: AgentStatus, unread: bool, activity_ago: i64| {
        let state = agent("claude", id, status, 0).active_ago(activity_ago);
        let mut r = row_from_agent(&state, epoch());
        r.as_agent_mut().unwrap().status = status;
        r.unread = unread;
        r.last_activity = ago(activity_ago);
        r
    };
    let make_needs = |status: AgentStatus, since_ago: i64| NeedsYou {
        status,
        reason: None,
        since: ago(since_ago),
        clock: WaitClock::Asked,
        ask: None,
    };

    let waiting_read = make_row("w_read", AgentStatus::Waiting, false, 10);
    let waiting_unread = make_row("w_unread", AgentStatus::Waiting, true, 5);
    let failed_read = make_row("f_read", AgentStatus::Failed, false, 900);
    let paused_unread = make_row("p_unread", AgentStatus::Paused, true, 800);
    let paused_read = make_row("p_read", AgentStatus::Paused, false, 800);
    let success_unread = make_row("s_unread", AgentStatus::Success, true, 20);
    let idle_read = make_row("i_read", AgentStatus::Idle, false, 500);
    let mut process_unread = SidebarRow {
        checkout: None,
        id: "proc_u".into(),
        name: "cargo".into(),
        pane: None,
        worktree_path: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: true,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: ago(300),
        card: crate::store::snapshot::RowCard::Process(
            crate::store::snapshot::ProcessCard::default(),
        ),
    };
    let mut process_read = process_unread.clone();
    process_read.id = "proc_r".into();
    process_read.unread = false;
    process_unread.unread = true;

    let mut native_failed_parent = make_row("native_fail_parent", AgentStatus::Idle, false, 15);
    let failed_child = child_state(
        "native_fail_parent",
        "native_child",
        AgentStatus::Failed,
        15,
    );
    let mut sub = sub_agent_from_state(&failed_child, epoch(), false, default_stall_secs() as u32);
    sub.provider_native = true;
    sub.status = AgentStatus::Failed;
    native_failed_parent
        .as_agent_mut()
        .unwrap()
        .sub_agents
        .push(sub);

    assert_eq!(
        row_inbox_key(&waiting_read, None, 0).tier(),
        InboxTier::NeedsYou
    );
    assert_eq!(
        row_inbox_key(&waiting_unread, None, 0).tier(),
        InboxTier::NeedsYou
    );
    assert_eq!(
        row_inbox_key(&failed_read, None, 0).tier(),
        InboxTier::NeedsYou
    );
    assert_eq!(
        row_inbox_key(&native_failed_parent, None, 0).tier(),
        InboxTier::NeedsYou
    );
    assert_eq!(
        row_inbox_key(&paused_unread, None, 0).tier(),
        InboxTier::Unread
    );
    assert_eq!(
        row_inbox_key(&success_unread, None, 0).tier(),
        InboxTier::Unread
    );
    assert_eq!(
        row_inbox_key(&process_unread, None, 0).tier(),
        InboxTier::Unread
    );
    assert_eq!(row_inbox_key(&paused_read, None, 0).tier(), InboxTier::Rest);
    assert_eq!(row_inbox_key(&idle_read, None, 0).tier(), InboxTier::Rest);
    assert_eq!(
        row_inbox_key(&process_read, None, 0).tier(),
        InboxTier::Rest
    );

    let waiting_old_ask = make_needs(AgentStatus::Waiting, 300);
    let waiting_mid_ask = make_needs(AgentStatus::Waiting, 100);
    let failed_ancient_ask = make_needs(AgentStatus::Failed, 1000);
    let paused_ancient_ask = make_needs(AgentStatus::Paused, 2000);

    let mut ranked = vec![
        ("rest_ord2", row_inbox_key(&idle_read, None, 2)),
        (
            "rest_ord1_paused",
            row_inbox_key(&paused_read, Some(&paused_ancient_ask), 1),
        ),
        (
            "unread_ord2_paused",
            row_inbox_key(&paused_unread, Some(&paused_ancient_ask), 2),
        ),
        (
            "unread_ord0_success",
            row_inbox_key(&success_unread, None, 0),
        ),
        ("unread_ord1_proc", row_inbox_key(&process_unread, None, 1)),
        (
            "failed_newer_fallback",
            row_inbox_key(&native_failed_parent, None, 0),
        ),
        (
            "failed_older",
            row_inbox_key(&failed_read, Some(&failed_ancient_ask), 9),
        ),
        (
            "waiting_tie_ord5",
            row_inbox_key(&waiting_read, Some(&waiting_mid_ask), 5),
        ),
        (
            "waiting_tie_ord2",
            row_inbox_key(&waiting_unread, Some(&waiting_mid_ask), 2),
        ),
        (
            "waiting_oldest_via_needs",
            row_inbox_key(&waiting_unread, Some(&waiting_old_ask), 8),
        ),
        (
            "waiting_fallback_activity",
            row_inbox_key(&waiting_read, None, 0),
        ),
    ];
    ranked.sort_by_key(|(_, key)| *key);
    let order: Vec<&str> = ranked.into_iter().map(|(label, _)| label).collect();
    assert_eq!(
        order,
        vec![
            "waiting_oldest_via_needs",
            "waiting_tie_ord2",
            "waiting_tie_ord5",
            "waiting_fallback_activity",
            "failed_older",
            "failed_newer_fallback",
            "unread_ord0_success",
            "unread_ord1_proc",
            "unread_ord2_paused",
            "rest_ord1_paused",
            "rest_ord2",
        ]
    );
}

#[test]
fn inbox_key_lifts_failed_native_child_to_failed_key_at_row_activity() {
    use crate::store::snapshot::view::model::InboxTier;

    let snapshot = room_with_agent_panes(vec![
        agent_in("parent", "/repo/main", AgentStatus::Success, 1_000).active_ago(45),
        child_state("parent", "native_child", AgentStatus::Failed, 30),
        agent_in("direct_fail", "/repo/main", AgentStatus::Failed, 1_000).active_ago(30),
    ]);
    let parent_row = row(&snapshot, "parent");
    let direct_fail_row = row(&snapshot, "direct_fail");
    assert_eq!(parent_row.status(), Some(AgentStatus::Success));
    assert_eq!(parent_row.attention_status(), Some(AgentStatus::Failed));
    assert_eq!(parent_row.last_activity, ago(30));
    assert_eq!(direct_fail_row.last_activity, ago(30));

    let key = row_inbox_key(parent_row, None, 7);
    assert_eq!(key, row_inbox_key(direct_fail_row, None, 7));
    assert_eq!(key.tier(), InboxTier::NeedsYou);
}

#[test]
fn needs_you_rowless_child_copies_raised_ask_detail() {
    use crate::agents::AskKind;
    use crate::store::snapshot::view::model::{NeedsYouAsk, WaitClock};

    let mut state = agent("claude", "rowless_raised_detail", AgentStatus::Success, 40);
    state.raised_ask = Some(open_raised_ask("Ship this path?", ago(20)));
    let mut child = sub_agent_from_state(&state, epoch(), false, default_stall_secs() as u32);
    child.status = AgentStatus::Waiting;

    let attention = needs_you(&state, None, Some(&child), &Default::default(), epoch())
        .expect("rowless child with raised ask");
    assert_eq!(
        (
            attention.status,
            attention.clock,
            attention.ask,
            attention.since,
            attention.reason.as_deref(),
        ),
        (
            AgentStatus::Waiting,
            WaitClock::Raised,
            Some(NeedsYouAsk::Kind(AskKind::Question)),
            ago(20),
            Some("Ship this path?"),
        )
    );
}
