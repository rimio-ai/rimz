use super::*;
use crate::agents::AgentStatus;
use crate::ids::WorkspaceId;
use crate::store::message::MessageRecord;
use crate::{RuntimePaths, StatePaths};

#[test]
fn repeated_compaction_display_is_age_free() {
    let now = Timestamp::now();
    let texts = [now - std::time::Duration::from_secs(3600), now]
        .map(|at| CompactErr::Repeated { at }.to_string());
    assert_eq!(
        texts,
        ["already compacted and has not taken a turn since; a compaction never follows a compaction";
            2]
    );
}

#[test]
fn repeated_compaction_live_message_uses_the_callers_time() {
    let now: Timestamp = "2026-10-31T12:00:00Z".parse().unwrap();
    let error = CompactErr::Repeated {
        at: now - std::time::Duration::from_secs(300),
    };
    assert_eq!(
        error.live_message(now),
        "already compacted 5m ago and has not taken a turn since; a compaction never follows a compaction"
    );
}

#[test]
fn standalone_compaction_refuses_brackets_pending_commands_and_completed_compactions() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let store = Store::open(
        StatePaths::under(id.clone(), &dir.path().join("state")).unwrap(),
        RuntimePaths::under(id.clone(), &dir.path().join("runtime")).unwrap(),
    )
    .unwrap();
    let now = Timestamp::now();
    let mut agent = AgentState::stub("claude", "session-1", AgentStatus::Idle);
    assert!(refuse_repeat(&store, &agent, now).is_ok());
    agent.compacting_since = Some(now);
    assert!(matches!(
        refuse_repeat(&store, &agent, now),
        Err(CompactErr::Compacting)
    ));
    agent.compacting_since = None;
    agent.compacted_awaiting_prompt = Some(now);
    assert!(matches!(
        refuse_repeat(&store, &agent, now),
        Err(CompactErr::Repeated { .. })
    ));
    agent.compacted_awaiting_prompt = None;
    let command = MessageRecord::new(id, &agent, "/compact".to_owned(), DeliveryGate::Done)
        .with_body(MessageBody::Command);
    store.queue_message(&command, "session").unwrap();
    assert!(
        matches!(refuse_repeat(&store, &agent, now), Err(CompactErr::Pending { message_id, .. }) if message_id == command.message_id)
    );
    let other = AgentState::stub("claude", "session-2", AgentStatus::Idle);
    assert!(refuse_repeat(&store, &other, now).is_ok());

    store
        .cancel_message(&command.message_id, "session", "test")
        .unwrap();
    let mut tagged = MessageRecord::requeue_from(&command);
    tagged.idle_since = Some(now);
    store.queue_message(&tagged, "session").unwrap();
    agent.turn_started_at = Some(now);
    let tied = matches!(
        refuse_repeat(&store, &agent, now),
        Err(CompactErr::Pending { .. })
    );
    agent.turn_started_at = Some(now + std::time::Duration::from_secs(1));
    let lapsed = refuse_repeat(&store, &agent, now).is_ok();
    store
        .claim_message_for_steer(&tagged.message_id, now)
        .unwrap()
        .unwrap();
    let claimed = matches!(
        refuse_repeat(&store, &agent, now),
        Err(CompactErr::Pending { .. })
    );
    assert_eq!((tied, lapsed, claimed), (true, true, true));
}

fn room(dir: &std::path::Path) -> (ResolvedWorkspace, Store) {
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
        StatePaths::under(workspace.workspace_id.clone(), &dir.join("state")).unwrap(),
        RuntimePaths::under(workspace.workspace_id.clone(), &dir.join("runtime")).unwrap(),
    )
    .unwrap();
    (workspace, store)
}

