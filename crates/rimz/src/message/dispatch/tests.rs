use super::*;

use std::time::Duration;

use crate::agents::AgentStatus;
use crate::ids::{AgentKind, AgentSessionId, PaneId, WorkspaceId};
use crate::pane::PaneRef;

fn dispatch_decision(
    snapshot: &SidebarSnapshot,
    pending: &[MessageRecord],
    target: &ResolvedTarget,
    mode: &PreparedMode,
    now: Timestamp,
) -> DispatchDecision {
    super::dispatch_decision(
        snapshot,
        pending,
        target,
        mode,
        now,
        &CardStatus::from_demotion(crate::agents::ParkDemotion::default()),
    )
}

#[test]
fn completed_permission_cell_allows_unforced_steer_and_interrupt() {
    let mut receiver = agent("session", AgentStatus::Waiting);
    receiver.kind = AgentKind::new_unchecked("codex");
    receiver.mode = Some(crate::agents::PermissionMode::Auto);
    receiver.last_activity = now() - Duration::from_secs(61);
    receiver.waiting_since = Some(receiver.last_activity);
    receiver.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: crate::agents::AskKind::Permission,
        detail: None,
        native_key: None,
        since: receiver.last_activity,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    receiver.context = Some(crate::agents::AgentContext {
        permission_settle: Some(crate::agents::context::PermissionSettle {
            ask_since: receiver.last_activity,
            at: receiver.last_activity + Duration::from_secs(2),
        }),
        ..Default::default()
    });
    let snapshot = snapshot_with_panes(vec![receiver.clone()], Vec::new());
    let channel = context(None);
    let view = resolution(&snapshot, &[], &channel, false);
    let targets = vec![ResolvedTarget {
        pane: None,
        agent: Some(receiver),
    }];
    let mut request = DispatchRequest {
        about_run: None,
        selected: Vec::new(),
        reply_wanted: false,
        premises: crate::store::message::Premise::NONE,
        target: "@session".into(),
        text: "continue".into(),
        target_scope: None,
        current_channel: channel.clone(),
        caller: None,
        sender: MessageSender::Human,
        automated: false,
        allow_fanout: false,
        mux: None,
        force: false,
        auto_compact: None,
        mode: DispatchMode::Steer,
        resuming_recipient: None,
    };
    for mode in [DispatchMode::Steer, DispatchMode::Interrupt] {
        request.mode = mode;
        let prepared = prepare_mode(&request, &view, &targets, &[]);
        assert!(
            prepared.is_ok(),
            "the completed asking cell releases dispatch"
        );
        assert!(
            !deliver::receiver_readiness(
                targets[0].agent.as_ref().unwrap(),
                DeliveryGate::Any,
                false,
                now(),
                &snapshot,
                &view.card_status,
            )
            .waiting
        );
    }
}

#[test]
fn prepare_mode_refuses_unforced_interrupt_for_turn_ended_reserved_pane() {
    let mut receiver = agent("session", AgentStatus::Waiting);
    receiver.kind = AgentKind::new_unchecked("claude");
    receiver.last_activity = now() - Duration::from_secs(10);
    receiver.waiting_since = Some(receiver.last_activity);
    receiver.context = Some(crate::agents::AgentContext {
        turn_error: Some(crate::agents::AgentTurnError {
            model: None,
            ended_turn: true,
            class: crate::agents::TurnErrorClass::Failed,
            at: receiver.last_activity + Duration::from_secs(5),
            label: None,
            refill_at: None,
        }),
        ..crate::agents::AgentContext::new("claude", now())
    });
    assert_eq!(receiver.effective_status(now()), AgentStatus::Failed);
    assert!(receiver.is_awaiting_input());
    assert!(!receiver.is_reviewing_permission(now()));

    let snapshot = snapshot_with_panes(vec![receiver.clone()], Vec::new());
    let channel = context(None);
    let view = resolution(&snapshot, &[], &channel, false);
    let targets = vec![ResolvedTarget {
        pane: None,
        agent: Some(receiver),
    }];
    let mut request = DispatchRequest {
        about_run: None,
        selected: Vec::new(),
        reply_wanted: false,
        premises: crate::store::message::Premise::NONE,
        target: "@session".into(),
        text: "continue".into(),
        target_scope: None,
        current_channel: channel.clone(),
        caller: None,
        sender: MessageSender::Human,
        automated: false,
        allow_fanout: false,
        mux: None,
        force: false,
        auto_compact: None,
        mode: DispatchMode::Interrupt,
        resuming_recipient: None,
    };

    let err = prepare_mode(&request, &view, &targets, &[])
        .err()
        .expect("unforced interrupt must refuse a turn-ended reserved pane");
    assert!(
        matches!(
            err,
            DispatchErr::WaitingOnInput {
                reason: crate::message::InputWait::TurnEnded,
                ..
            }
        ),
        "unexpected error: {err:?}"
    );

    request.force = true;
    assert!(prepare_mode(&request, &view, &targets, &[]).is_ok());
}

#[test]
fn dispatch_copies_only_live_rows_and_the_resuming_child() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id: WorkspaceId::from_project_root(dir.path()),
        project_root: dir.path().into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: dir.path().into(),
        worktree_branch: None,
        session_name: "room".into(),
        mux_hint: None,
    };
    let store = Store::open(
        crate::StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let mut ended = agent("ended", AgentStatus::Idle);
    ended.ended_at = Some(now());
    let mut cached = store.snapshot().unwrap();
    cached.agents = vec![agent("live", AgentStatus::Idle), ended.clone()].into();
    crate::disk::atomic::write_temp_then_rename_cache(
        &store.paths().latest_snapshot().unwrap(),
        &cached,
    )
    .unwrap();
    let frame = store.for_hook_ingress(crate::ids::EventId::new(), now());
    let held = frame.snapshot_cached().unwrap();
    assert_eq!(held.agents.len(), 2);
    let before = crate::store::snapshot::fold_testkit::rollup_rows_materialized();
    let result = dispatch(
        &workspace,
        &frame,
        DispatchRequest {
            about_run: None,
            selected: Vec::new(),
            reply_wanted: false,
            premises: crate::store::message::Premise::NONE,
            target: "@ended".into(),
            text: "resume".into(),
            target_scope: None,
            current_channel: context(None),
            caller: None,
            sender: MessageSender::Human,
            automated: false,
            allow_fanout: false,
            mux: None,
            force: false,
            auto_compact: Some(AutoCompact::Tokens(1)),
            mode: DispatchMode::Boundary {
                gate: DeliveryGate::Done,
                not_before: None,
                after: vec!["@all".into()],
                when: Vec::new(),
            },
            resuming_recipient: Some(ended),
        },
    );
    assert!(matches!(
        result,
        Err(DispatchErr::Condition(ConditionErr::Broadcast { .. }))
    ));
    assert_eq!(
        crate::store::snapshot::fold_testkit::rollup_rows_materialized() - before,
        2,
        "one live row plus the explicit resuming child, not the ended cached row"
    );
    let reused = frame.snapshot_cached().unwrap();
    assert!(std::sync::Arc::ptr_eq(&held.agents, &reused.agents));
    assert_eq!(reused.agents, cached.agents);
}

#[test]
fn fanout_matches_pin_panes_and_round_trip_recorded_agents() {
    let mut pane = owner_pane("unused", Some("coder"));
    pane.agent_id = None;
    let snapshot = snapshot_with_panes(Vec::new(), vec![pane.clone()]);
    let target = ResolvedTarget {
        pane: Some(pane),
        agent: None,
    };
    let matched = target.fanout_match(&snapshot, &context(None));
    assert_eq!(matched.address, "zellij:terminal_1");
    assert!(matched.agent.is_none());

    let snapshot = snapshot_with_panes(Vec::new(), Vec::new());
    let durable = ["session-a", "session-b"].map(|id| {
        let mut agent = agent(id, AgentStatus::Idle);
        set_lane(&mut agent, "B");
        agent
    });
    let channel = context(None);
    for rollup_only in [false, true] {
        let view = resolution(&snapshot, &durable, &channel, rollup_only);
        let (targets, recorded) = view.resolve("@claude#B").unwrap();
        assert_eq!(targets.len(), 2);
        assert!(recorded);
        let matches = targets
            .iter()
            .map(|target| target.fanout_match(&snapshot, &channel))
            .collect::<Vec<_>>();
        assert_ne!(matches[0].address, matches[1].address);
        for (matched, expected) in matches.iter().zip(&durable) {
            assert_eq!(matched.address, format!("@{}", expected.agent_id));
            assert_eq!(matched.agent.as_ref().unwrap().agent_id, expected.agent_id);
            let (resolved, recorded) = view.resolve(&matched.address).unwrap();
            assert_eq!(resolved.len(), 1);
            assert!(recorded);
            assert_eq!(
                resolved[0].agent.as_ref().unwrap().agent_id,
                expected.agent_id
            );
        }
    }
}

