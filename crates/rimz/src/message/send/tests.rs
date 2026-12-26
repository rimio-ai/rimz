use super::*;

fn queued_command(kind: &str, text: &str) -> MessageRecord {
    let receiver = AgentState::stub(kind, "sess-old", crate::agents::AgentStatus::Idle);
    MessageRecord::new(
        crate::ids::WorkspaceId::parse("ws_000000000000000000000000").unwrap(),
        &receiver,
        text.to_owned(),
        crate::store::message::DeliveryGate::Done,
    )
    .with_body(MessageBody::Command)
}

#[test]
fn a_batch_pastes_the_users_bare_text_ahead_of_headered_members() {
    use crate::store::message::MessageSender;
    let receiver = AgentState::stub("claude", "sess", crate::agents::AgentStatus::Idle);
    let prompt = |text: &str, sender| {
        MessageRecord::new(
            crate::ids::WorkspaceId::parse("ws_000000000000000000000000").unwrap(),
            &receiver,
            text.to_owned(),
            crate::store::message::DeliveryGate::Done,
        )
        .with_sender(sender)
    };
    let stage = MessageSender::Harness {
        notice: crate::store::message::HarnessNotice::Stage,
    };
    let batch = [
        prompt("go on", stage),
        prompt("say hi", MessageSender::Human),
        prompt("continue", MessageSender::System),
        prompt("and this", MessageSender::Human),
    ];
    assert_eq!(
        prompt_payload(&batch, &[]),
        "say hi\n\nand this\n\nType: STAGE\nFrom: @rimz\nContent:\ngo on\n\ncontinue"
    );
    assert_eq!(prompt_payload(&batch[1..2], &[]), "say hi");
}

#[test]
fn a_compaction_queued_before_a_molt_types_the_holders_command() {
    let hermes = AgentState::stub("hermes", "sess-new", crate::agents::AgentStatus::Idle);
    let codex = AgentState::stub("codex", "sess-new", crate::agents::AgentStatus::Idle);
    let claude = AgentState::stub("claude", "sess-new", crate::agents::AgentStatus::Idle);
    let amp = AgentState::stub("amp", "sess-new", crate::agents::AgentStatus::Idle);
    let compact = queued_command("claude", "/compact keep the open questions");
    assert_eq!(
        compaction_for_receiver(&compact, Some(&hermes)).as_deref(),
        Some("/compress keep the open questions")
    );
    assert_eq!(
        compaction_for_receiver(&queued_command("claude", "/compact keep x"), Some(&codex))
            .as_deref(),
        Some("/compact")
    );
    assert_eq!(
        compaction_for_receiver(&queued_command("claude", "/compact"), Some(&hermes)).as_deref(),
        Some("/compress")
    );
    assert_eq!(compaction_for_receiver(&compact, Some(&amp)), None);
    assert_eq!(compaction_for_receiver(&compact, Some(&claude)), None);
    assert_eq!(compaction_for_receiver(&compact, None), None);
    for other in ["/model opus", "/compactor"] {
        assert_eq!(
            compaction_for_receiver(&queued_command("claude", other), Some(&hermes)),
            None,
            "{other}"
        );
    }
}

