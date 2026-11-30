use super::*;
use crate::agents::AgentStatus;
use crate::ids::WorkspaceId;
use crate::store::message::DeliveryGate;

/// The head check reads the card's row only for a record that carries a premise: with the
/// event log unreadable, a plain record still passes and a premised one fails the read.
#[test]
fn head_check_reads_no_row_for_a_record_without_premises() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id: workspace_id.clone(),
        project_root: dir.path().into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: dir.path().into(),
        worktree_branch: None,
        session_name: "room".into(),
        mux_hint: None,
    };
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    std::fs::create_dir_all(&store.paths().events_log).unwrap();
    let receiver = AgentState::stub("claude", "receiver", AgentStatus::Idle);
    let plain = MessageRecord::new(
        workspace_id,
        &receiver,
        "hello".to_owned(),
        DeliveryGate::Done,
    );
    let mut idle = plain.clone();
    idle.idle_since = Some(Timestamp::now());

    assert!(!withdraw_before_candidacy(&workspace, &store, &plain).unwrap());
    assert!(withdraw_before_candidacy(&workspace, &store, &idle).is_err());
}

/// A continue finds its untyped command in history however many records ended after it.
#[test]
fn a_continue_finds_its_untyped_command_past_the_newest_history() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let receiver = AgentState::stub("claude", "receiver", AgentStatus::Idle);
    let record = |text: &str| {
        MessageRecord::new(
            workspace_id.clone(),
            &receiver,
            text.to_owned(),
            DeliveryGate::Done,
        )
    };
    let command = record("/compact");
    store.queue_message(&command, "room").unwrap();
    let later: Vec<_> = (0..500).map(|_| record("later")).collect();
    for message in &later {
        store.queue_message(message, "room").unwrap();
    }
    store
        .withdraw_messages("room", |live| {
            (live.message_id == command.message_id).then(|| "canceled".to_owned())
        })
        .unwrap();
    store
        .withdraw_messages("room", |_| Some("canceled".to_owned()))
        .unwrap();
    let mut follow = record("continue");
    follow.follows_command = Some(command.message_id.clone());

    assert_eq!(
        unsent_command(&store, &follow).unwrap(),
        Some(format!(
            "compaction {} canceled before it was typed",
            command.message_id
        ))
    );
}

/// A result-file run's reminder notice holds only while that run's reminder is unspent and
/// still names it.
#[test]
fn a_result_reminder_notice_is_withdrawn_once_its_reminder_is_spent_or_replaced() {
    use crate::store::run::{ParkCause, ResultReminder, RunRecord, RunStatus};

    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let receiver = AgentState::stub("claude", "child", AgentStatus::Idle);
    let mut run = RunRecord::new(
        workspace_id.clone(),
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        "task".to_owned(),
        dir.path().to_path_buf(),
    );
    run.subagent = true;
    run.status = RunStatus::Running;
    run.parked_at = Some(Timestamp::now());
    run.parked_on = Some(ParkCause::Message);
    run.result_file = Some(dir.path().join("child.output"));
    let notice = MessageRecord::new(
        workspace_id,
        &receiver,
        "remind".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::System)
    .with_about_run(Some(run.run_id.clone()));
    let judge = |reminder: Option<ResultReminder>| {
        let mut run = run.clone();
        run.result_reminder = reminder;
        crate::harness::run::create(store.paths(), &run).unwrap();
        ended_run(&store, &notice)
    };
    let reminder = |message_id: &crate::ids::MessageId, spent| ResultReminder {
        message_id: message_id.clone(),
        spent,
    };
    assert_eq!(judge(Some(reminder(&notice.message_id, false))), None);
    let spent = Some("result reminder spent before delivery".to_owned());
    assert_eq!(judge(Some(reminder(&notice.message_id, true))), spent);
    assert_eq!(
        judge(Some(reminder(&crate::ids::MessageId::new(), false))),
        spent
    );
    assert_eq!(judge(None), spent);
}

/// A continue parked on the agent's provider limit reads the park under its holder's own kind
/// and session, which a molt to another kind moved.
#[test]
fn a_continue_reads_the_park_of_its_holder_across_a_molt() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let parked_since = Timestamp::now();
    let old = AgentState::stub("claude", "sess-old", AgentStatus::Idle);
    let holder = AgentState::stub("codex", "sess-new", AgentStatus::Idle);
    crate::harness::auto_continue::arm_test_park(
        store.runtime_paths(),
        &holder.kind,
        &holder.agent_id,
        parked_since,
    );
    let mut resume = MessageRecord::new(
        workspace_id,
        &old,
        "continue".to_owned(),
        DeliveryGate::Done,
    );
    resume.premises.push(Premise::ProviderPark { parked_since });
    assert_eq!(ended_park(&store, &resume, Some(&holder)), None);
    assert!(ended_park(&store, &resume, None).is_some());
}

/// The head check judges a premised record on its agent's holder, never on the session a
/// swap replaced.
#[test]
fn head_check_judges_a_premise_on_the_holder_not_the_replaced_session() {
    use crate::store::writer::{AgentLaunchName, AgentLaunchRequest, AgentLaunchScope};
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id: workspace_id.clone(),
        project_root: dir.path().into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: dir.path().into(),
        worktree_branch: None,
        session_name: "room".into(),
        mux_hint: None,
    };
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let kind = crate::ids::AgentKind::new_unchecked("claude");
    let request = |id: &str, name| AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: kind.clone(),
        agent_id: crate::ids::AgentSessionId::from(id),
        name,
        launch: Default::default(),
        run_id: None,
        prompt: None,
    };
    let scope = AgentLaunchScope {
        session_name: "room".into(),
        cwd: dir.path().into(),
        branch: None,
        description: None,
    };
    let pane = |raw| crate::ids::PaneId::parse(raw).unwrap();
    let row = |key: &str| {
        store
            .audit_rows()
            .unwrap()
            .iter()
            .find(|agent| agent.agent_id == key)
            .cloned()
            .unwrap()
    };
    let first = store
        .begin_agent_launch_batch(
            &[request(
                "launch_a",
                AgentLaunchName::Explicit("coder".into()),
            )],
            scope.clone(),
        )
        .unwrap();
    store
        .bind_agent_launch(
            first.single_identity().unwrap(),
            "room",
            dir.path(),
            &pane("tmux:%1"),
            None,
        )
        .unwrap();
    let queued_at = Timestamp::now() - std::time::Duration::from_secs(60);
    let mut premised = MessageRecord::new(
        workspace_id,
        &row("launch_a"),
        "still relevant".to_owned(),
        DeliveryGate::Done,
    );
    premised.premises.push(Premise::NotPromptedSince {
        last_prompt_at: Some(queued_at),
    });
    store.queue_message(&premised, "room").unwrap();
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "fixture",
            observation: &crate::agents::AgentLifecycleObservation::new(
                Some("launch_a".into()),
                crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
            ),
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(row("launch_a").last_prompt_at > Some(queued_at));
    let swap = store
        .begin_agent_swap(
            &row("launch_a"),
            &request("launch_b", AgentLaunchName::Mint),
            scope,
        )
        .unwrap();
    store
        .bind_agent_launch(
            swap.single_identity().unwrap(),
            "room",
            dir.path(),
            &pane("tmux:%2"),
            None,
        )
        .unwrap();

    assert!(!withdraw_before_candidacy(&workspace, &store, &premised).unwrap());
}