#[test]
fn dispatch_park_causes_follow_schedule_conditions_readiness_and_fifo() {
    let mut receiver = resident("session", "terminal_1");
    receiver.status = AgentStatus::Idle;
    let pane = owner_pane("session", None);
    let snapshot = snapshot_with_panes(vec![receiver.clone()], vec![pane.clone()]);
    let target = ResolvedTarget {
        pane: Some(pane),
        agent: Some(receiver.clone()),
    };
    let absent = ResolvedTarget {
        pane: None,
        agent: Some(receiver.clone()),
    };
    let mut mode = PreparedMode {
        resuming: false,
        kind: DeliveryKind::Boundary,
        draft: MessageDraft {
            about_run: None,
            premises: crate::store::message::Premise::NONE,
            body: MessageBody::Prompt,
            gate: DeliveryGate::Done,
            sender: MessageSender::Human,
            automated: false,
            force: false,
            auto_compact: None,
            not_before: None,
            after: Vec::new(),
            when: Vec::new(),
            reply_wanted: false,
        },
    };
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    let parked = |reason| DispatchDecision::Parked {
        reason: Some(reason),
    };
    for kind in [
        DeliveryKind::Boundary,
        DeliveryKind::Steer,
        DeliveryKind::Interrupt,
    ] {
        mode.kind = kind;
        actual.push(dispatch_decision(&snapshot, &[], &absent, &mode, now()));
        expected.push(parked(ParkReason::NoPane));
    }
    mode.kind = DeliveryKind::Boundary;
    mode.draft.not_before = Some(now());
    mode.draft.after = vec![
        AfterCondition {
            kind: receiver.kind.clone(),
            agent_id: "planner".into(),
            agent_name: None,
            launch_id: None,
            address: "@planner".to_owned(),
            met_at: None,
        },
        AfterCondition {
            kind: receiver.kind.clone(),
            agent_id: "reviewer".into(),
            agent_name: None,
            launch_id: None,
            address: "@reviewer".to_owned(),
            met_at: None,
        },
    ];
    mode.draft.when = vec![WhenCondition {
        kind: receiver.kind.clone(),
        agent_id: "coder".into(),
        agent_name: None,
        launch_id: None,
        address: "@coder".to_owned(),
        status: AgentStatus::Idle,
        dwell_secs: 3480,
        met_at: None,
    }];
    actual.push(dispatch_decision(&snapshot, &[], &target, &mode, now()));
    expected.push(parked(ParkReason::Scheduled(now())));
    mode.draft.not_before = None;
    actual.push(dispatch_decision(&snapshot, &[], &target, &mode, now()));
    expected.push(parked(ParkReason::After("@planner".to_owned())));
    for condition in &mut mode.draft.after {
        condition.met_at = Some(now());
    }
    actual.push(dispatch_decision(&snapshot, &[], &target, &mode, now()));
    expected.push(parked(ParkReason::When {
        address: "@coder".to_owned(),
        status: AgentStatus::Idle,
        dwell_secs: 3480,
    }));
    mode.draft.when[0].met_at = Some(now());
    let mut blocker = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/project")),
        &receiver,
        "older".to_owned(),
        DeliveryGate::Done,
    );
    blocker.message_id = "msg_0000000000000001".parse().unwrap();
    for status in [
        crate::store::message::MessageStatus::Queued,
        crate::store::message::MessageStatus::Claimed,
        crate::store::message::MessageStatus::Sent,
    ] {
        blocker.status = status;
        blocker.last_attempt_at = Some(now());
        actual.push(dispatch_decision(
            &snapshot,
            &[blocker.clone()],
            &target,
            &mode,
            now(),
        ));
        expected.push(parked(ParkReason::Behind(blocker.message_id.clone())));
    }
    blocker.body = MessageBody::Command;
    actual.push(dispatch_decision(
        &snapshot,
        &[blocker.clone()],
        &target,
        &mode,
        now(),
    ));
    expected.push(DispatchDecision::Live);
    blocker.status = crate::store::message::MessageStatus::Queued;
    blocker.automated = true;
    blocker.enqueued_at = now() - crate::store::message::DEFAULT_COMMAND_VALIDITY;
    actual.push(dispatch_decision(
        &snapshot,
        &[blocker.clone()],
        &target,
        &mode,
        now(),
    ));
    expected.push(DispatchDecision::Live);
    blocker.enqueued_at += std::time::Duration::from_secs(1);
    actual.push(dispatch_decision(
        &snapshot,
        &[blocker.clone()],
        &target,
        &mode,
        now(),
    ));
    expected.push(parked(ParkReason::Behind(blocker.message_id.clone())));
    blocker.status = crate::store::message::MessageStatus::Sent;
    blocker.body = MessageBody::Prompt;
    for kind in [DeliveryKind::Steer, DeliveryKind::Interrupt] {
        mode.kind = kind;
        actual.push(dispatch_decision(
            &snapshot,
            &[blocker.clone()],
            &target,
            &mode,
            now(),
        ));
        expected.push(DispatchDecision::Live);
    }
    mode.kind = DeliveryKind::Boundary;
    let mut busy = snapshot;
    std::sync::Arc::make_mut(&mut busy.agents)[0].status = AgentStatus::Running;
    actual.push(dispatch_decision(&busy, &[blocker], &target, &mode, now()));
    expected.push(parked(ParkReason::Status(AgentStatus::Running)));
    assert_eq!(actual, expected);
}

#[test]
fn resumed_provider_parks_until_registration_or_the_window() {
    let mut receiver = resident("session", "terminal_1");
    receiver.status = AgentStatus::Idle;
    receiver.resumed_at = Some(now());
    let pane = owner_pane("session", None);
    let mut mode = PreparedMode {
        resuming: false,
        kind: DeliveryKind::Boundary,
        draft: MessageDraft {
            about_run: None,
            premises: crate::store::message::Premise::NONE,
            body: MessageBody::Prompt,
            gate: DeliveryGate::Done,
            sender: MessageSender::Human,
            automated: false,
            force: false,
            auto_compact: None,
            not_before: None,
            after: Vec::new(),
            when: Vec::new(),
            reply_wanted: false,
        },
    };
    let snapshot = snapshot_with_panes(vec![receiver.clone()], vec![pane.clone()]);
    let target = ResolvedTarget {
        pane: Some(pane),
        agent: Some(receiver),
    };
    assert_eq!(
        dispatch_decision(&snapshot, &[], &target, &mode, now()),
        DispatchDecision::Parked {
            reason: Some(ParkReason::ProviderStarting)
        }
    );
    assert_eq!(
        dispatch_decision(
            &snapshot,
            &[],
            &target,
            &mode,
            now() + MessageBody::Prompt.delivery_window()
        ),
        DispatchDecision::Live
    );
    for kind in [DeliveryKind::Steer, DeliveryKind::Interrupt] {
        mode.kind = kind;
        assert_eq!(
            dispatch_decision(&snapshot, &[], &target, &mode, now()),
            DispatchDecision::Live
        );
    }
    mode.kind = DeliveryKind::Boundary;
    let mut registered = snapshot.clone();
    std::sync::Arc::make_mut(&mut registered.agents)[0].resumed_at = None;
    assert_eq!(
        dispatch_decision(&registered, &[], &target, &mode, now()),
        DispatchDecision::Live
    );
    let mut lazy = snapshot;
    std::sync::Arc::make_mut(&mut lazy.agents)[0].kind = AgentKind::new_unchecked("codex");
    std::sync::Arc::make_mut(&mut lazy.agent_panes)[0].kind = lazy.agents[0].kind.clone();
    let target = ResolvedTarget {
        pane: Some(lazy.agent_panes[0].clone()),
        agent: Some(lazy.agents[0].clone()),
    };
    assert_eq!(
        dispatch_decision(&lazy, &[], &target, &mode, now()),
        DispatchDecision::Parked {
            reason: Some(ParkReason::ProviderStarting)
        }
    );
    assert_eq!(
        dispatch_decision(
            &lazy,
            &[],
            &target,
            &mode,
            now() + MessageBody::Prompt.delivery_window()
        ),
        DispatchDecision::Live
    );
}