#[test]
fn decide_now_releases_compaction_continue_after_molt_to_separate_prompt_kind() {
    use crate::agents::{AgentLifecycleObservation, LaunchParams, LifecycleSignal};
    use crate::ids::{AgentKind, AgentSessionId, MuxName, PaneId, WorkspaceId};
    use crate::store::message::{DeliveryGate, MessageStatus, SoftCompactStep};
    use crate::store::writer::{
        AgentLaunchName, AgentLaunchRequest, AgentLaunchScope, AgentLifecycleIntent, LaunchLogin,
    };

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
        crate::StatePaths::under(workspace.workspace_id.clone(), &dir.path().join("state"))
            .unwrap(),
        crate::RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("runtime"))
            .unwrap(),
    )
    .unwrap();
    let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let scope = || AgentLaunchScope {
        session_name: workspace.session_name.clone(),
        cwd: dir.path().to_path_buf(),
        branch: None,
        description: None,
    };
    let agy_batch = store
        .begin_agent_launch_batch(
            &[AgentLaunchRequest {
                kind: AgentKind::new_unchecked("antigravity"),
                login: LaunchLogin::RoomDefault,
                agent_id: AgentSessionId::from("launch_molt"),
                name: AgentLaunchName::Explicit("coder".into()),
                launch: LaunchParams::default(),
                run_id: None,
                prompt: None,
            }],
            scope(),
        )
        .unwrap();
    let agy_identity = agy_batch.single_identity().unwrap();
    store
        .bind_agent_launch(
            agy_identity,
            &workspace.session_name,
            dir.path(),
            &pane_id,
            None,
        )
        .unwrap();
    let agy_row = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|row| row.launch_key() == agy_identity.launch_id())
        .cloned()
        .expect("bound antigravity row");

    let codex_batch = store
        .begin_agent_swap(
            &agy_row,
            &AgentLaunchRequest {
                kind: AgentKind::new_unchecked("codex"),
                login: LaunchLogin::RoomDefault,
                agent_id: AgentSessionId::from("launch_molt_swap"),
                name: AgentLaunchName::Explicit("coder".into()),
                launch: LaunchParams::default(),
                run_id: None,
                prompt: None,
            },
            scope(),
        )
        .unwrap();
    let codex_identity = codex_batch.single_identity().unwrap();
    store
        .bind_agent_launch(
            codex_identity,
            &workspace.session_name,
            dir.path(),
            &pane_id,
            None,
        )
        .unwrap();
    let mut registered = AgentLifecycleObservation::new(
        Some(codex_identity.agent_id.clone()),
        LifecycleSignal::Registered,
    );
    registered.pane_id = Some(pane_id.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: AgentKind::new_unchecked("codex"),
            event_name: "fixture",
            observation: &registered,
            spawned_subagents: &[],
        })
        .unwrap();
    let codex_row = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|row| row.kind.as_str() == "codex" && row.launch_key() == agy_identity.launch_id())
        .cloned()
        .expect("registered codex holder");

    let command = MessageRecord::new(
        workspace.workspace_id.clone(),
        &agy_row,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_body(MessageBody::Command)
    .with_sender(MessageSender::System)
    .with_pane_id(pane_id.clone());
    let mut tail = MessageRecord::new(
        workspace.workspace_id.clone(),
        &codex_row,
        "continue".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::System)
    .with_pane_id(pane_id.clone());
    tail.soft_compact = Some(SoftCompactStep::Continue);
    tail.follows_command = Some(command.message_id.clone());
    let tail = store
        .queue_message_with_tail(&command, &tail, &workspace.session_name)
        .unwrap();
    let claimed = store
        .claim_steer_batch(&command.message_id, Timestamp::now(), false)
        .unwrap()
        .expect("antigravity command claimed");
    assert_eq!(
        claimed.len(),
        2,
        "InlineNextPrompt kind claims command with its continue tail"
    );

    let snapshot = store.snapshot_with_context(|_, _| false).unwrap();
    let target = PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: AgentKind::new_unchecked("codex"),
        kind_ordinal: Some(1),
        name: Some("coder".into()),
        name_explicit: true,
        profile: None,
        role: None,
        channel: None,
        agent_id: None,
        pane_id,
        pane_pid: None,
        worktree_path: None,
        worktree_branch: None,
    };
    let card_status = CardStatus::from_demotion(crate::agents::ParkDemotion::default());
    let send = LiveSend::new(false, DeliveryKind::Steer);
    let to = LiveTarget {
        workspace: &workspace,
        store: &store,
        snapshot: &snapshot,
        pane: &target,
        bound: None,
        card_status: &card_status,
    };
    let decided = to.decide_now(&claimed, &send).unwrap();
    match decided {
        Decided::Write { row, batch, .. } => {
            assert_eq!(row.as_ref().map(|r| r.kind.as_str()), Some("codex"));
            assert_eq!(batch.len(), 1, "continue tail must be dropped from batch");
            assert_eq!(batch[0].message_id, command.message_id);
        }
        Decided::Stop(receipt) => panic!("expected Write, got Stop({receipt:?})"),
    }
    let released = store
        .list_messages()
        .unwrap()
        .into_iter()
        .find(|message| message.message_id == tail.message_id)
        .expect("continue tail returned to live queue");
    assert_eq!(released.status, MessageStatus::Queued);
    assert_eq!(released.attempts, 0);
    assert_eq!(
        released.last_error.as_deref(),
        Some("deferred: receiver kind does not fold a compaction continue")
    );
}