#[test]
fn a_join_adds_one_continue_behind_a_queued_command_and_nothing_once_it_left_queued() {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, store) = room(dir.path());
    let queue = |agent: &AgentState, text: &str, body: MessageBody| {
        let record = MessageRecord::new(
            workspace.workspace_id.clone(),
            agent,
            text.to_owned(),
            DeliveryGate::Done,
        )
        .with_body(body);
        store.queue_message(&record, "room").unwrap();
        record.message_id
    };
    let live = |agent: &AgentState| -> Vec<MessageRecord> {
        store
            .list_messages()
            .unwrap()
            .into_iter()
            .filter(|record| record.same_agent_card(agent))
            .collect()
    };
    let join = |agent: &AgentState, command: &MessageId, text: Option<&str>| {
        join_waiting(
            &workspace,
            &store,
            agent,
            command,
            text.map(str::to_owned),
            false,
        )
        .unwrap()
        .map(|(follows, _)| follows)
    };

    let busy = AgentState::stub("claude", "session-1", AgentStatus::Running);
    assert!(busy.holds_open_turn());
    let command = queue(&busy, "/compact", MessageBody::Command);
    let between = queue(&busy, "between", MessageBody::Prompt);
    assert_eq!(join(&busy, &command, Some("keep going")), Some(true));
    assert_eq!(
        join(&busy, &command, Some("keep going")),
        Some(true),
        "a continue already follows the command, so a second join adds none"
    );
    let records = live(&busy);
    let continues: Vec<_> = records
        .iter()
        .filter(|record| record.soft_compact == Some(SoftCompactStep::Continue))
        .collect();
    assert_eq!((records.len(), continues.len()), (3, 1), "{records:?}");
    assert_eq!(continues[0].follows_command.as_ref(), Some(&command));
    assert_eq!(continues[0].text, "keep going");
    assert!(
        continues[0].message_id > between,
        "the continue queues behind every live record on the card"
    );

    let bare = AgentState::stub("claude", "session-2", AgentStatus::Running);
    let command = queue(&bare, "/compact", MessageBody::Command);
    assert_eq!(join(&bare, &command, None), Some(false));
    let resting = AgentState::stub("claude", "session-3", AgentStatus::Idle);
    let resting_command = queue(&resting, "/compact", MessageBody::Command);
    assert_eq!(
        join(&resting, &resting_command, Some("keep going")),
        Some(false),
        "an agent holding no open turn is owed no continue"
    );
    store
        .claim_message_for_steer(&command, Timestamp::now())
        .unwrap()
        .unwrap();
    assert_eq!(
        join(&bare, &command, Some("keep going")),
        None,
        "a claimed command is no longer joined"
    );
    assert_eq!((live(&bare).len(), live(&resting).len()), (1, 1));
}

#[test]
fn an_untyped_hard_command_keeps_its_past_stop_continue_only_after_its_key() {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, store) = room(dir.path());
    let busy = AgentState::stub("claude", "session-1", AgentStatus::Running);
    let queue = || {
        let command = MessageRecord::new(
            workspace.workspace_id.clone(),
            &busy,
            "/compact".to_owned(),
            DeliveryGate::Done,
        )
        .with_body(MessageBody::Command);
        let tail = MessageRecord {
            past_stop: true,
            ..continue_record(&workspace, &busy, &command.message_id, "now".to_owned())
        };
        let tail = store
            .queue_message_with_tail(&command, &tail, "room")
            .unwrap();
        (command.message_id, tail.message_id)
    };
    let follower = |command: &MessageId| -> Vec<(MessageStatus, bool, String)> {
        let (live, history) = store.list_messages_and_history().unwrap();
        live.into_iter()
            .chain(history)
            .filter(|record| record.follows_command.as_ref() == Some(command))
            .map(|record| (record.status, record.past_stop, record.text))
            .collect()
    };

    let (waiting, _) = queue();
    let restore = continue_record(&workspace, &busy, &waiting, "owed before".to_owned());
    assert!(matches!(
        untyped_fate(&workspace, &store, &waiting, true, false, Some(&restore)),
        Ok(Untyped::Waiting)
    ));
    let mut followers = follower(&waiting);
    followers.sort_by_key(|(_, past_stop, _)| *past_stop);
    assert_eq!(
        followers,
        [
            (MessageStatus::Queued, false, "owed before".to_owned()),
            (MessageStatus::Canceled, true, "now".to_owned()),
        ]
    );

    let (stopped, _) = queue();
    assert!(matches!(
        untyped_fate(&workspace, &store, &stopped, true, true, Some(&restore)),
        Ok(Untyped::Waiting)
    ));
    assert_eq!(
        follower(&stopped),
        [(MessageStatus::Queued, true, "now".to_owned())]
    );

    let (ended, tail) = queue();
    assert!(store.cancel_message(&ended, "room", "withdrawn").unwrap());
    let Err(CompactErr::Settled { message_id, .. }) =
        untyped_fate(&workspace, &store, &ended, true, true, None)
    else {
        panic!("an ended command is the error");
    };
    assert_eq!(message_id, ended);
    assert_eq!(
        follower(&ended),
        [(MessageStatus::Canceled, true, "now".to_owned())],
        "{tail} is withdrawn with its command"
    );
}