#[test]
fn dispatch_decision_holds_every_urgency_for_hibernating_agent() {
    let mut hibernating = resident("session", "terminal_1");
    hibernating.status = AgentStatus::Success;
    hibernating.hibernation = Some(crate::agents::state::Hibernation {
        since: now(),
        reclaimed_bytes: 4096,
        wake_error: None,
        next_wake_at: None,
    });
    let pane = owner_pane("session", None);
    let mut mode = PreparedMode {
        resuming: false,
        kind: DeliveryKind::Boundary,
        draft: MessageDraft {
            about_run: None,
            premises: crate::store::message::Premise::NONE,
            body: MessageBody::Prompt,
            gate: DeliveryGate::Done,
            sender: MessageSender::Human,
            automated: false,
            force: false,
            auto_compact: None,
            not_before: None,
            after: Vec::new(),
            when: Vec::new(),
            reply_wanted: false,
        },
    };
    let snapshot = snapshot_with_panes(vec![hibernating.clone()], vec![pane.clone()]);
    let target = ResolvedTarget {
        pane: Some(pane),
        agent: Some(hibernating),
    };
    for kind in [
        DeliveryKind::Boundary,
        DeliveryKind::Steer,
        DeliveryKind::Interrupt,
    ] {
        for force in [false, true] {
            mode.kind = kind;
            mode.draft.force = force;
            assert_eq!(
                dispatch_decision(&snapshot, &[], &target, &mode, now()),
                DispatchDecision::Parked {
                    reason: Some(ParkReason::ProviderStarting),
                },
                "hibernating receiver must park {kind:?} (force={force}) at ProviderStarting"
            );
        }
    }

    let next_at = now() + jiff::SignedDuration::from_mins(2);
    let mut target = target;
    target
        .agent
        .as_mut()
        .and_then(|agent| agent.hibernation.as_mut())
        .unwrap()
        .next_wake_at = Some(next_at);
    let snapshot = snapshot_with_panes(
        target.agent.iter().cloned().collect(),
        target.pane.iter().cloned().collect(),
    );
    for kind in [DeliveryKind::Boundary, DeliveryKind::Steer] {
        mode.kind = kind;
        assert_eq!(
            dispatch_decision(&snapshot, &[], &target, &mode, now()),
            DispatchDecision::Parked {
                reason: Some(ParkReason::WakeRefused { next_at }),
            },
            "a refused receiver must name its next try for {kind:?}"
        );
    }
}

#[test]
fn queue_preflight_checks_the_target_account_home() {
    let temp = tempfile::tempdir().unwrap();
    let ambient = std::collections::BTreeMap::from([(
        "HOME".to_owned(),
        temp.path().join("u").to_string_lossy().into_owned(),
    )]);
    let mut target = agent("session", AgentStatus::Idle);
    target.login = Some("work".parse().unwrap());
    let login = crate::agents::ProviderLogin::named(
        target.kind.clone(),
        target.login.clone().unwrap(),
        temp.path().join("work"),
    )
    .unwrap();
    let login_env = login.env(&ambient);
    assert!(matches!(
        preflight_queue_hooks(&target, &login_env),
        Err(DispatchErr::HooksMissing { .. })
    ));
    crate::agents::find_definition(target.kind.as_str())
        .unwrap()
        .install_hooks(&login_env, Default::default())
        .unwrap();
    assert!(preflight_queue_hooks(&target, &login_env).is_ok());
    assert!(matches!(
        preflight_queue_hooks(&target, &ambient),
        Err(DispatchErr::HooksMissing { .. })
    ));
}

#[test]
fn deepseek_resume_follow_up_uses_hook_preflight_and_reported_resume_start() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id: WorkspaceId::from_project_root(dir.path()),
        project_root: dir.path().into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: dir.path().into(),
        worktree_branch: None,
        session_name: "room".into(),
        mux_hint: None,
    };
    let store = Store::open(
        crate::StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let mut receiver = agent("session", AgentStatus::Idle);
    receiver.kind = AgentKind::new_unchecked("deepseek");
    assert_eq!(ResumeStart::of(&receiver.kind), ResumeStart::Reported);

    let result = dispatch(
        &workspace,
        &store,
        DispatchRequest {
            target: "@session".into(),
            text: "follow up after resume".into(),
            target_scope: None,
            current_channel: context(None),
            caller: None,
            sender: MessageSender::Human,
            automated: false,
            allow_fanout: false,
            mux: None,
            force: false,
            auto_compact: None,
            mode: DispatchMode::Boundary {
                gate: DeliveryGate::Done,
                not_before: None,
                after: Vec::new(),
                when: Vec::new(),
            },
            resuming_recipient: Some(receiver.clone()),
            reply_wanted: false,
            premises: Premise::NONE,
            about_run: None,
            selected: Vec::new(),
        },
    );
    assert!(matches!(
        result,
        Err(DispatchErr::HooksMissing { kind }) if kind == "deepseek"
    ));

    let login_env = std::collections::BTreeMap::from([
        ("HOME".to_owned(), dir.path().to_string_lossy().into_owned()),
        ("PATH".to_owned(), String::new()),
    ]);
    crate::agents::find_definition("deepseek")
        .unwrap()
        .install_hooks(&login_env, Default::default())
        .unwrap();
    assert!(preflight_queue_hooks(&receiver, &login_env).is_ok());
}

#[test]
fn condition_broadcast_is_typed_before_resolution() {
    let snapshot = snapshot_with_panes(Vec::new(), Vec::new());
    let err = resolution(&snapshot, &[], &context(None), false)
        .condition_target(ConditionKind::When, "@all", "@all idle 1m")
        .expect_err("broadcast condition must fail");
    assert!(matches!(
        err,
        DispatchErr::Condition(ConditionErr::Broadcast {
            kind: ConditionKind::When,
            ..
        })
    ));
}

#[test]
fn provisional_pane_skips_readiness_gate() {
    let launch = agent("launch_pending", AgentStatus::Running);
    let pane = pane_only("terminal_1", "coder");
    let snapshot = snapshot_with_panes(vec![launch.clone()], vec![pane.clone()]);
    let binding = crate::address::pane_binding(&snapshot, &pane).unwrap();
    assert!(binding.agent.is_some() && binding.exact_agent.is_none());
    let target = ResolvedTarget {
        pane: Some(pane),
        agent: Some(launch),
    };
    assert!(target.bound(&snapshot).is_none());
    let mode = PreparedMode {
        resuming: false,
        kind: DeliveryKind::Boundary,
        draft: MessageDraft {
            about_run: None,
            premises: crate::store::message::Premise::NONE,
            body: MessageBody::Prompt,
            gate: DeliveryGate::Done,
            sender: MessageSender::Human,
            automated: false,
            force: false,
            auto_compact: None,
            not_before: None,
            after: Vec::new(),
            when: Vec::new(),
            reply_wanted: false,
        },
    };

    assert_eq!(
        dispatch_decision(&snapshot, &[], &target, &mode, now()),
        DispatchDecision::Live
    );
}

#[test]
fn agent_sender_inherits_exact_named_sessions_turn_openers() {
    let opener = MessageId::parse("msg_0123456789abcdef").unwrap();
    let mut agent = agent("sess-1", AgentStatus::Running);
    agent.name = Some("coder".to_owned());
    let mut context = crate::agents::AgentContext::new("codex", now());
    context.turn_opened_by = vec![opener.clone()];
    agent.context = Some(context);
    let snapshot = SidebarSnapshot::build_with_agents(workspace_id(), vec![agent], now());
    let sender = MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: Some("coder".to_owned()),
        profile: None,
        role: None,
        channel: Some(crate::ids::LaneName::dashed("chat")),
    };
    assert_eq!(turn_openers_for_sender(&snapshot, &sender), vec![opener]);
    assert!(turn_openers_for_sender(&snapshot, &MessageSender::Human).is_empty());
    assert!(
        turn_openers_for_sender(
            &snapshot,
            &MessageSender::Subagent {
                kind: AgentKind::new_unchecked("codex"),
                name: "child".to_owned(),
            },
        )
        .is_empty()
    );
}