#[test]
fn a_legacy_claim_on_a_replaced_pane_goes_back_to_its_queue() {
    let old_pane = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%1");
    let mut holder = AgentState::stub("claude", "sess-new", crate::agents::AgentStatus::Idle);
    holder.launch_id = Some("launch_coder".into());
    holder.epoch = 1;
    holder.pane = Some(crate::pane::PaneRef::from_id(
        crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%2"),
    ));
    let legacy = queued_command("claude", "hello");
    assert!(legacy.launch_id.is_none());
    assert!(claim_moved(&legacy, Some(&holder), &old_pane));
    assert!(
        !claim_moved(&legacy, None, &old_pane),
        "no holder found: write as before"
    );
    holder.launch_id = None;
    assert!(
        !claim_moved(&legacy, Some(&holder), &old_pane),
        "a hand-launched agent has no swap to follow"
    );
    holder.launch_id = Some("launch_coder".into());
    holder.pane = Some(crate::pane::PaneRef::from_id(old_pane.clone()));
    assert!(!claim_moved(&legacy, Some(&holder), &old_pane));
}

#[test]
fn a_stop_is_the_turn_closing_or_another_starting() {
    let at: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
    let mut before = AgentState::stub("claude", "sess", AgentStatus::Running);
    before.turn_started_at = Some(at);
    assert!(before.holds_open_turn());
    let rested = AgentState {
        status: AgentStatus::Idle,
        ..before.clone()
    };
    let restarted = AgentState {
        turn_started_at: Some(at + Duration::from_secs(1)),
        ..before.clone()
    };
    let parked = AgentState {
        phase: crate::agents::TurnPhase::Parked,
        ..before.clone()
    };
    assert!(!parked.holds_open_turn());
    assert_eq!(
        [
            stop_took_hold(&before, &before),
            stop_took_hold(&before, &rested),
            stop_took_hold(&before, &restarted),
            stop_took_hold(&parked, &rested),
            stop_took_hold(&parked, &restarted),
        ],
        [false, true, true, false, true],
        "still running, rested, a changed turn start, a parked turn resting, a parked turn \
         restarting"
    );
}

#[test]
fn pacer_skips_first_write_and_honors_configured_interval() {
    let mut pacer = Pacer::new(Duration::from_millis(40));
    let mut sleeps = Vec::new();

    assert!(!pacer.tick_with(|duration| sleeps.push(duration)));
    assert!(sleeps.is_empty());
    assert!(pacer.tick_with(|duration| sleeps.push(duration)));
    assert_eq!(sleeps, vec![Duration::from_millis(40)]);

    let mut zero = Pacer::new(Duration::ZERO);
    let mut zero_sleeps = Vec::new();
    for _ in 0..4 {
        assert!(!zero.tick_with(|duration| zero_sleeps.push(duration)));
    }
    assert!(zero_sleeps.is_empty());
}