#[test]
fn standalone_compaction_persists_the_idle_decision_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, store) = room(dir.path());
    let stamp = Timestamp::from_second(1_000).unwrap();
    let earlier = stamp - std::time::Duration::from_secs(1);
    let cases = [
        (false, Some(stamp), Some(earlier), None),
        (true, Some(stamp), Some(earlier), Some(stamp)),
        (true, Some(earlier), Some(stamp), Some(stamp)),
        (true, None, Some(stamp), Some(stamp)),
        (true, None, None, None),
    ];
    let actual: Vec<_> = cases
        .iter()
        .enumerate()
        .map(|(index, &(idle, started, ended, _))| {
            let mut agent =
                AgentState::stub("claude", &format!("session-{index}"), AgentStatus::Running);
            agent.turn_started_at = started;
            agent.turn_ended_at = ended;
            let id = MessageId::new();
            let outcome = send_compact(
                &workspace,
                &store,
                CompactRequest {
                    premises: crate::store::message::Premise::NONE,
                    message_id: id.clone(),
                    agent: &agent,
                    pane_id: PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_3"),
                    command: "/compact".to_owned(),
                    sender: MessageSender::System,
                    automated: true,
                    idle,
                    continue_text: None,
                    hard: false,
                },
            )
            .unwrap();
            assert_eq!(outcome, CompactOutcome::Queued { continues: false });
            let queued = store
                .list_messages()
                .unwrap()
                .into_iter()
                .find(|message| message.message_id == id)
                .unwrap();
            serde_json::to_value(queued)
                .unwrap()
                .get("idle_since")
                .cloned()
        })
        .collect();
    assert_eq!(
        actual,
        cases.map(|(_, _, _, expected)| expected.map(|stamp| serde_json::json!(stamp)))
    );
}

#[test]
fn compact_agent_refuses_instruction_on_next_prompt_kinds() {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, store) = room(dir.path());
    let mut agent = AgentState::stub("antigravity", "agy-1", AgentStatus::Idle);
    agent.pane = Some(crate::pane::PaneRef::from_id(PaneId::from_parts(
        crate::ids::MuxName::Zellij,
        "terminal_4",
    )));
    let err = compact_agent(
        &workspace,
        &store,
        &agent,
        "@agy",
        Some("summarize carefully"),
        CompactAsk::default(),
        MessageSender::Human,
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("antigravity does not accept a compaction instruction"),
        "unexpected error: {err:#}"
    );
}

#[test]
fn compact_agent_turn_start_gate_pins_every_builtin_and_unknown_kind() {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, store) = room(dir.path());
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let mut no_command = Vec::new();
    let mut no_turn_start = Vec::new();
    let mut unexpected = Vec::new();

    for kind in builtins
        .iter()
        .map(|definition| definition.spec().kind)
        .chain(std::iter::once("unregistered-plugin"))
    {
        let mut agent = AgentState::stub(kind, "sess-compact-pin", AgentStatus::Idle);
        agent.pane = Some(crate::pane::PaneRef::from_id(PaneId::from_parts(
            crate::ids::MuxName::Zellij,
            "terminal_4",
        )));
        agent.compacting_since = Some(Timestamp::now());
        let err = compact_agent(
            &workspace,
            &store,
            &agent,
            "@agent",
            None,
            CompactAsk::default(),
            MessageSender::Human,
        )
        .expect_err("compacting agent stops before mux I/O");
        let text = err.to_string();
        if text == format!("{kind} has no native compaction command") {
            no_command.push(kind);
        } else if text.contains("reports no durable turn starts") {
            no_turn_start.push(kind);
        } else if !text.contains("already compacting") {
            unexpected.push((kind, text));
        }
    }
    no_command.sort_unstable();
    no_turn_start.sort_unstable();
    assert_eq!(unexpected, []);
    assert_eq!(no_command, ["amp", "unregistered-plugin"]);
    assert_eq!(no_turn_start, Vec::<&str>::new());

    let no_turn_manifest = r#"protocol = 1