#[test]
fn agent_sender_turn_openers_follow_the_senders_session_before_its_name() {
    let opener = |n: u64| MessageId::parse(&format!("msg_{n:016x}")).unwrap();
    let row = |id: &str, channel: &str, n: u64| {
        let mut agent = named_agent(id, "coder", channel);
        let mut context = crate::agents::AgentContext::new("claude", now());
        context.turn_opened_by = vec![opener(n)];
        agent.context = Some(context);
        agent
    };
    let docs = row("sess-docs", "docs", 1);
    let auth = row("sess-auth", "auth", 2);
    let sender = |agent_id: Option<&str>, channel: Option<String>| MessageSender::Agent {
        agent_id: agent_id.map(Into::into),
        kind: AgentKind::new_unchecked("claude"),
        name: Some("coder".to_owned()),
        profile: None,
        role: None,
        channel: channel.map(|channel| crate::ids::LaneName::dashed(&channel)),
    };
    for rows in [
        vec![docs.clone(), auth.clone()],
        vec![auth.clone(), docs.clone()],
    ] {
        let snapshot = SidebarSnapshot::build_with_agents(workspace_id(), rows, now());
        assert_eq!(
            turn_openers_for_sender(&snapshot, &sender(Some("sess-auth"), None)),
            vec![opener(2)],
            "the sender's session wins over row order"
        );
        assert!(
            turn_openers_for_sender(&snapshot, &sender(Some("sess-stale"), None)).is_empty(),
            "a stale id names no row"
        );
        assert_eq!(
            turn_openers_for_sender(&snapshot, &sender(None, auth.lane_name().map(String::from))),
            vec![opener(2)],
            "duplicate names resolve by the recorded channel"
        );
        assert!(
            turn_openers_for_sender(&snapshot, &sender(None, None)).is_empty(),
            "duplicate names without a channel name no row"
        );
        assert!(
            turn_openers_for_sender(&snapshot, &sender(None, Some("gone".to_owned()))).is_empty(),
            "duplicate names with an unmatched channel name no row"
        );
    }
    let snapshot = SidebarSnapshot::build_with_agents(workspace_id(), vec![docs], now());
    assert_eq!(
        turn_openers_for_sender(&snapshot, &sender(None, None)),
        vec![opener(1)],
        "a name only one row holds needs no channel"
    );
}

#[test]
fn co_resident_session_resolves_to_one_pane_backed_recipient() {
    let older = resident("sess-older", "terminal_1");
    let owner = resident("sess-owner", "terminal_1");
    let durable = vec![older.clone(), owner.clone()];
    let pane = owner_pane("sess-owner", Some("coder"));
    let snapshot = snapshot_with_panes(vec![older, owner], vec![pane]);

    let (targets, recorded) = resolution(&snapshot, &durable, &context(Some("project")), false)
        .resolve("@coder")
        .unwrap();

    assert!(!recorded);
    assert_eq!(targets.len(), 1);
    assert_eq!(
        targets[0]
            .agent
            .as_ref()
            .map(|agent| agent.agent_id.as_str()),
        Some("sess-owner")
    );
    assert!(targets[0].pane.is_some());
}

#[test]
fn durable_fallback_drops_shadowed_co_resident_session() {
    let durable = vec![
        resident("sess-older", "terminal_1"),
        resident("sess-owner", "terminal_1"),
    ];
    let snapshot = snapshot_with_panes(Vec::new(), vec![owner_pane("sess-owner", None)]);

    for rollup_only in [false, true] {
        let (targets, recorded) =
            resolution(&snapshot, &durable, &context(Some("project")), rollup_only)
                .resolve("@coder")
                .unwrap();
        assert!(recorded);
        assert_eq!(targets.len(), 1);
        assert_eq!(
            targets[0]
                .agent
                .as_ref()
                .map(|agent| agent.agent_id.as_str()),
            Some("sess-owner")
        );
    }

    assert!(matches!(
        resolution(&snapshot, &durable, &context(None), false).resolve("@sess-older"),
        Err(TargetErr::NoMatch { .. })
    ));
}

#[test]
fn agent_broadcast_excludes_only_the_caller_after_channel_resolution() {
    let mut caller = named_agent("caller", "planner", "project");
    caller.launch_id = Some(AgentSessionId::from("launch-planner"));
    let first_peer = named_agent("first-peer", "coder", "project");
    let second_peer = named_agent("second-peer", "reviewer", "project");
    let other_channel = named_agent("other-channel", "docs", "docs");
    let durable = vec![
        caller.clone(),
        first_peer.clone(),
        second_peer.clone(),
        other_channel,
    ];
    let snapshot = snapshot_with_panes(durable.clone(), Vec::new());
    let (mut targets, _) = resolution(&snapshot, &durable, &context(None), false)
        .resolve("@all#project")
        .unwrap();

    exclude_broadcast_caller(
        "@all#project",
        &mut targets,
        &durable,
        Some(&launch_caller("launch-planner")),
        None,
    )
    .unwrap();

    let ids = targets
        .iter()
        .filter_map(|target| target.agent.as_ref())
        .map(|agent| agent.agent_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["first-peer", "second-peer"]);
}

#[test]
fn exact_self_handle_is_not_broadcast_filtered() {
    let mut caller = named_agent("caller", "planner", "project");
    caller.launch_id = Some(AgentSessionId::from("launch-planner"));
    let durable = vec![caller];
    let snapshot = snapshot_with_panes(durable.clone(), Vec::new());
    let (mut targets, _) = resolution(&snapshot, &durable, &context(Some("project")), false)
        .resolve("@planner")
        .unwrap();

    exclude_broadcast_caller(
        "@planner",
        &mut targets,
        &durable,
        Some(&launch_caller("launch-planner")),
        None,
    )
    .unwrap();

    assert_eq!(targets.len(), 1);
    assert_eq!(
        targets[0]
            .agent
            .as_ref()
            .map(|agent| agent.agent_id.as_str()),
        Some("caller")
    );
}

#[test]
fn explicit_selector_fanout_keeps_the_caller() {
    let mut caller = named_agent("caller", "planner", "project");
    caller.launch_id = Some(AgentSessionId::from("launch-planner"));
    let peer = named_agent("peer", "coder", "project");
    let durable = vec![caller, peer];
    let snapshot = snapshot_with_panes(durable.clone(), Vec::new());
    let (mut targets, _) = resolution(&snapshot, &durable, &context(Some("project")), false)
        .resolve("@claude")
        .unwrap();

    exclude_broadcast_caller(
        "@claude",
        &mut targets,
        &durable,
        Some(&launch_caller("launch-planner")),
        None,
    )
    .unwrap();

    assert_eq!(targets.len(), 2);
}

#[test]
fn broadcast_excludes_a_legacy_pane_only_caller() {
    let caller_pane = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let mut caller = named_agent("caller", "planner", "project");
    caller.pane = Some(PaneRef::from_id(caller_pane.clone()));
    let durable = vec![caller];
    let snapshot = snapshot_with_panes(
        Vec::new(),
        vec![
            pane_only("terminal_1", "planner"),
            pane_only("terminal_2", "coder"),
        ],
    );
    let legacy = crate::harness::ancestry::CallerIdentity {
        kind: AgentKind::new_unchecked("claude"),
        launch_id: None,
        pane_id: Some(caller_pane),
        name: None,
        profile: None,
        role: None,
    };
    let (mut targets, _) = resolution(&snapshot, &durable, &context(Some("project")), false)
        .resolve("@all")
        .unwrap();

    exclude_broadcast_caller("@all", &mut targets, &durable, Some(&legacy), None).unwrap();

    assert_eq!(targets.len(), 1);
    assert_eq!(
        targets[0].pane.as_ref().map(|pane| pane.pane_id.as_str()),
        Some("zellij:terminal_2")
    );
}

#[test]
fn solo_agent_broadcast_reports_no_peers() {
    let mut caller = named_agent("caller", "planner", "project");
    caller.launch_id = Some(AgentSessionId::from("launch-planner"));
    let durable = vec![caller];
    let snapshot = snapshot_with_panes(durable.clone(), Vec::new());
    let (mut targets, _) = resolution(&snapshot, &durable, &context(Some("project")), false)
        .resolve("@all")
        .unwrap();
    let channel = "project".to_owned();

    let err = exclude_broadcast_caller(
        "@all",
        &mut targets,
        &durable,
        Some(&launch_caller("launch-planner")),
        Some(channel.as_str()),
    )
    .expect_err("the caller is not its own peer");

    assert!(matches!(
        &err,
        DispatchErr::NoPeers {
            channel: Some(channel)
        } if channel == "project"
    ));
    assert!(
        err.to_string()
            .starts_with("no other agents in the current channel")
    );
}

fn workspace_id() -> WorkspaceId {
    WorkspaceId::parse("ws_000000000000000000000000").unwrap()
}

fn resolution<'a>(
    snapshot: &'a SidebarSnapshot,
    durable_agents: &'a [AgentState],
    channel: &'a AddressContext,
    rollup_only: bool,
) -> ResolutionView<'a> {
    ResolutionView {
        snapshot,
        card_status: CardStatus::from_demotion(crate::agents::ParkDemotion::default()),
        durable_agents,
        scope: None,
        channel,
        project_root: None,
        rollup_only,
    }
}