#[test]
fn submit_delay_applies_only_to_commands() {
    let send = LiveSend {
        force: false,
        kind: DeliveryKind::Boundary,
        past_typing_hold: false,
        key_pressed: false,
        compacted: false,
        pacer: Pacer::new(Duration::ZERO),
        command_submit_delay: Duration::from_millis(200),
    };
    let mut sleeps = Vec::new();

    assert!(
        !send.pause_raw_typing_with(MessageBody::Prompt, |duration| {
            sleeps.push(duration);
        })
    );
    assert!(
        send.pause_raw_typing_with(MessageBody::Command, |duration| {
            sleeps.push(duration);
        })
    );
    assert!(
        send.pause_raw_typing_with(MessageBody::Command, |duration| {
            sleeps.push(duration);
        })
    );
    assert_eq!(sleeps, vec![Duration::from_millis(200); 2]);

    let no_delay = LiveSend {
        command_submit_delay: Duration::ZERO,
        ..send
    };
    assert!(!no_delay.pause_raw_typing_with(MessageBody::Command, |_| {
        panic!("zero command delay must not sleep");
    }));
}

#[test]
fn argument_write_is_paced_from_the_declared_command() {
    let send = LiveSend {
        force: false,
        kind: DeliveryKind::Boundary,
        past_typing_hold: false,
        key_pressed: false,
        compacted: false,
        pacer: Pacer::new(Duration::ZERO),
        command_submit_delay: Duration::from_millis(200),
    };
    let events = std::cell::RefCell::new(Vec::new());

    type_command_with(
        "/compact preserve context",
        Some("/compact"),
        &send,
        |segment| {
            events.borrow_mut().push(format!("write:{segment}"));
            Ok::<_, ()>(())
        },
        |duration| events.borrow_mut().push(format!("sleep:{duration:?}")),
    )
    .expect("command writes");

    assert_eq!(
        events.into_inner(),
        ["write:/compact ", "sleep:200ms", "write:preserve context"]
    );
}

#[test]
fn composed_preflight_refuses_partial_recipes_before_any_press() {
    use crate::agents::ActionPlan;
    use DeliverRequest::{Interrupt, SendNow, SlashCommand};

    fn without(
        missing: DeliverRequest,
    ) -> impl Fn(&crate::ids::AgentKind, DeliverRequest) -> ActionPlan<DeliverRequest> {
        move |_, request| {
            if request == missing {
                ActionPlan::Unsupported
            } else {
                ActionPlan::Available(request)
            }
        }
    }
    #[track_caller]
    fn assert_refuses(result: Result<DeliverRequest>, missing: DeliverRequest) {
        assert!(
            matches!(result, Err(SendErr::Unsupported { request, .. }) if request == missing),
            "{result:?}"
        );
    }

    let kind = crate::ids::AgentKind::new_unchecked("partial");
    let running = AgentState::stub("partial", "sess", AgentStatus::Running);
    let idle = AgentState::stub("partial", "sess", AgentStatus::Idle);
    let interrupt = |body, missing| {
        let follow_up = submit_request(
            body,
            DeliveryKind::Interrupt,
            false,
            false,
            false,
            Some(&running),
        );
        preflight_requests(&kind, Interrupt, Some(follow_up), without(missing))
    };
    let compact_first = |delivery, missing| {
        let (command, prompts) = compact_first_requests(delivery, false, Some(&idle));
        preflight_requests(&kind, command, prompts, without(missing))
    };

    assert_refuses(interrupt(MessageBody::Prompt, Interrupt), Interrupt);
    assert_refuses(interrupt(MessageBody::Prompt, SendNow), SendNow);
    assert_refuses(interrupt(MessageBody::Command, SlashCommand), SlashCommand);
    assert_eq!(interrupt(MessageBody::Command, SendNow).unwrap(), Interrupt);

    assert_eq!(
        compact_first(DeliveryKind::Boundary, SendNow).unwrap(),
        SlashCommand
    );
    for delivery in [DeliveryKind::Steer, DeliveryKind::Interrupt] {
        assert_refuses(compact_first(delivery, SendNow), SendNow);
    }
    for delivery in [
        DeliveryKind::Boundary,
        DeliveryKind::Steer,
        DeliveryKind::Interrupt,
    ] {
        assert_refuses(compact_first(delivery, SlashCommand), SlashCommand);
    }
}