kind = "noturnbot"
display-name = "No Turn Bot"
process-names = ["noturnbot"]
emits = ["session_start", "turn_end"]
setup-doc = "README.md"
[launch]
bin = "noturnbot"
compact-command = "/compact"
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
        ("noturnbot", no_turn_manifest),
    ]);
    let plugin_actual: Vec<_> = ["minimalbot", "noturnbot", "testbot"]
        .into_iter()
        .map(|kind| {
            let mut agent = AgentState::stub(kind, "sess-compact-plugin", AgentStatus::Idle);
            agent.pane = Some(crate::pane::PaneRef::from_id(PaneId::from_parts(
                crate::ids::MuxName::Zellij,
                "terminal_4",
            )));
            agent.compacting_since = Some(Timestamp::now());
            let err = compact_agent(
                &workspace,
                &store,
                &agent,
                "@agent",
                None,
                CompactAsk::default(),
                MessageSender::Human,
            )
            .expect_err("compacting agent stops before mux I/O");
            (kind, err.to_string())
        })
        .collect();
    assert_eq!(
        plugin_actual,
        [
            (
                "minimalbot",
                "minimalbot has no native compaction command".to_owned(),
            ),
            (
                "noturnbot",
                "noturnbot reports no durable turn starts, so RimZ cannot guarantee a compaction never follows a compaction; compact it in its own pane".to_owned(),
            ),
            (
                "testbot",
                "@agent: already compacting; wait for compaction to finish and take another turn"
                    .to_owned(),
            ),
        ]
    );
}

#[test]
fn hard_compact_falls_back_when_joining_an_idle_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, store) = room(dir.path());
    let now = Timestamp::now();
    let mut agent = AgentState::stub("claude", "sess-idle-hard", AgentStatus::Running);
    agent.pane = Some(crate::pane::PaneRef::from_id(PaneId::from_parts(
        crate::ids::MuxName::Zellij,
        "terminal_4",
    )));
    agent.turn_started_at = Some(now);
    let mut command = MessageRecord::new(
        workspace.workspace_id.clone(),
        &agent,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_body(MessageBody::Command)
    .with_automated(true);
    command.idle_since = Some(now);
    store.queue_message(&command, "room").unwrap();

    let receipt = compact_agent(
        &workspace,
        &store,
        &agent,
        "@agent",
        None,
        CompactAsk {
            own: false,
            no_continue: false,
            hard: true,
        },
        MessageSender::Human,
    )
    .unwrap();

    assert_eq!(receipt.message_id, command.message_id);
    assert_eq!(receipt.outcome, ReceiptOutcome::Joined { continues: false });
    assert_eq!(receipt.soft_because, Some(SoftBecause::PremisedCommand));
    assert_eq!(store.list_messages().unwrap().len(), 1);
}

#[test]
fn compact_at_ceiling_does_not_join_an_automated_command() {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, store) = room(dir.path());
    let pane_id = PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_4");
    let mut agent = AgentState::stub("claude", "sess-auto-ceiling", AgentStatus::Running);
    agent.pane = Some(crate::pane::PaneRef::from_id(pane_id.clone()));
    let command = MessageRecord::new(
        workspace.workspace_id.clone(),
        &agent,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_body(MessageBody::Command)
    .with_automated(true);
    store.queue_message(&command, "room").unwrap();

    let result = compact_at_ceiling(
        &workspace,
        &store,
        CompactRequest {
            premises: crate::store::message::Premise::NONE,
            idle: false,
            message_id: MessageId::new(),
            agent: &agent,
            pane_id,
            command: "/compact".to_owned(),
            sender: MessageSender::System,
            automated: true,
            continue_text: Some("continue".to_owned()),
            hard: true,
        },
    );

    assert!(
        matches!(
            result,
            Err(CompactErr::Pending {
                ref message_id,
                status: MessageStatus::Queued,
            }) if *message_id == command.message_id
        ),
        "expected Pending for queued automated command, got {result:?}"
    );
    assert_eq!(store.list_messages().unwrap().len(), 1);
    assert!(store.list_message_history().unwrap().is_empty());
}

#[test]
fn refuse_repeat_ignores_expired_automatic_command() {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, store) = room(dir.path());
    let agent = AgentState::stub("claude", "sess-expired-cmd", AgentStatus::Idle);
    let now = Timestamp::now();
    let mut command = MessageRecord::new(
        workspace.workspace_id.clone(),
        &agent,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_body(MessageBody::Command)
    .with_sender(MessageSender::System)
    .with_automated(true);
    command.enqueued_at = now - crate::store::message::command_validity();
    store.queue_message(&command, "room").unwrap();

    assert!(refuse_repeat(&store, &agent, now).is_ok());
}