fn context(channel: Option<&str>) -> AddressContext {
    AddressContext {
        channel: channel.map(|channel| channel.parse().unwrap()),
        origin: crate::address::ChannelOrigin::Stamped,
    }
}

fn snapshot_with_panes(agents: Vec<AgentState>, panes: Vec<PaneAgent>) -> SidebarSnapshot {
    let mut snapshot = SidebarSnapshot::build_with_agents(workspace_id(), agents, now());
    snapshot.agent_panes = panes.into();
    snapshot
}

fn agent(id: &str, status: AgentStatus) -> AgentState {
    let mut agent = AgentState::stub("claude", id, status);
    agent.worktree_path = Some("/repo/project".to_owned());
    agent.worktree_branch = Some("project".to_owned());
    agent.lane = Some(crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        "/repo/project",
    ));
    agent
}

fn set_lane(agent: &mut AgentState, channel: &str) {
    let own = agent.lane.take().expect("fixture lane").own_lane();
    agent.lane = Some(own.named(channel.parse().expect("lane name")));
    agent.channel = Some(channel.to_owned());
}

fn named_agent(id: &str, name: &str, channel: &str) -> AgentState {
    let mut agent = agent(id, AgentStatus::Running);
    agent.name = Some(name.to_owned());
    set_lane(&mut agent, channel);
    agent.worktree_branch = Some(channel.to_owned());
    agent
}

fn launch_caller(launch_id: &str) -> crate::harness::ancestry::CallerIdentity {
    crate::harness::ancestry::CallerIdentity {
        kind: AgentKind::new_unchecked("claude"),
        launch_id: Some(AgentSessionId::from(launch_id)),
        pane_id: None,
        name: None,
        profile: None,
        role: None,
    }
}

fn resident(id: &str, pane: &str) -> AgentState {
    let mut agent = agent(id, AgentStatus::Running);
    agent.role = Some("coder".to_owned());
    agent.pane = Some(PaneRef::from_id(PaneId::from_parts(MuxName::Zellij, pane)));
    agent
}

fn owner_pane(id: &str, role: Option<&str>) -> PaneAgent {
    PaneAgent {
        checkout: None,
        root_lane: false,
        lane: Some(crate::ids::Lane::own(
            crate::ids::LaneHome::Worktree,
            "/repo/project",
        )),
        kind: AgentKind::new_unchecked("claude"),
        kind_ordinal: Some(2),
        name: Some("owner".to_owned()),
        name_explicit: false,
        profile: None,
        role: role.map(ToOwned::to_owned),
        channel: None,
        agent_id: Some(AgentSessionId::from(id)),
        pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_1"),
        pane_pid: None,
        worktree_path: Some("/repo/project".to_owned()),
        worktree_branch: Some("project".to_owned()),
    }
}

fn pane_only(pane: &str, role: &str) -> PaneAgent {
    PaneAgent {
        pane_id: PaneId::from_parts(MuxName::Zellij, pane),
        agent_id: None,
        role: Some(role.to_owned()),
        worktree_path: Some("/repo/project".to_owned()),
        worktree_branch: Some("project".to_owned()),
        ..owner_pane("", None)
    }
}

fn now() -> Timestamp {
    Timestamp::UNIX_EPOCH
}

#[test]
fn conditions_record_the_watched_agents_launch() {
    let mut watched = agent("sess-planner", AgentStatus::Running);
    watched.name = Some("planner".to_owned());
    watched.launch_id = Some(AgentSessionId::from("launch_planner"));
    let snapshot = snapshot_with_panes(vec![watched.clone()], Vec::new());
    let channel = context(None);
    let view = resolution(&snapshot, std::slice::from_ref(&watched), &channel, false);
    let when = resolve_when(
        &view,
        &[WhenRequest {
            address: "@planner".to_owned(),
            status: AgentStatus::Idle,
            dwell_secs: 60,
            expression: "@planner idle 1m".to_owned(),
        }],
    )
    .unwrap();
    let after = resolve_after(
        &view,
        &[],
        &["@planner".to_owned()],
        DeliveryGate::Done,
        &[],
    )
    .unwrap();
    assert_eq!(when[0].launch_id, watched.launch_id);
    assert_eq!(after[0].launch_id, watched.launch_id);
}

#[test]
fn resume_start_follows_what_the_kind_reports_on_resume() {
    let start = |kind| ResumeStart::of(&AgentKind::new_unchecked(kind));
    assert_eq!(start("claude"), ResumeStart::Reported);
    assert_eq!(start("codex"), ResumeStart::Timed);
    assert_eq!(start("droid"), ResumeStart::Timed);
}

#[test]
fn bare_harness_target_loads_kind_base_smart_compact_and_no_agent_skips_machine_config() {
    let mut bare = agent("codex-bare", AgentStatus::Idle);
    bare.kind = AgentKind::new_unchecked("codex");
    bare.profile = None;
    bare.team = None;
    bare.record = None;
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::write(
        home.path().join("agents/codex.md"),
        "---\ndescription: Codex base\ntools: [Read]\nsmart-compact: 60k\n---\nCodex house.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .unwrap();
    let snapshot = SidebarSnapshot::build_with_agents(
        crate::ids::WorkspaceId::from_project_root(home.path()),
        vec![bare.clone()],
        Timestamp::now(),
    );
    let target = ResolvedTarget {
        agent: Some(bare),
        pane: None,
    };

    let mut loaded_machine = false;
    let defaults = CompactDefaults::load_with(
        home.path(),
        &snapshot,
        std::slice::from_ref(&target),
        || panic!("agent target must not take the no-agent fast path"),
        || {
            loaded_machine = true;
            &machine
        },
    );
    assert!(loaded_machine);
    assert_eq!(
        defaults.resolve_for(&target, &snapshot),
        Some(AutoCompact::Tokens(60_000))
    );

    let unbound = ResolvedTarget {
        agent: None,
        pane: None,
    };
    let fast = CompactDefaults::load_with(
        home.path(),
        &snapshot,
        std::slice::from_ref(&unbound),
        || Some(AutoCompact::Tokens(258_000)),
        || -> &MachineConfig { panic!("no-agent fast path must not read machine config") },
    );
    assert_eq!(
        fast.resolve_for(&unbound, &snapshot),
        Some(AutoCompact::Tokens(258_000))
    );
}

#[test]
fn delivery_policy_preserves_original_urgency_and_force() {
    assert_eq!(
        deliver::DeliveryPolicy::new(DeliveryKind::Boundary, false),
        deliver::DeliveryPolicy::Boundary
    );
    assert_eq!(
        deliver::DeliveryPolicy::new(DeliveryKind::Steer, false),
        deliver::DeliveryPolicy::Steer { force: false }
    );
    assert_eq!(
        deliver::DeliveryPolicy::new(DeliveryKind::Steer, true),
        deliver::DeliveryPolicy::Steer { force: true }
    );
    assert_eq!(
        deliver::DeliveryPolicy::new(DeliveryKind::Interrupt, false),
        deliver::DeliveryPolicy::Interrupt { force: false }
    );
    assert_eq!(
        deliver::DeliveryPolicy::new(DeliveryKind::Interrupt, true),
        deliver::DeliveryPolicy::Interrupt { force: true }
    );
}

#[test]
fn is_per_target_err_separates_pane_failures_from_room_wide_errors() {
    use crate::disk::atomic::AtomicErr;
    use crate::harness::hibernate::{HibernateErr, ReleaseFrozenErr};
    use crate::mux::MuxErr;
    use crate::store::StoreErr;
    use crate::store::hibernate::HibernateRecordErr;
    use std::path::PathBuf;

    let io_err = || std::io::Error::other("boom");
    let store_err = || StoreErr::Io {
        path: PathBuf::from("store"),
        source: io_err(),
    };
    let atomic_err = || AtomicErr::Exists {
        path: PathBuf::from("cache"),
    };
    let send = |err: send::SendErr| DispatchErr::Deliver(deliver::DeliverErr::Send(err));

    assert!(is_per_target_err(&DispatchErr::NoDurableSession {
        label: "@codex".to_owned(),
    }));
    assert!(is_per_target_err(&send(send::SendErr::Mux(
        MuxErr::Command {
            program: "zellij".to_owned(),
            args: "action write".to_owned(),
            stderr: "failed".to_owned(),
        }
    ))));
    assert!(is_per_target_err(&send(send::SendErr::TypingHeld {
        until: Timestamp::now(),
    })));
    assert!(is_per_target_err(&send(send::SendErr::Deferred {
        reason: "busy".to_owned(),
    })));
    assert!(is_per_target_err(&send(send::SendErr::Unsupported {
        kind: AgentKind::new_unchecked("fixture"),
        request: crate::agents::DeliverRequest::Interrupt,
    })));
    assert!(is_per_target_err(&send(send::SendErr::Hibernate(
        HibernateErr::ReleaseFrozen(ReleaseFrozenErr::Io(io_err()))
    ))));
    assert!(is_per_target_err(&send(send::SendErr::Hibernate(
        HibernateErr::StopTimeout
    ))));

    assert!(!is_per_target_err(&DispatchErr::RecipientBecameLive));
    assert!(!is_per_target_err(&DispatchErr::Store(store_err())));
    assert!(!is_per_target_err(&DispatchErr::Deliver(
        deliver::DeliverErr::Store(store_err())
    )));
    assert!(!is_per_target_err(&DispatchErr::Deliver(
        deliver::DeliverErr::Atomic(atomic_err())
    )));
    assert!(!is_per_target_err(&DispatchErr::Deliver(
        deliver::DeliverErr::Lock(crate::disk::lock::LockErr::Open {
            path: PathBuf::from("pane"),
            source: io_err(),
        })
    )));
    assert!(!is_per_target_err(&send(send::SendErr::Store(store_err()))));
    assert!(!is_per_target_err(&send(send::SendErr::Hibernate(
        HibernateErr::Store(store_err())
    ))));
    assert!(!is_per_target_err(&send(send::SendErr::Hibernate(
        HibernateErr::Cache(atomic_err())
    ))));
    assert!(!is_per_target_err(&send(send::SendErr::Hibernate(
        HibernateErr::Record(HibernateRecordErr::Atomic(atomic_err()))
    ))));
}

fn hibernating_wake_target(id: &str, name: &str, pane: &str) -> ResolvedTarget {
    let mut receiver = agent(id, AgentStatus::Idle);
    receiver.kind = AgentKind::new_unchecked("deepseek");
    receiver.name = Some(name.to_owned());
    receiver.hibernation_transition = true;
    let mut pane_agent = pane_only(pane, "coder");
    pane_agent.kind = AgentKind::new_unchecked("deepseek");
    pane_agent.name = Some(name.to_owned());
    ResolvedTarget {
        pane: Some(pane_agent),
        agent: Some(receiver),
    }
}

fn install_deepseek_hooks_for_this_process(dir: &Path) {
    let dsh_home = dir.join("dsh");
    let login_env = std::collections::BTreeMap::from([
        ("HOME".to_owned(), dir.to_string_lossy().into_owned()),
        (
            "DSH_HOME".to_owned(),
            dsh_home.to_string_lossy().into_owned(),
        ),
        ("PATH".to_owned(), String::new()),
    ]);
    crate::agents::find_definition("deepseek")
        .unwrap()
        .install_hooks(&login_env, Default::default())
        .unwrap();
    #[expect(
        unsafe_code,
        reason = "nextest runs each test in its own process, so process env edits are isolated"
    )]
    unsafe {
        std::env::set_var("DSH_HOME", &dsh_home);
    }
}