#[test]
fn withdraw_broken_releases_surviving_claims_when_withdraw_fails() {
    use crate::agents::{AgentLifecycleObservation, LifecycleSignal};
    use crate::ids::{AgentKind, AgentSessionId, MuxName, PaneId, WorkspaceId};
    use crate::store::message::{DeliveryGate, MessageStatus};
    use crate::store::writer::AgentLifecycleIntent;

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
        crate::StatePaths::under(workspace.workspace_id.clone(), &dir.path().join("state"))
            .unwrap(),
        crate::RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("runtime"))
            .unwrap(),
    )
    .unwrap();
    let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let kind = AgentKind::new_unchecked("claude");
    let session = AgentSessionId::from("sess-withdraw-fail");
    let mut registered =
        AgentLifecycleObservation::new(Some(session.clone()), LifecycleSignal::Registered);
    registered.pane_id = Some(pane_id.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: kind.clone(),
            event_name: "fixture",
            observation: &registered,
            spawned_subagents: &[],
        })
        .unwrap();
    let row = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|agent| agent.agent_id == session)
        .cloned()
        .unwrap();

    let broken = MessageRecord::new(
        workspace.workspace_id.clone(),
        &row,
        "expired premise".to_owned(),
        DeliveryGate::Done,
    )
    .with_pane_id(pane_id.clone())
    .with_premises(vec![Premise::Lifespan {
        until: Timestamp::UNIX_EPOCH,
    }]);
    let survivor = MessageRecord::new(
        workspace.workspace_id.clone(),
        &row,
        "still valid".to_owned(),
        DeliveryGate::Done,
    )
    .with_pane_id(pane_id.clone());
    store
        .queue_message(&broken, &workspace.session_name)
        .unwrap();
    store
        .queue_message(&survivor, &workspace.session_name)
        .unwrap();
    let now = Timestamp::now();
    let claimed_broken = store
        .claim_message_for_steer(&broken.message_id, now)
        .unwrap()
        .unwrap();
    let claimed_survivor = store
        .claim_message_for_steer(&survivor.message_id, now)
        .unwrap()
        .unwrap();
    let claimed = vec![claimed_broken, claimed_survivor];

    let snapshot = store.snapshot_with_context(|_, _| false).unwrap();
    let target = PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind,
        kind_ordinal: Some(1),
        name: None,
        name_explicit: false,
        profile: None,
        role: None,
        channel: None,
        agent_id: Some(session),
        pane_id,
        pane_pid: None,
        worktree_path: None,
        worktree_branch: None,
    };
    let card_status = CardStatus::from_demotion(crate::agents::ParkDemotion::default());
    let to = LiveTarget {
        workspace: &workspace,
        store: &store,
        snapshot: &snapshot,
        pane: &target,
        bound: Some(&row),
        card_status: &card_status,
    };

    let _ = std::fs::remove_file(&store.paths().events_log);
    std::fs::create_dir_all(&store.paths().events_log).unwrap();

    let outcome = to.withdraw_broken(&claimed, Some(&row), false);
    assert!(
        matches!(outcome, Ok(Some(ref remaining)) if remaining.is_empty()),
        "expected Ok(Some([])) on withdraw failure, got {outcome:?}"
    );
    let released = store
        .list_messages()
        .unwrap()
        .into_iter()
        .find(|message| message.message_id == survivor.message_id)
        .expect("surviving message returned to queue");
    assert_eq!(released.status, MessageStatus::Queued);
    assert_eq!(released.attempts, 0);
}