fn wake_test_store(dir: &Path) -> (ResolvedWorkspace, Store) {
    install_deepseek_hooks_for_this_process(dir);
    let workspace = ResolvedWorkspace {
        workspace_id: WorkspaceId::from_project_root(dir),
        project_root: dir.into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: dir.into(),
        worktree_branch: None,
        session_name: "room".into(),
        mux_hint: None,
    };
    let store = Store::open(
        crate::StatePaths::under(workspace.workspace_id.clone(), dir).unwrap(),
        crate::RuntimePaths::under(workspace.workspace_id.clone(), dir).unwrap(),
    )
    .unwrap();
    (workspace, store)
}

fn steer_prepared_mode() -> PreparedMode {
    PreparedMode {
        kind: DeliveryKind::Steer,
        resuming: false,
        draft: MessageDraft {
            about_run: None,
            premises: crate::store::message::Premise::NONE,
            body: MessageBody::Prompt,
            gate: DeliveryGate::Done,
            sender: MessageSender::Human,
            automated: false,
            force: false,
            auto_compact: None,
            not_before: None,
            after: Vec::new(),
            when: Vec::new(),
            reply_wanted: false,
        },
    }
}

#[test]
fn fanout_wake_failure_keeps_queued_outcome_records_warning_and_continues() {
    use crate::harness::hibernate::{HibernateErr, ReleaseFrozenErr};

    let dir = tempfile::tempdir().unwrap();
    let (workspace, store) = wake_test_store(dir.path());
    let first = hibernating_wake_target("sess-asleep-a", "asleep-a", "terminal_1");
    let second = hibernating_wake_target("sess-asleep-b", "asleep-b", "terminal_2");
    let snapshot = snapshot_with_panes(Vec::new(), Vec::new());
    let card_status = CardStatus::from_demotion(crate::agents::ParkDemotion::default());
    let state = DispatchState {
        workspace: &workspace,
        store: &store,
        snapshot: &snapshot,
        card_status: &card_status,
        pending: &[],
        scope_channel: None,
        in_reply_to: &[],
        compact_defaults: None,
        soft_wake: false,
    };
    let mode = steer_prepared_mode();
    let targets = [first, second];
    let first_pane = targets[0].pane.as_ref().unwrap().pane_id.clone();
    let second_pane = targets[1].pane.as_ref().unwrap().pane_id.clone();
    let expected_label = targets[0].label(&snapshot);
    let expected_err = DispatchErr::Deliver(deliver::DeliverErr::Send(send::SendErr::Hibernate(
        HibernateErr::StopTimeout,
    )))
    .to_string();
    let mut missed = Vec::new();
    let mut woken = Vec::new();

    let batch = dispatch_targets_with_wake(
        &state,
        &targets,
        "status?",
        &mode,
        false,
        &mut missed,
        |_, pane_id, _, _| {
            woken.push(pane_id.clone());
            if *pane_id == first_pane {
                Err(DispatchErr::Deliver(deliver::DeliverErr::Send(
                    send::SendErr::Hibernate(HibernateErr::StopTimeout),
                )))
            } else {
                Ok(())
            }
        },
    )
    .unwrap();

    assert_eq!(woken, vec![first_pane, second_pane]);
    assert!(
        missed.is_empty(),
        "wake warning must stay out of missed: {missed:?}"
    );
    assert_eq!(batch.outcomes.len(), 2);
    let first_id = match &batch.outcomes[0].status {
        DispatchStatus::Queued { reason } => {
            assert_eq!(batch.outcomes[0].label, expected_label);
            assert_eq!(*reason, Some(ParkReason::ProviderStarting));
            batch.outcomes[0].message_id.clone()
        }
        other => panic!("expected first outcome to remain Queued, got {other:?}"),
    };
    assert!(matches!(
        &batch.outcomes[1].status,
        DispatchStatus::Queued {
            reason: Some(ParkReason::ProviderStarting),
        }
    ));
    assert_eq!(
        batch.wake_warnings,
        vec![(
            expected_label,
            format!("queued ({}), wake failed: {expected_err}", first_id.shown()),
        )]
    );
    let pending = store.list_pending_messages().unwrap();
    assert_eq!(
        pending.len(),
        2,
        "both targets must have persisted queued records: {pending:?}"
    );

    let sel_dir = tempfile::tempdir().unwrap();
    let (sel_workspace, sel_store) = wake_test_store(sel_dir.path());
    let selected = [hibernating_wake_target(
        "sess-asleep-sel",
        "asleep-sel",
        "terminal_3",
    )];
    let sel_state = DispatchState {
        workspace: &sel_workspace,
        store: &sel_store,
        snapshot: &snapshot,
        card_status: &card_status,
        pending: &[],
        scope_channel: None,
        in_reply_to: &[],
        compact_defaults: None,
        soft_wake: false,
    };
    let sel_label = selected[0].label(&snapshot);
    let release_err = DispatchErr::Deliver(deliver::DeliverErr::Send(send::SendErr::Hibernate(
        HibernateErr::ReleaseFrozen(ReleaseFrozenErr::Io(std::io::Error::other("boom"))),
    )))
    .to_string();
    let mut sel_missed = Vec::new();
    let sel_batch = dispatch_targets_with_wake(
        &sel_state,
        &selected,
        "ping",
        &mode,
        true,
        &mut sel_missed,
        |_, _, _, _| {
            Err(DispatchErr::Deliver(deliver::DeliverErr::Send(
                send::SendErr::Hibernate(HibernateErr::ReleaseFrozen(ReleaseFrozenErr::Io(
                    std::io::Error::other("boom"),
                ))),
            )))
        },
    )
    .unwrap();
    assert!(
        sel_missed.is_empty(),
        "selection wake warning must not count as missed: {sel_missed:?}"
    );
    assert_eq!(sel_batch.outcomes.len(), 1);
    let sel_id = match &sel_batch.outcomes[0].status {
        DispatchStatus::Queued { .. } => sel_batch.outcomes[0].message_id.clone(),
        other => panic!("expected selection outcome to remain Queued, got {other:?}"),
    };
    assert_eq!(
        sel_batch.wake_warnings,
        vec![(
            sel_label,
            format!("queued ({}), wake failed: {release_err}", sel_id.shown()),
        )]
    );
    assert_eq!(sel_store.list_pending_messages().unwrap().len(), 1);
}

#[test]
fn single_target_non_selection_wake_failure_returns_err() {
    use crate::harness::hibernate::{HibernateErr, ReleaseFrozenErr};

    let snapshot = snapshot_with_panes(Vec::new(), Vec::new());
    let card_status = CardStatus::from_demotion(crate::agents::ParkDemotion::default());
    let mode = steer_prepared_mode();

    for make_err in [
        || HibernateErr::StopTimeout,
        || HibernateErr::ReleaseFrozen(ReleaseFrozenErr::Io(std::io::Error::other("boom"))),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (workspace, store) = wake_test_store(dir.path());
        let targets = [hibernating_wake_target(
            "sess-single",
            "asleep-one",
            "terminal_1",
        )];
        let state = DispatchState {
            workspace: &workspace,
            store: &store,
            snapshot: &snapshot,
            card_status: &card_status,
            pending: &[],
            scope_channel: None,
            in_reply_to: &[],
            compact_defaults: None,
            soft_wake: false,
        };
        let mut missed = Vec::new();
        let err = dispatch_targets_with_wake(
            &state,
            &targets,
            "status?",
            &mode,
            false,
            &mut missed,
            |_, _, _, _| {
                Err(DispatchErr::Deliver(deliver::DeliverErr::Send(
                    send::SendErr::Hibernate(make_err()),
                )))
            },
        )
        .expect_err("single-target non-selection wake failure must return Err");
        assert!(
            is_per_target_err(&err),
            "expected per-target wake error, got {err:?}"
        );
        assert!(
            missed.is_empty(),
            "single-target Err must not push to missed: {missed:?}"
        );

        let soft_state = DispatchState {
            soft_wake: true,
            ..state
        };
        let mut soft_missed = Vec::new();
        let batch = dispatch_targets_with_wake(
            &soft_state,
            &targets,
            "status?",
            &mode,
            false,
            &mut soft_missed,
            |_, _, _, _| {
                Err(DispatchErr::Deliver(deliver::DeliverErr::Send(
                    send::SendErr::Hibernate(make_err()),
                )))
            },
        )
        .expect("soft_wake must turn a post-queue wake failure into a warning");
        assert!(soft_missed.is_empty());
        assert_eq!(batch.outcomes.len(), 1);
        assert_eq!(batch.wake_warnings.len(), 1);
    }
}

#[test]
fn room_wide_hibernate_error_aborts_fanout_wake() {
    use crate::harness::hibernate::HibernateErr;
    use crate::store::StoreErr;
    use std::path::PathBuf;

    let dir = tempfile::tempdir().unwrap();
    let (workspace, store) = wake_test_store(dir.path());
    let targets = [
        hibernating_wake_target("sess-wide-a", "wide-a", "terminal_1"),
        hibernating_wake_target("sess-wide-b", "wide-b", "terminal_2"),
    ];
    let snapshot = snapshot_with_panes(Vec::new(), Vec::new());
    let card_status = CardStatus::from_demotion(crate::agents::ParkDemotion::default());
    let state = DispatchState {
        workspace: &workspace,
        store: &store,
        snapshot: &snapshot,
        card_status: &card_status,
        pending: &[],
        scope_channel: None,
        in_reply_to: &[],
        compact_defaults: None,
        soft_wake: false,
    };
    let mode = steer_prepared_mode();
    let mut missed = Vec::new();
    let mut wake_calls = 0usize;

    let err = dispatch_targets_with_wake(
        &state,
        &targets,
        "status?",
        &mode,
        false,
        &mut missed,
        |_, _, _, _| {
            wake_calls += 1;
            Err(DispatchErr::Deliver(deliver::DeliverErr::Send(
                send::SendErr::Hibernate(HibernateErr::Store(StoreErr::Io {
                    path: PathBuf::from("store"),
                    source: std::io::Error::other("disk full"),
                })),
            )))
        },
    )
    .expect_err("room-wide HibernateErr must abort fan-out");

    assert!(
        matches!(
            err,
            DispatchErr::Deliver(deliver::DeliverErr::Send(send::SendErr::Hibernate(
                HibernateErr::Store(_)
            )))
        ),
        "expected HibernateErr::Store, got {err:?}"
    );
    assert_eq!(
        wake_calls, 1,
        "subsequent target must not run after room-wide abort"
    );
    assert!(missed.is_empty());
    assert_eq!(
        store.list_pending_messages().unwrap().len(),
        1,
        "second target must not be enqueued after room-wide abort"
    );
}

#[test]
fn leader_resolution_binds_concrete_agent_and_skips_durable_fallback() {
    let mut claude = agent("sess-leader", AgentStatus::Running);
    claude.kind = AgentKind::new_unchecked("claude");
    claude.name = Some("swift-otter".to_owned());
    claude.team = Some("peer".to_owned());
    claude.launch_ordinal = Some(0);
    crate::testkit::set_lane(&mut claude, "pair");

    let mut codex = agent("sess-member", AgentStatus::Idle);
    codex.kind = AgentKind::new_unchecked("codex");
    codex.name = Some("calm-pine".to_owned());
    codex.team = Some("peer".to_owned());
    codex.launch_ordinal = Some(1);
    crate::testkit::set_lane(&mut codex, "pair");

    let pane = PaneAgent {
        checkout: None,
        pane_id: PaneId::parse("zellij:terminal_1").unwrap(),
        kind: AgentKind::new_unchecked("claude"),
        agent_id: Some(claude.agent_id.clone()),
        channel: Some("pair".to_owned()),
        root_lane: false,
        lane: claude.lane.clone(),
        name: claude.name.clone(),
        name_explicit: false,
        profile: None,
        role: None,
        kind_ordinal: Some(1),
        pane_pid: None,
        worktree_path: None,
        worktree_branch: None,
    };
    let snapshot = snapshot_with_panes(vec![claude.clone(), codex.clone()], vec![pane]);
    let channel = context(Some("pair"));
    let view = resolution(&snapshot, &[], &channel, false);

    let (targets, recorded) = view
        .resolve("@leader")
        .expect("@leader resolves peer claude");
    assert!(!recorded);
    assert_eq!(targets.len(), 1);
    assert_eq!(
        targets[0].agent.as_ref().map(|a| a.agent_id.as_str()),
        Some("sess-leader")
    );
    assert!(targets[0].pane.is_some());
    assert!(!targets[0].label(&snapshot).contains("@leader"));

    let after = view
        .condition_target(ConditionKind::After, "@leader", "@leader")
        .expect("--after @leader resolves");
    assert_eq!(
        after.agent.as_ref().map(|a| a.agent_id.as_str()),
        Some("sess-leader")
    );
    let when = view
        .condition_target(ConditionKind::When, "@leader", "@leader idle 5s")
        .expect("--when @leader resolves");
    assert_eq!(
        when.agent.as_ref().map(|a| a.agent_id.as_str()),
        Some("sess-leader")
    );

    let mut durable_leader = agent("sess-durable-leader", AgentStatus::Idle);
    durable_leader.name = Some("leader".to_owned());
    durable_leader.name_explicit = true;
    crate::testkit::set_lane(&mut durable_leader, "pair");
    let no_leader_snapshot = snapshot_with_panes(vec![codex.clone()], Vec::new());
    let durable_agents = vec![claude.clone(), durable_leader];
    let refusal_view = resolution(&no_leader_snapshot, &durable_agents, &channel, false);
    let err = refusal_view
        .resolve("@leader")
        .expect_err("missing leader must refuse instead of falling back to durable");
    assert!(
        matches!(err, TargetErr::LeaderNotLive { .. }),
        "expected LeaderNotLive, got {err:?}"
    );

    let dir = tempfile::tempdir().unwrap();
    let claude_config = dir.path().join("claude");
    let claude_env = std::collections::BTreeMap::from([
        ("HOME".to_owned(), dir.path().to_string_lossy().into_owned()),
        (
            "CLAUDE_CONFIG_DIR".to_owned(),
            claude_config.to_string_lossy().into_owned(),
        ),
        ("PATH".to_owned(), String::new()),
    ]);
    crate::agents::find_definition("claude")
        .unwrap()
        .install_hooks(&claude_env, Default::default())
        .unwrap();
    #[expect(
        unsafe_code,
        reason = "nextest runs each test in its own process, so process env edits are isolated"
    )]
    unsafe {
        std::env::set_var("CLAUDE_CONFIG_DIR", &claude_config);
    }
    let (workspace, store) = wake_test_store(dir.path());
    let mut cached = store.snapshot().unwrap();
    cached.agents = vec![claude.clone(), codex.clone()].into();
    crate::disk::atomic::write_temp_then_rename_cache(
        &store.paths().latest_snapshot().unwrap(),
        &cached,
    )
    .unwrap();
    let result = dispatch(
        &workspace,
        &store,
        DispatchRequest {
            about_run: None,
            selected: Vec::new(),
            reply_wanted: false,
            premises: crate::store::message::Premise::NONE,
            resuming_recipient: None,
            target: "@leader".into(),
            text: "check the diff".into(),
            target_scope: None,
            current_channel: channel.clone(),
            caller: None,
            sender: MessageSender::Human,
            automated: false,
            allow_fanout: false,
            mux: None,
            force: false,
            auto_compact: None,
            mode: DispatchMode::Boundary {
                gate: DeliveryGate::Done,
                not_before: None,
                after: vec!["@codex".into()],
                when: Vec::new(),
            },
        },
    )
    .expect("dispatch to @leader parks");
    assert_eq!(result.outcomes.len(), 1);
    match &result.outcomes[0].status {
        DispatchStatus::Queued { .. } => {
            let label = &result.outcomes[0].label;
            assert!(!label.contains("@leader"), "receipt kept alias: {label}");
            assert!(label.contains("#pair"), "{label}");
        }
        other => panic!("expected Queued outcome, got {other:?}"),
    }
    let pending = store.list_pending_messages().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].agent_id.as_str(), "sess-leader");
    assert!(
        !pending[0]
            .address
            .as_deref()
            .unwrap_or_default()
            .contains("@leader")
    );
}

#[test]
fn drop_unacknowledged_targets_pins_every_builtin_and_unknown_kind() {
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let snapshot = snapshot_with_panes(Vec::new(), Vec::new());
    let run_kind = |kind: &'static str| {
        let mut row = agent("sess-ack", AgentStatus::Idle);
        row.kind = AgentKind::new_unchecked(kind);
        let mut pane = owner_pane("sess-ack", None);
        pane.kind = AgentKind::new_unchecked(kind);

        [
            (
                "durable",
                ResolvedTarget {
                    pane: None,
                    agent: Some(row),
                },
            ),
            (
                "pane_only",
                ResolvedTarget {
                    pane: Some(pane),
                    agent: None,
                },
            ),
        ]
        .map(|(label, target)| {
            let mut targets = vec![target];
            let mut missed = Vec::new();
            let err = drop_unacknowledged_targets(&mut targets, &snapshot, &mut missed);
            let missed_reasons: Vec<_> = missed.into_iter().map(|(_, reason)| reason).collect();
            (
                kind,
                label,
                targets.len(),
                err.map(|err| err.to_string()),
                missed_reasons,
            )
        })
    };

    let mut refused = Vec::new();
    for kind in builtins
        .iter()
        .map(|definition| definition.spec().kind)
        .chain(std::iter::once("unregistered-plugin"))
    {
        for (kind, label, kept, err, missed) in run_kind(kind) {
            if err.is_some() || kept != 1 || !missed.is_empty() {
                refused.push((kind, label, err));
            }
        }
    }
    refused.sort_unstable();
    assert_eq!(refused, []);

    let end_only_manifest = r#"protocol = 1
kind = "endonlybot"
display-name = "End Only Bot"
process-names = ["endonlybot"]
emits = ["session_start", "turn_end"]
setup-doc = "README.md"
"#;
    let _plugins = crate::agents::registry::overlay_test_plugins(&[
        (
            "testbot",
            crate::agents::registry::TEST_FULL_PLUGIN_MANIFEST,
        ),
        (
            "minimalbot",
            crate::agents::registry::TEST_MINIMAL_PLUGIN_MANIFEST,
        ),
        ("endonlybot", end_only_manifest),
    ]);
    let no_turn_reason = |kind: &str| {
        format!(
            "cannot deliver messages to {kind}: it declares no `turn_start` event to confirm delivery; type in the agent's pane instead"
        )
    };
    let plugin_actual: Vec<_> = ["endonlybot", "minimalbot", "testbot"]
        .into_iter()
        .flat_map(run_kind)
        .collect();
    assert_eq!(
        plugin_actual,
        [
            (
                "endonlybot",
                "durable",
                0,
                Some(no_turn_reason("endonlybot")),
                vec![no_turn_reason("endonlybot")],
            ),
            (
                "endonlybot",
                "pane_only",
                0,
                Some(no_turn_reason("endonlybot")),
                vec![no_turn_reason("endonlybot")],
            ),
            (
                "minimalbot",
                "durable",
                0,
                Some(no_turn_reason("minimalbot")),
                vec![no_turn_reason("minimalbot")],
            ),
            (
                "minimalbot",
                "pane_only",
                0,
                Some(no_turn_reason("minimalbot")),
                vec![no_turn_reason("minimalbot")],
            ),
            ("testbot", "durable", 1, None, Vec::new()),
            ("testbot", "pane_only", 1, None, Vec::new()),
        ]
    );
}

#[test]
fn selecting_with_broadcast_target_does_not_exclude_caller() {
    let dir = tempfile::tempdir().unwrap();
    let claude_config = dir.path().join("claude");
    let claude_env = std::collections::BTreeMap::from([
        ("HOME".to_owned(), dir.path().to_string_lossy().into_owned()),
        (
            "CLAUDE_CONFIG_DIR".to_owned(),
            claude_config.to_string_lossy().into_owned(),
        ),
        ("PATH".to_owned(), String::new()),
    ]);
    crate::agents::find_definition("claude")
        .unwrap()
        .install_hooks(&claude_env, Default::default())
        .unwrap();
    #[expect(
        unsafe_code,
        reason = "nextest runs each test in its own process, so process env edits are isolated"
    )]
    unsafe {
        std::env::set_var("CLAUDE_CONFIG_DIR", &claude_config);
    }
    let (workspace, store) = wake_test_store(dir.path());
    let launch_id = AgentSessionId::from("launch-planner");
    let lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        workspace.worktree_root.to_string_lossy().into_owned(),
    )
    .named(LaneName::dashed("project"));
    store
        .append_event(&crate::EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            crate::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("caller"),
                launch_id: Some(launch_id.clone()),
                agent_name: "planner".to_owned(),
                agent_name_explicit: true,
                launch: crate::agents::LaunchParams {
                    lane: Some(lane),
                    ..Default::default()
                },
                state: crate::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(workspace.worktree_root.to_string_lossy().into_owned()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    store
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "UserPromptSubmit",
            &crate::agents::AgentLifecycleObservation::new(
                Some(AgentSessionId::from("caller")),
                crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
            ),
        ))
        .unwrap();
    let caller = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "caller")
        .cloned()
        .expect("durable caller row");

    let result = dispatch(
        &workspace,
        &store,
        DispatchRequest {
            about_run: None,
            selected: vec![crate::address::selector::Selected {
                address: "@planner".into(),
                agent: Some((caller.kind.clone(), caller.agent_id.clone())),
            }],
            reply_wanted: false,
            premises: crate::store::message::Premise::NONE,
            resuming_recipient: None,
            target: "@all".into(),
            text: "self note".into(),
            target_scope: None,
            current_channel: context(Some("project")),
            caller: Some(launch_caller("launch-planner")),
            sender: MessageSender::Human,
            automated: false,
            allow_fanout: false,
            mux: None,
            force: false,
            auto_compact: None,
            mode: DispatchMode::Boundary {
                gate: DeliveryGate::Done,
                not_before: None,
                after: Vec::new(),
                when: Vec::new(),
            },
        },
    )
    .unwrap();

    assert!(result.missed.is_empty());
    assert_eq!(result.outcomes.len(), 1);
    let queued = store.list_messages().unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].message_id, result.outcomes[0].message_id);
    assert_eq!(queued[0].agent_id, caller.agent_id);
}
