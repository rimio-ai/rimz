use super::*;

fn recent_at() -> jiff::Timestamp {
    jiff::Timestamp::now() - jiff::SignedDuration::from_secs(60)
}

#[test]
fn newest_ask_never_opens_expired_buckets() {
    let (_dir, store) = store();
    let mut ask = crate::transcript::TranscriptEntry::new(
        jiff::Timestamp::now(),
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::ids::AgentSessionId::from("sess-1"),
        crate::transcript::TranscriptKind::Ask,
        "approve?".to_owned(),
    );
    ask.id = Some(crate::ids::AskId::parse("ask_0123456789abcdef").unwrap());
    crate::transcript::append(store.paths(), &ask).unwrap();
    std::fs::create_dir(store.paths().transcript_dir.join("1970-01-01.jsonl")).unwrap();
    assert_eq!(
        crate::transcript::latest_ask_id_at(
            store.paths(),
            &crate::ids::AgentKind::new_unchecked("claude"),
            &crate::ids::AgentSessionId::from("sess-1"),
            jiff::Timestamp::now(),
        )
        .expect("latest ask id"),
        ask.id
    );
}

#[test]
fn replay_dedupe_never_opens_buckets_before_frame() {
    let (_dir, store) = store();
    let workspace = workspace();
    let frame = conversation_frame(&workspace);
    std::fs::create_dir_all(store.paths().transcript_dir.join("1970-01-01.jsonl")).unwrap();
    let observation = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    let result =
        crate::hook_drain::with_frame_env(&frame, crate::hook_drain::FrameAttempt::Replay, || {
            record_conversation(
                &workspace,
                &store,
                crate::agents::definition_by_kind("claude").unwrap(),
                &observation,
                conversation_input(None, &[], &[]),
            )
        });
    assert!(result.is_ok());
}

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::TempDir::new().unwrap();
    let workspace_id =
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"));
    let paths = crate::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime = crate::disk::paths::RuntimePaths::under(workspace_id, dir.path()).unwrap();
    (dir, Store::open(paths, runtime).unwrap())
}

fn workspace() -> ResolvedWorkspace {
    ResolvedWorkspace {
        workspace_id: crate::ids::WorkspaceId::from_project_root(std::path::Path::new(
            "/tmp/hooks-test",
        )),
        project_root: std::path::PathBuf::from("/tmp/hooks-test"),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: std::path::PathBuf::from("/tmp/hooks-test/chat"),
        worktree_branch: None,
        session_name: "session".to_owned(),
        mux_hint: None,
    }
}

fn conversation_frame(workspace: &ResolvedWorkspace) -> crate::store::ingress::HookIngress {
    crate::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: crate::ids::EventId::new(),
        ts: jiff::Timestamp::now(),
        source: crate::ids::AgentKind::new_unchecked("claude"),
        event: Some("UserPromptSubmit".into()),
        payload: String::new(),
        cwd: workspace.project_root.clone(),
        hook_pid: std::process::id(),
        env: Default::default(),
    }
}

fn recorded(signal: LifecycleSignal) -> RecordedLifecycle {
    RecordedLifecycle {
        model_hint: None,
        observation: AgentLifecycleObservation::new(
            Some(crate::ids::AgentSessionId::from("sess-1")),
            signal,
        ),
        receipt: Default::default(),
    }
}

struct TestConversationInput<'a> {
    assistant_message: Option<&'a str>,
    questions: &'a [crate::transcript::AskQuestion],
    delivered: &'a [crate::store::message::MessageRecord],
    run_id: Option<&'a crate::RunId>,
}

fn record_conversation(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    recorded: &RecordedLifecycle,
    input: TestConversationInput<'_>,
) -> crate::transcript::Result<()> {
    let sections = crate::store::message::classify_submitted_prompt(
        recorded.observation.prompt.as_deref().unwrap_or_default(),
        &input.delivered.iter().collect::<Vec<_>>(),
        &[],
    );
    super::record_conversation(
        workspace,
        store,
        agent,
        recorded,
        ConversationInput {
            assistant_message: input.assistant_message,
            questions: input.questions,
            sections: &sections,
            run_id: input.run_id,
            mid_turn: false,
        },
    )
}

fn conversation_input<'a>(
    assistant_message: Option<&'a str>,
    questions: &'a [crate::transcript::AskQuestion],
    delivered: &'a [crate::store::message::MessageRecord],
) -> TestConversationInput<'a> {
    TestConversationInput {
        assistant_message,
        questions,
        delivered,
        run_id: None,
    }
}

fn effort_records(store: &Store) -> Vec<serde_json::Value> {
    let directory = store.runtime_paths().spending_history.effort_dir();
    std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|entry| session_effort::read_segment(&entry.path()))
        .map(|record| serde_json::to_value(record).unwrap())
        .collect()
}

fn append_launched_agent(
    store: &Store,
    kind: &str,
    agent_id: &str,
    launch_id: Option<&str>,
    name: &str,
    launch: crate::agents::LaunchParams,
) {
    let kind = crate::ids::AgentKind::new_unchecked(kind);
    store
        .append_event(&crate::store::event::EventEnvelope::agent_launched(
            store.paths().workspace_id.clone(),
            "session",
            &kind,
            crate::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: crate::ids::AgentSessionId::from(agent_id),
                launch_id: launch_id.map(crate::ids::AgentSessionId::from),
                agent_name: name.to_owned(),
                agent_name_explicit: true,
                launch,
                state: crate::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some("/tmp/hooks-test/chat".to_owned()),
                worktree_branch: Some("chat".to_owned()),
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
}

#[test]
fn claude_wrapped_stage_records_only_the_delivered_notice() {
    use crate::store::message::{DeliveryGate, HarnessNotice, MessageRecord, MessageSender};
    use crate::transcript::TranscriptKind;

    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let state = crate::testkit::agent_state("claude", "sess-1", recent_at());
    let message = MessageRecord::new(
        workspace.workspace_id.clone(),
        &state,
        "Implement is yours.".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::Stage,
    });
    let payload = serde_json::json!({
        "session_id": "sess-1",
        "prompt": format!("<pasted_content id=\"e676\">\nType: STAGE\nFrom: @rimz\nContent:\n{}\n</pasted_content id=\"e676\">", message.text),
    });
    let decoded = agent
        .decode_hook("UserPromptSubmit", &payload, &Default::default())
        .unwrap();
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.observation.prompt = decoded.lifecycle().unwrap().prompt.clone();

    record_conversation(
        &workspace,
        &store,
        agent,
        &started,
        conversation_input(None, &[], std::slice::from_ref(&message)),
    )
    .unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].entry, TranscriptKind::Wait);
    assert_eq!(entries[0].from.as_deref(), Some("@rimz"));
    assert_eq!(entries[0].message_id.as_ref(), Some(&message.message_id));
    assert!(
        !entries
            .iter()
            .any(|entry| entry.entry == TranscriptKind::Prompt)
    );
}

#[test]
fn claude_human_paste_keeps_typed_and_pasted_text_in_one_prompt() {
    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let payload = serde_json::json!({
        "session_id": "sess-1",
        "prompt": "look at this\n\n<pasted_content id=\"a\">\npanic at foo.rs:1\n</pasted_content id=\"a\">\n\nwhat now?",
    });
    let decoded = agent
        .decode_hook("UserPromptSubmit", &payload, &Default::default())
        .unwrap();
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.observation.prompt = decoded.lifecycle().unwrap().prompt.clone();

    record_conversation(
        &workspace,
        &store,
        agent,
        &started,
        conversation_input(None, &[], &[]),
    )
    .unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].entry, crate::transcript::TranscriptKind::Prompt);
    assert_eq!(
        entries[0].text,
        "look at this\n\npanic at foo.rs:1\n\nwhat now?"
    );
    assert!(!entries[0].text.contains("pasted_content"));
    assert_eq!(entries[0].enqueued_at, None);
}

#[test]
fn one_terminal_extraction_is_shared_when_run_and_conversation_both_need_it() {
    let calls = std::cell::Cell::new(0);
    let terminal = recorded(LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: None,
    });
    let message = assistant_message_for_lifecycle(&terminal, true, || {
        calls.set(calls.get() + 1);
        Some("  exact run output  ".to_owned())
    });
    assert_eq!(message.as_deref(), Some("  exact run output  "));
    assert_eq!(calls.get(), 1);
}

#[test]
fn conversation_entries_follow_confirmed_message_turn_causality() {
    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::testkit::agent_state("claude", "sess-1", recent_at());
    let parent = crate::ids::MessageId::parse("msg_0123456789abcdef").unwrap();
    let mut first = crate::store::message::MessageRecord::new(
        workspace.workspace_id.clone(),
        &agent,
        "first".to_owned(),
        crate::store::message::DeliveryGate::Done,
    )
    .with_in_reply_to(vec![parent.clone()]);
    first.enqueued_at = jiff::Timestamp::now()
        .checked_sub(jiff::SignedDuration::from_secs(120))
        .unwrap();
    let second = crate::store::message::MessageRecord::new(
        workspace.workspace_id.clone(),
        &agent,
        "second".to_owned(),
        crate::store::message::DeliveryGate::Done,
    );
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.observation.prompt = crate::agents::SanitizedPrompt::new(Some(
        "Type: AGENT_MESSAGE\nFrom: @calm-fox (planner)\nContent:\nfirst\n\nType: AGENT_MESSAGE\nFrom: @reviewer\nContent:\nsecond",
    ));

    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &started,
        conversation_input(None, &[], &[first.clone(), second.clone()]),
    )
    .unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].from.as_deref(), Some("@calm-fox"));
    assert_eq!(entries[0].message_id.as_ref(), Some(&first.message_id));
    assert_eq!(entries[0].enqueued_at, Some(first.enqueued_at));
    assert!(entries[0].at > entries[0].enqueued_at.unwrap());
    assert_eq!(entries[0].reply_to, vec![parent]);
    assert_eq!(entries[1].message_id.as_ref(), Some(&second.message_id));
    assert_eq!(entries[1].enqueued_at, Some(second.enqueued_at));
    assert_eq!(
        crate::store::agent_context::read_one(store.runtime_paths(), "claude", "sess-1")
            .unwrap()
            .context
            .turn_opened_by,
        vec![first.message_id.clone(), second.message_id.clone()]
    );

    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &recorded(LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        }),
        conversation_input(Some("  done \n"), &[], &[]),
    )
    .unwrap();
    assert_eq!(
        crate::transcript::read_all(store.paths())
            .unwrap()
            .last()
            .unwrap()
            .reply_to,
        vec![first.message_id.clone(), second.message_id.clone()]
    );

    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &recorded(LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: crate::agents::AskKind::Question,
            ask_id: Some(crate::ids::AskId::parse("ask_0123456789abcdef").unwrap()),
            detail: None,
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        }),
        conversation_input(
            Some(" \n "),
            &[crate::transcript::AskQuestion {
                question: "Ship?".to_owned(),
                options: Vec::new(),
                multi_select: false,
                has_option_previews: false,
            }],
            &[],
        ),
    )
    .unwrap();
    assert_eq!(
        crate::transcript::read_all(store.paths())
            .unwrap()
            .last()
            .unwrap()
            .reply_to,
        vec![first.message_id.clone(), second.message_id.clone()]
    );

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries[2].text, "done");
    assert_eq!(entries[3].text, "");
    assert_eq!(entries[3].questions[0].question, "Ship?");
    assert!(entries[3].questions[0].options.is_empty());
    assert!(!entries[3].questions[0].multi_select);
    assert!(!entries[3].questions[0].has_option_previews);
    assert_eq!(
        entries[3].id.as_ref().unwrap().as_str(),
        "ask_0123456789abcdef"
    );
    for (signal, text) in [
        (
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
            None,
        ),
        (
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
            Some(" \n "),
        ),
        (
            LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind: crate::agents::AskKind::Question,
                ask_id: None,
                detail: None,
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            },
            Some("ignored without questions"),
        ),
        (
            LifecycleSignal::TurnInterrupted { turn_id: None },
            Some("interrupted text"),
        ),
    ] {
        record_conversation(
            &workspace,
            &store,
            crate::agents::definition_by_kind("claude").unwrap(),
            &recorded(signal),
            conversation_input(text, &[], &[]),
        )
        .unwrap();
        assert_eq!(
            crate::transcript::read_all(store.paths()).unwrap().len(),
            entries.len()
        );
    }

    let mut hand_typed = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    hand_typed.receipt.waiting_cleared = true;
    hand_typed.observation.prompt = crate::agents::SanitizedPrompt::new(Some("typed directly"));
    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &hand_typed,
        conversation_input(None, &[], &[]),
    )
    .unwrap();
    assert!(
        crate::store::agent_context::read_one(store.runtime_paths(), "claude", "sess-1")
            .unwrap()
            .context
            .turn_opened_by
            .is_empty()
    );
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    let answer = entries.last().unwrap();
    assert_eq!(answer.entry, crate::transcript::TranscriptKind::Answer);
    assert_eq!(
        answer.id.as_ref().map(crate::ids::AskId::as_str),
        Some("ask_0123456789abcdef")
    );
    assert_eq!(answer.from.as_deref(), Some("user"));
    assert_eq!(answer.text, "typed directly");
    assert_eq!(
        answer.answers,
        vec![crate::transcript::AskAnswer {
            question: None,
            chosen: vec!["typed directly".to_owned()],
            note: None,
        }]
    );
    assert_eq!(answer.message_id, None);
    assert_eq!(answer.enqueued_at, None);
}

#[test]
fn harness_notices_retain_delivery_attribution_in_transcripts() {
    use crate::store::message::{HarnessNotice, MessageSender};
    use crate::transcript::TranscriptKind;

    for (sender, header, kind) in [
        (
            MessageSender::Subagent {
                kind: crate::ids::AgentKind::new_unchecked("codex"),
                name: "lucid-atlas".to_owned(),
            },
            "SUBAGENT_REPORT",
            TranscriptKind::SubagentReport,
        ),
        (
            MessageSender::Harness {
                notice: HarnessNotice::Stage,
            },
            "STAGE",
            TranscriptKind::Wait,
        ),
    ] {
        let (_dir, store) = store();
        let workspace = workspace();
        let agent = crate::testkit::agent_state("claude", "sess-1", recent_at());
        let message = crate::store::message::MessageRecord::new(
            workspace.workspace_id.clone(),
            &agent,
            "child result".to_owned(),
            crate::store::message::DeliveryGate::Done,
        )
        .with_sender(sender);
        let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
        started.observation.prompt = crate::agents::SanitizedPrompt::new(Some(&format!(
            "Type: {header}\nFrom: @rimz\nContent:\nchild result"
        )));

        record_conversation(
            &workspace,
            &store,
            crate::agents::definition_by_kind("claude").unwrap(),
            &started,
            conversation_input(None, &[], std::slice::from_ref(&message)),
        )
        .unwrap();

        let entries = crate::transcript::read_all(store.paths()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].entry, kind);
        assert_eq!(entries[0].from.as_deref(), Some("@rimz"));
        assert_eq!(entries[0].text, "child result");
        assert_eq!(entries[0].message_id.as_ref(), Some(&message.message_id));
    }
}

#[test]
fn mixed_submit_records_stray_text_as_direct_input() {
    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::testkit::agent_state("claude", "sess-1", recent_at());
    let message = crate::store::message::MessageRecord::new(
        workspace.workspace_id.clone(),
        &agent,
        "child result".to_owned(),
        crate::store::message::DeliveryGate::Done,
    )
    .with_sender(crate::store::message::MessageSender::Subagent {
        kind: crate::ids::AgentKind::new_unchecked("codex"),
        name: "lucid-atlas".to_owned(),
    });
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.observation.prompt = crate::agents::SanitizedPrompt::new(Some(
        "Type: SUBAGENT_REPORT\nFrom: @lucid-atlas\nContent:\nchild resultdo you still",
    ));

    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &started,
        conversation_input(None, &[], std::slice::from_ref(&message)),
    )
    .unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[0].entry,
        crate::transcript::TranscriptKind::SubagentReport
    );
    assert_eq!(entries[0].text, "child result");
    assert_eq!(entries[0].message_id.as_ref(), Some(&message.message_id));
    assert_eq!(entries[1].entry, crate::transcript::TranscriptKind::Prompt);
    assert_eq!(entries[1].text, "do you still");
    assert_eq!(entries[1].message_id, None);
    assert_eq!(entries[1].enqueued_at, None);
}

#[test]
fn user_shell_message_records_the_users_prompt_with_its_message_id() {
    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::testkit::agent_state("claude", "sess-1", recent_at());
    let message = crate::store::message::MessageRecord::new(
        workspace.workspace_id.clone(),
        &agent,
        "from a human".to_owned(),
        crate::store::message::DeliveryGate::Done,
    );
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.observation.prompt = crate::agents::SanitizedPrompt::new(Some("from a human"));

    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &started,
        conversation_input(None, &[], std::slice::from_ref(&message)),
    )
    .unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].entry, crate::transcript::TranscriptKind::Prompt);
    assert_eq!(entries[0].from, None);
    assert_eq!(entries[0].text, "from a human");
    assert_eq!(entries[0].message_id.as_ref(), Some(&message.message_id));
    let effort = effort_records(&store);
    assert_eq!(effort.len(), 1);
    assert_eq!(effort[0]["event"], "from_user");
    assert_eq!(effort[0]["kind"], "claude");
    assert_eq!(effort[0]["session"], "sess-1");
    assert_eq!(effort[0]["at"], entries[0].at.to_string());
}

#[test]
fn launched_child_brief_is_attributed_to_parent() {
    let (_dir, store) = store();
    let workspace = workspace();
    append_launched_agent(
        &store,
        "codex",
        "provider-parent-session",
        Some("parent-launch-session"),
        "steady-parent",
        crate::agents::LaunchParams {
            role: Some("planner".to_owned()),
            channel: Some("chat".to_owned()),
            ..Default::default()
        },
    );
    append_launched_agent(
        &store,
        "claude",
        "child-session",
        None,
        "swift-child",
        crate::agents::LaunchParams {
            parent_agent_id: Some(crate::ids::AgentSessionId::from("parent-launch-session")),
            parent_agent_kind: Some(crate::ids::AgentKind::new_unchecked("codex")),
            launch_depth: Some(1),
            channel: Some("chat".to_owned()),
            ..Default::default()
        },
    );

    let mut run = crate::store::run::RunRecord::new(
        workspace.workspace_id.clone(),
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        "inspect the infra".to_owned(),
        workspace.worktree_root.clone(),
    );
    run.subagent = true;
    crate::harness::run::create(store.paths(), &run).unwrap();
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.observation.agent_id = Some(crate::ids::AgentSessionId::from("child-session"));
    let submitted = format!(
        "{}\n\n{}",
        run.prompt,
        crate::harness::launch_reminders::subagent_reminder()
    );
    started.observation.prompt = crate::agents::SanitizedPrompt::new(Some(&submitted));

    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &started,
        TestConversationInput {
            run_id: Some(&run.run_id),
            ..conversation_input(None, &[], &[])
        },
    )
    .unwrap();

    let mut later = started;
    later.observation.prompt =
        crate::agents::SanitizedPrompt::new(Some("follow-up from the human"));
    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &later,
        TestConversationInput {
            run_id: Some(&run.run_id),
            ..conversation_input(None, &[], &[])
        },
    )
    .unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].entry, crate::transcript::TranscriptKind::Message);
    assert_eq!(entries[0].from.as_deref(), Some("@planner"));
    assert_eq!(entries[0].text, "inspect the infra");
    assert_eq!(
        entries[0].parent_agent_id.as_deref(),
        Some("parent-launch-session")
    );
    assert_eq!(
        entries[0].parent_agent_kind,
        Some(crate::ids::AgentKind::new_unchecked("codex"))
    );
    assert_eq!(entries[1].entry, crate::transcript::TranscriptKind::Prompt);
    assert_eq!(entries[1].from, None);
    assert_eq!(
        entries[1].parent_agent_id.as_deref(),
        Some("parent-launch-session")
    );
    let effort = effort_records(&store);
    assert_eq!(effort.len(), 2);
    assert_eq!(effort[0]["event"], "from_agent");
    assert_eq!(effort[0]["sender_kind"], "codex");
    assert_eq!(effort[0]["sender_session"], "provider-parent-session");
    assert_eq!(effort[0]["session"], "child-session");
    assert_eq!(effort[1]["event"], "from_user");

    let original_run_id = run.run_id.clone();
    run.run_id = crate::RunId::new();
    run.retry_of = Some(original_run_id);
    run.loop_task = Some("review".to_owned());
    run.prompt =
        "inspect the infra\n\n<previous-attempt-failure>\ntry again\n</previous-attempt-failure>"
            .to_owned();
    crate::harness::run::create(store.paths(), &run).unwrap();
    later.observation.prompt = crate::agents::SanitizedPrompt::new(Some(&format!(
        "{}\n\n{}",
        run.prompt,
        crate::harness::launch_reminders::subagent_reminder()
    )));
    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &later,
        TestConversationInput {
            run_id: Some(&run.run_id),
            ..conversation_input(None, &[], &[])
        },
    )
    .unwrap();
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[2].entry, crate::transcript::TranscriptKind::Message);
    assert_eq!(entries[2].from.as_deref(), Some("@planner"));
    assert_eq!(entries[2].text, "inspect the infra");
}

fn peer_hook_fixture(store: &Store) -> crate::agents::AgentState {
    append_launched_agent(
        store,
        "codex",
        "launcher",
        Some("launcher-id"),
        "launcher",
        Default::default(),
    );
    append_launched_agent(
        store,
        "claude",
        "peer-session",
        Some("peer-id"),
        "peer",
        crate::agents::LaunchParams {
            launched_by: Some(Box::new(crate::agents::LaunchedBy {
                kind: crate::ids::AgentKind::new_unchecked("codex"),
                agent_id: "launcher-id".into(),
            })),
            ..Default::default()
        },
    );
    agent_state(
        store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &"peer-session".into(),
    )
    .unwrap()
}

fn feed_peer_hook(store: &Store, event: &str, fields: serde_json::Value) {
    let adapter = crate::agents::definition_by_kind("claude").unwrap();
    let mut payload =
        serde_json::json!({"session_id": "peer-session", "cwd": "/tmp/hooks-test/chat"});
    payload
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    let mut decoded = adapter
        .decode_hook(event, &payload, &Default::default())
        .unwrap();
    super::super::handle_lifecycle_hook(
        &workspace(),
        store,
        adapter,
        &mut decoded,
        &payload,
        crate::agents::HookIngressOwner::agent(Some(std::process::id())),
        None,
    )
    .unwrap();
}

#[test]
fn peer_launch_hook_claims_prompt_but_later_identical_human_turn_does_not() {
    let (_dir, store) = store();
    let peer = peer_hook_fixture(&store);
    let run = crate::harness::run::create_peer_prompt(
        store.paths(),
        &peer,
        None,
        crate::agents::definition_by_kind("claude").unwrap(),
        "inspect the infra",
        &workspace().worktree_root,
        crate::store::run::ReportTo::Launcher,
    )
    .unwrap()
    .unwrap();
    feed_peer_hook(
        &store,
        "UserPromptSubmit",
        serde_json::json!({"prompt":"inspect the infra"}),
    );
    let running = crate::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(running.status, crate::store::run::RunStatus::Running);
    assert_eq!(running.agent_id, Some(peer.agent_id.clone()));
    let state_root = super::super::user_input_state_root(&store).unwrap();
    assert!(crate::agents::spending::user_input::load_in(state_root).is_empty());
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries[0].entry, crate::transcript::TranscriptKind::Message);
    assert_eq!(entries[0].from.as_deref(), Some("@launcher"));
    feed_peer_hook(
        &store,
        "Stop",
        serde_json::json!({"last_assistant_message":"finished"}),
    );
    let done = crate::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(done.status, crate::store::run::RunStatus::Completed);
    let response = crate::harness::run::response_path(store.paths(), &done).unwrap();
    let bytes = std::fs::read(&response).unwrap();
    feed_peer_hook(
        &store,
        "UserPromptSubmit",
        serde_json::json!({"prompt":"inspect the infra"}),
    );
    feed_peer_hook(
        &store,
        "Stop",
        serde_json::json!({"last_assistant_message":"human answer"}),
    );
    assert_eq!(
        crate::harness::run::list(store.paths()).unwrap(),
        vec![done]
    );
    assert_eq!(std::fs::read(response).unwrap(), bytes);
    assert_eq!(
        crate::agents::spending::user_input::load_in(state_root).len(),
        1
    );
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    let human = entries
        .iter()
        .rev()
        .find(|entry| entry.text == "inspect the infra")
        .unwrap();
    assert_eq!(human.entry, crate::transcript::TranscriptKind::Prompt);
    assert_eq!(human.from, None);
}

#[test]
fn peer_hook_enrolls_launcher_delivery_and_fails_it_on_session_end() {
    use crate::store::message::{DeliveryGate, MessageRecord, MessageSender};
    let (_dir, store) = store();
    let peer = peer_hook_fixture(&store);
    let message = MessageRecord::new(
        store.paths().workspace_id.clone(),
        &peer,
        "next task".into(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Agent {
        kind: crate::ids::AgentKind::new_unchecked("codex"),
        agent_id: Some("launcher-id".into()),
        name: Some("launcher".into()),
        profile: None,
        role: None,
        channel: None,
    });
    store.queue_message(&message, "session").unwrap();
    store
        .record_sent_batch(std::slice::from_ref(&message), "session")
        .unwrap();
    let before_lookups = super::super::session_run_id_lookup_count();
    feed_peer_hook(
        &store,
        "UserPromptSubmit",
        serde_json::json!({"prompt":"Type: AGENT_MESSAGE\nFrom: @launcher\nContent:\nnext task"}),
    );
    assert_eq!(
        super::super::session_run_id_lookup_count() - before_lookups,
        2,
        "confirming a delivery invalidates the cached session_run_id lookup"
    );
    let run = crate::harness::run::open_peer_run(store.paths(), &peer)
        .unwrap()
        .expect("launcher delivery enrolls a run");
    assert_eq!(
        run.peer.as_ref().unwrap().opened_by,
        vec![message.message_id]
    );
    assert_eq!(run.prompt, "next task");
    assert_eq!(run.status, crate::store::run::RunStatus::Running);
    assert!(
        crate::agents::spending::user_input::load_in(
            super::super::user_input_state_root(&store).unwrap()
        )
        .is_empty(),
        "enrolled launcher delivery must not record human user input"
    );
    feed_peer_hook(&store, "SessionEnd", serde_json::json!({}));
    assert_eq!(
        crate::harness::run::load(store.paths(), &run.run_id)
            .unwrap()
            .status,
        crate::store::run::RunStatus::Failed
    );
}

fn sender_context_room(
    two_members: bool,
    receiver_launch: crate::agents::LaunchParams,
) -> (tempfile::TempDir, Store) {
    let (dir, store) = store();
    append_launched_agent(
        &store,
        "codex",
        "sender-old",
        Some("sender-launch"),
        "sender-old",
        Default::default(),
    );
    if two_members {
        append_launched_agent(
            &store,
            "codex",
            "sender-new",
            Some("sender-launch"),
            "sender-new",
            Default::default(),
        );
    }
    append_launched_agent(
        &store,
        "claude",
        "sess-1",
        Some("receiver-launch"),
        "receiver",
        receiver_launch,
    );
    for index in 0..4 {
        let id = format!("unrelated-{index}");
        append_launched_agent(&store, "claude", &id, Some(&id), &id, Default::default());
    }
    let audit = store
        .runtime_projection(crate::RuntimeScope::Audit)
        .unwrap();
    for (index, row) in audit.agents.iter().enumerate() {
        let mut observation = AgentLifecycleObservation::new(
            Some(row.agent_id.clone()),
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        observation.pane_id = Some(crate::ids::PaneId::from_parts(
            crate::ids::MuxName::Tmux,
            format!("%{}", 4_000 + index),
        ));
        store
            .append_event(&crate::store::event::EventEnvelope::agent_lifecycle(
                store.paths().workspace_id.clone(),
                "session",
                row.kind.as_str(),
                "UserPromptSubmit",
                &observation,
            ))
            .unwrap();
        crate::store::agent_context::write(
            store.runtime_paths(),
            row.kind.as_str(),
            row.agent_id.as_str(),
            &crate::agents::AgentContext::new(row.kind.as_str(), jiff::Timestamp::now()),
            None,
            false,
        )
        .unwrap();
    }
    assert_eq!(
        store.snapshot().unwrap().agents.len(),
        if two_members { 7 } else { 6 }
    );
    (dir, store)
}

fn certify_sender_rest(store: &Store) -> crate::ids::AgentSessionId {
    let kind = crate::ids::AgentKind::new_unchecked("codex");
    let raw = store.snapshot().unwrap();
    let winner =
        crate::address::launch_row(raw.agents.iter(), &kind, &"sender-launch".into()).unwrap();
    let at = jiff::Timestamp::now() + std::time::Duration::from_secs(1);
    let context = crate::agents::AgentContext {
        settle: Some(crate::agents::TurnSettle::new(
            at,
            crate::agents::TurnSettleOutcome::Complete,
        )),
        ..crate::agents::AgentContext::new("codex", at)
    };
    crate::store::agent_context::write(
        store.runtime_paths(),
        "codex",
        winner.agent_id.as_str(),
        &context,
        None,
        false,
    )
    .unwrap();
    let full = store.snapshot_cached().unwrap();
    let resolved =
        crate::address::launch_row(full.agents.iter(), &kind, &"sender-launch".into()).unwrap();
    assert_ne!(
        resolved.agent_id, winner.agent_id,
        "the rest certificate must decide the occupant"
    );
    resolved.agent_id.clone()
}

fn record_agent_prompt_context(two_members: bool) {
    use crate::store::message::{DeliveryGate, MessageRecord, MessageSender};

    let (_dir, store) = sender_context_room(two_members, Default::default());
    let expected_sender = if two_members {
        certify_sender_rest(&store)
    } else {
        "sender-old".into()
    };
    let store = store.for_hook_ingress(crate::ids::EventId::new(), jiff::Timestamp::now());
    let snapshot = store.snapshot_with_context(|_, _| false).unwrap();
    let receiver = snapshot
        .agents
        .iter()
        .find(|row| row.agent_id == "sess-1")
        .unwrap();
    let message = MessageRecord::new(
        store.paths().workspace_id.clone(),
        receiver,
        "review this".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Agent {
        kind: crate::ids::AgentKind::new_unchecked("codex"),
        agent_id: Some("sender-old".into()),
        name: Some("sender".to_owned()),
        profile: None,
        role: None,
        channel: None,
    });
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.observation.prompt = crate::agents::SanitizedPrompt::new(Some(
        "Type: AGENT_MESSAGE\nFrom: @sender\nContent:\nreview this",
    ));
    let rows_before = crate::testkit::rollup_rows_materialized();
    let reads_before = crate::testkit::sidecar_read_counts();
    record_conversation(
        &workspace(),
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &started,
        conversation_input(None, &[], &[message]),
    )
    .unwrap();
    let reads = crate::testkit::sidecar_read_counts();
    let rows = crate::testkit::rollup_rows_materialized() - rows_before;
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].from.as_deref(), Some("@sender"));
    assert_eq!(entries[0].origin(), crate::transcript::EntryOrigin::Agent);
    let effort = effort_records(&store);
    assert_eq!(effort[0]["sender_session"], expected_sender.as_str());
    let members = if two_members { 2 } else { 1 };
    assert_eq!(
        reads.0 - reads_before.0,
        members,
        "only sender launch sidecars are selected"
    );
    assert_eq!(reads.1, reads_before.1, "no sidecar directory scan");
    assert!(
        rows <= members as u64,
        "{members} launch members copied {rows} rows"
    );
}

#[test]
fn agent_prompt_context_is_limited_to_sender_launch() {
    record_agent_prompt_context(false);
}

#[test]
fn agent_prompt_context_keeps_rest_certified_launch_occupant() {
    record_agent_prompt_context(true);
}

#[test]
fn launcher_prompt_context_is_limited_to_parent_launch() {
    let (_dir, store) = sender_context_room(
        true,
        crate::agents::LaunchParams {
            launched_by: Some(Box::new(crate::agents::LaunchedBy {
                kind: crate::ids::AgentKind::new_unchecked("codex"),
                agent_id: "sender-launch".into(),
            })),
            launch_depth: Some(1),
            ..Default::default()
        },
    );
    let expected_sender = certify_sender_rest(&store);
    let full = store.snapshot_cached().unwrap();
    let parent = crate::address::launch_row(
        full.agents.iter(),
        &crate::ids::AgentKind::new_unchecked("codex"),
        &"sender-launch".into(),
    )
    .unwrap();
    assert_eq!(parent.agent_id, expected_sender);
    let expected_from = format!("@{}", parent.name.as_deref().unwrap());
    let store = store.for_hook_ingress(crate::ids::EventId::new(), jiff::Timestamp::now());
    store.snapshot_with_context(|_, _| false).unwrap();
    let mut run = crate::store::run::RunRecord::new(
        workspace().workspace_id,
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        "launch work".to_owned(),
        workspace().worktree_root,
    );
    run.subagent = true;
    crate::harness::run::create(store.paths(), &run).unwrap();
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.observation.prompt = crate::agents::SanitizedPrompt::new(Some(&run.prompt));
    let rows_before = crate::testkit::rollup_rows_materialized();
    let reads_before = crate::testkit::sidecar_read_counts();
    record_conversation(
        &workspace(),
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &started,
        TestConversationInput {
            run_id: Some(&run.run_id),
            ..conversation_input(None, &[], &[])
        },
    )
    .unwrap();
    let reads = crate::testkit::sidecar_read_counts();
    let rows = crate::testkit::rollup_rows_materialized() - rows_before;
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].from.as_deref(), Some(expected_from.as_str()));
    assert_eq!(entries[0].origin(), crate::transcript::EntryOrigin::Agent);
    assert_eq!(
        effort_records(&store)[0]["sender_session"],
        expected_sender.as_str()
    );
    assert_eq!(
        reads.0 - reads_before.0,
        2,
        "only launcher sidecars are selected"
    );
    assert_eq!(reads.1, reads_before.1, "no sidecar directory scan");
    assert!(rows <= 2, "two launcher members copied {rows} rows");
}

#[test]
fn run_briefs_keep_loop_human_and_unresolved_parent_origins() {
    for (subagent, loop_task, expected_from) in [
        (false, Some("review"), Some("rimz")),
        (false, None, None),
        (true, None, Some("rimz")),
    ] {
        let (_dir, store) = store();
        let workspace = workspace();
        let mut run = crate::store::run::RunRecord::new(
            workspace.workspace_id.clone(),
            crate::ids::AgentKind::new_unchecked("claude"),
            crate::agents::PermissionMode::Auto,
            "inspect the infra".to_owned(),
            workspace.worktree_root.clone(),
        );
        run.subagent = subagent;
        run.loop_task = loop_task.map(ToOwned::to_owned);
        crate::harness::run::create(store.paths(), &run).unwrap();
        let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
        started.observation.prompt = crate::agents::SanitizedPrompt::new(Some(&run.prompt));
        record_conversation(
            &workspace,
            &store,
            crate::agents::definition_by_kind("claude").unwrap(),
            &started,
            TestConversationInput {
                run_id: Some(&run.run_id),
                ..conversation_input(None, &[], &[])
            },
        )
        .unwrap();
        let entries = crate::transcript::read_all(store.paths()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].entry, crate::transcript::TranscriptKind::Prompt);
        assert_eq!(entries[0].from.as_deref(), expected_from);
        assert_eq!(entries[0].text, run.prompt);
        if expected_from.is_some() {
            let mut ask = crate::transcript::TranscriptEntry::new(
                jiff::Timestamp::now(),
                run.kind.clone(),
                crate::ids::AgentSessionId::from("sess-1"),
                crate::transcript::TranscriptKind::Ask,
                String::new(),
            );
            ask.id = Some(crate::ids::AskId::parse("ask_0123456789abcdef").unwrap());
            crate::transcript::append(store.paths(), &ask).unwrap();
            started.receipt.waiting_cleared = true;
            record_conversation(
                &workspace,
                &store,
                crate::agents::definition_by_kind("claude").unwrap(),
                &started,
                TestConversationInput {
                    run_id: Some(&run.run_id),
                    ..conversation_input(None, &[], &[])
                },
            )
            .unwrap();
            let entries = crate::transcript::read_all(store.paths()).unwrap();
            assert_eq!(entries.len(), 3);
            assert_eq!(entries[2].entry, crate::transcript::TranscriptKind::Prompt);
            assert_eq!(entries[2].from.as_deref(), expected_from);
            assert!(has_open_native_ask(&store, "claude", "sess-1"));
        }
    }
}

#[test]
fn agent_message_does_not_answer_open_ask() {
    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::testkit::agent_state("claude", "sess-1", recent_at());
    let mut ask = crate::transcript::TranscriptEntry::new(
        recent_at(),
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::ids::AgentSessionId::from("sess-1"),
        crate::transcript::TranscriptKind::Ask,
        String::new(),
    );
    ask.id = Some(crate::ids::AskId::parse("ask_0123456789abcdef").unwrap());
    crate::transcript::append(store.paths(), &ask).unwrap();
    let message = crate::store::message::MessageRecord::new(
        workspace.workspace_id.clone(),
        &agent,
        "new context".to_owned(),
        crate::store::message::DeliveryGate::Done,
    )
    .with_sender(crate::store::message::MessageSender::Agent {
        kind: crate::ids::AgentKind::new_unchecked("codex"),
        agent_id: None,
        name: Some("planner".into()),
        profile: None,
        role: None,
        channel: None,
    });
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.receipt.waiting_cleared = true;
    started.observation.prompt = crate::agents::SanitizedPrompt::new(Some(
        "Type: AGENT_MESSAGE\nFrom: @planner\nContent:\nnew context",
    ));

    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &started,
        conversation_input(None, &[], std::slice::from_ref(&message)),
    )
    .unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].entry, crate::transcript::TranscriptKind::Message);
    assert!(has_open_native_ask(&store, "claude", "sess-1"));

    use crate::store::message::PromptSection;
    use crate::transcript::SectionOrigin;
    let sections = [
        PromptSection {
            text: "attributed".into(),
            origin: SectionOrigin::Agent("@planner".into()),
            record: None,
        },
        PromptSection {
            text: "harness".into(),
            origin: SectionOrigin::Harness,
            record: None,
        },
        PromptSection {
            text: message.text.clone(),
            origin: SectionOrigin::Human,
            record: Some(&message),
        },
        PromptSection {
            text: "first human".into(),
            origin: SectionOrigin::Human,
            record: None,
        },
        PromptSection {
            text: "second human".into(),
            origin: SectionOrigin::Human,
            record: None,
        },
    ];
    super::record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &started,
        ConversationInput {
            assistant_message: None,
            questions: &[],
            sections: &sections,
            run_id: None,
            mid_turn: false,
        },
    )
    .unwrap();
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    use crate::transcript::TranscriptKind;
    assert_eq!(
        entries[2..]
            .iter()
            .map(|entry| entry.entry)
            .collect::<Vec<_>>(),
        vec![
            TranscriptKind::Message,
            TranscriptKind::Prompt,
            TranscriptKind::Prompt,
            TranscriptKind::Answer,
            TranscriptKind::Prompt
        ]
    );
    assert_eq!(entries[4].message_id, Some(message.message_id));
    assert_eq!(entries[5].id, ask.id);
    assert_eq!(entries[5].text, "first human");
    assert!(!has_open_native_ask(&store, "claude", "sess-1"));
}

#[test]
fn prompt_without_waiting_transition_does_not_answer_stale_ask() {
    let (_dir, store) = store();
    let workspace = workspace();
    let mut ask = crate::transcript::TranscriptEntry::new(
        recent_at(),
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::ids::AgentSessionId::from("sess-1"),
        crate::transcript::TranscriptKind::Ask,
        String::new(),
    );
    ask.id = Some(crate::ids::AskId::parse("ask_0123456789abcdef").unwrap());
    crate::transcript::append(store.paths(), &ask).unwrap();
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.observation.prompt = crate::agents::SanitizedPrompt::new(Some("new task"));

    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &started,
        conversation_input(None, &[], &[]),
    )
    .unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(
        entries.last().unwrap().entry,
        crate::transcript::TranscriptKind::Prompt
    );
    assert!(has_open_native_ask(&store, "claude", "sess-1"));
}

#[test]
fn idless_ask_does_not_capture_prompt() {
    let (_dir, store) = store();
    let workspace = workspace();
    let ask = crate::transcript::TranscriptEntry::new(
        recent_at(),
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::ids::AgentSessionId::from("sess-1"),
        crate::transcript::TranscriptKind::Ask,
        String::new(),
    );
    crate::transcript::append(store.paths(), &ask).unwrap();
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.receipt.waiting_cleared = true;
    started.observation.prompt = crate::agents::SanitizedPrompt::new(Some("new task"));

    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &started,
        conversation_input(None, &[], &[]),
    )
    .unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(
        entries.last().unwrap().entry,
        crate::transcript::TranscriptKind::Prompt
    );
    assert!(has_open_native_ask(&store, "claude", "sess-1"));
}

#[test]
fn prompt_after_answered_ask_starts_a_new_turn() {
    let (_dir, store) = store();
    let workspace = workspace();
    let ask_id = crate::ids::AskId::parse("ask_0123456789abcdef").unwrap();
    let mut ask = crate::transcript::TranscriptEntry::new(
        recent_at(),
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::ids::AgentSessionId::from("sess-1"),
        crate::transcript::TranscriptKind::Ask,
        String::new(),
    );
    ask.id = Some(ask_id.clone());
    let mut answer = ask.clone();
    answer.at += jiff::SignedDuration::from_secs(1);
    answer.entry = crate::transcript::TranscriptKind::Answer;
    crate::transcript::append(store.paths(), &ask).unwrap();
    crate::transcript::append(store.paths(), &answer).unwrap();
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.receipt.waiting_cleared = true;
    started.observation.prompt = crate::agents::SanitizedPrompt::new(Some("next task"));

    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &started,
        conversation_input(None, &[], &[]),
    )
    .unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(
        entries.last().unwrap().entry,
        crate::transcript::TranscriptKind::Prompt
    );
    assert_eq!(entries.last().unwrap().text, "next task");
}

#[test]
fn duplicate_answer_race_preserves_prompt() {
    let (_dir, store) = store();
    let ask_id = crate::ids::AskId::parse("ask_0123456789abcdef").unwrap();
    let prompt = crate::transcript::TranscriptEntry::new(
        recent_at(),
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::ids::AgentSessionId::from("sess-1"),
        crate::transcript::TranscriptKind::Prompt,
        "next task".to_owned(),
    );
    let mut answer = prompt.clone();
    answer.entry = crate::transcript::TranscriptKind::Answer;
    answer.id = Some(ask_id);
    let mut existing_answer = answer.clone();
    existing_answer.at += jiff::SignedDuration::from_secs(1);
    crate::transcript::append(store.paths(), &existing_answer).unwrap();

    append_turn_entry(store.paths(), &answer, Some(&prompt)).unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].entry, crate::transcript::TranscriptKind::Prompt);
    assert_eq!(entries[1].entry, crate::transcript::TranscriptKind::Answer);
}

#[test]
fn replay_keeps_a_prompt_that_answered_a_native_ask() {
    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let mut ask = crate::transcript::TranscriptEntry::new(
        recent_at(),
        agent.spec().kind_id(),
        "sess-1".into(),
        crate::transcript::TranscriptKind::Ask,
        String::new(),
    );
    ask.id = Some(crate::ids::AskId::parse("ask_0123456789abcdef").unwrap());
    crate::transcript::append(store.paths(), &ask).unwrap();
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.receipt.waiting_cleared = true;
    started.observation.prompt = crate::agents::SanitizedPrompt::new(Some("safe"));
    let frame = conversation_frame(&workspace);
    let scoped = store.for_hook_ingress(frame.event_id.clone(), frame.ts);
    for attempt in [
        crate::hook_drain::FrameAttempt::First,
        crate::hook_drain::FrameAttempt::Replay,
    ] {
        crate::hook_drain::with_frame_env(&frame, attempt, || {
            record_conversation(
                &workspace,
                &scoped,
                agent,
                &started,
                conversation_input(None, &[], &[]),
            )
        })
        .unwrap();
    }
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(
        entries.len(),
        2,
        "replay must not turn the answer into a prompt"
    );
    assert_eq!(entries[1].entry, crate::transcript::TranscriptKind::Answer);
    assert_eq!(entries[1].ingress.as_ref(), Some(&frame.event_id));
}

#[test]
fn replay_finishes_a_partially_recorded_prompt_batch() {
    use crate::store::message::PromptSection;
    use crate::transcript::{SectionOrigin, TranscriptKind};

    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let frame = conversation_frame(&workspace);
    let scoped = store.for_hook_ingress(frame.event_id.clone(), frame.ts);
    let mut first = crate::transcript::TranscriptEntry::new(
        frame.ts,
        agent.spec().kind_id(),
        "sess-1".into(),
        TranscriptKind::Prompt,
        "first".into(),
    );
    first.ingress = Some(frame.event_id.clone());
    crate::transcript::append(store.paths(), &first).unwrap();
    let sections = ["first", "second"].map(|text| PromptSection {
        text: text.into(),
        origin: SectionOrigin::Human,
        record: None,
    });
    for _ in 0..2 {
        crate::hook_drain::with_frame_env(&frame, crate::hook_drain::FrameAttempt::Replay, || {
            super::record_conversation(
                &workspace,
                &scoped,
                agent,
                &recorded(LifecycleSignal::TurnStarted { turn_id: None }),
                ConversationInput {
                    assistant_message: None,
                    questions: &[],
                    sections: &sections,
                    run_id: None,
                    mid_turn: false,
                },
            )
        })
        .unwrap();
    }
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(
        entries.len(),
        2,
        "replay must append only the missing section"
    );
    assert_eq!(entries[0], first);
    assert_eq!(entries[1].text, "second");
    assert_eq!(entries[1].entry, TranscriptKind::Prompt);
    assert_eq!(entries[1].ingress.as_ref(), Some(&frame.event_id));
    let effort = effort_records(&store);
    assert_eq!(
        effort.len(),
        1,
        "replay credits only the newly appended section"
    );
    assert_eq!(effort[0]["event"], "from_user");
    assert_eq!(effort[0]["at"], entries[1].at.to_string());
}

#[test]
fn effort_counts_only_appended_human_prompts_and_agent_messages() {
    use crate::agents::{AgentContext, AgentStatus, AgentTurnError, TurnErrorClass};
    use crate::store::message::{DeliveryGate, MessageRecord, MessageSender, PromptSection};
    use crate::transcript::{SectionOrigin, TranscriptKind};

    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    append_launched_agent(
        &store,
        "codex",
        "native-sender",
        Some("sender-launch"),
        "sender",
        Default::default(),
    );
    let now = jiff::Timestamp::now();
    let mut snapshot = store.snapshot().unwrap();
    let rows = std::sync::Arc::make_mut(&mut snapshot.agents);
    let sender = &mut rows[0];
    sender.status = AgentStatus::Running;
    sender.registered_at = None;
    sender.last_activity = now - std::time::Duration::from_secs(2);
    sender.turn_started_at = Some(now - std::time::Duration::from_secs(2));
    let mut shadowed = sender.clone();
    shadowed.agent_id = "a-shadowed-peer".into();
    shadowed.name = Some("shadowed".into());
    shadowed.last_activity = now - std::time::Duration::from_secs(1);
    shadowed.turn_started_at = Some(now - std::time::Duration::from_secs(1));
    rows.push(shadowed);
    crate::disk::atomic::write_temp_then_rename_cache(
        &store.paths().latest_snapshot().unwrap(),
        &snapshot,
    )
    .unwrap();
    crate::store::agent_context::write(
        store.runtime_paths(),
        "codex",
        "a-shadowed-peer",
        &AgentContext {
            turn_error: Some(AgentTurnError {
                model: None,
                ended_turn: false,
                class: TurnErrorClass::PausedOverloaded,
                at: now,
                label: None,
                refill_at: None,
            }),
            ..AgentContext::new("codex", now)
        },
        None,
        false,
    )
    .unwrap();
    let receiver = crate::testkit::agent_state("claude", "sess-1", recent_at());
    let message = MessageRecord::new(
        workspace.workspace_id.clone(),
        &receiver,
        "queued".into(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Agent {
        agent_id: Some("sender-launch".into()),
        kind: crate::ids::AgentKind::new_unchecked("codex"),
        name: Some("sender".into()),
        profile: None,
        role: None,
        channel: None,
    });
    let ask_id = crate::ids::AskId::parse("ask_0123456789abcdef").unwrap();
    let mut ask = crate::transcript::TranscriptEntry::new(
        recent_at(),
        agent.spec().kind_id(),
        "sess-1".into(),
        TranscriptKind::Ask,
        String::new(),
    );
    ask.id = Some(ask_id);
    crate::transcript::append(store.paths(), &ask).unwrap();
    let sections = [
        (SectionOrigin::Human, None),
        (SectionOrigin::Agent("@sender".into()), Some(&message)),
        (SectionOrigin::Human, None),
        (SectionOrigin::Harness, None),
        (SectionOrigin::Notice("@rimz".into()), None),
        (SectionOrigin::Subagent("@child".into()), None),
        (SectionOrigin::Agent("@header-only".into()), None),
    ]
    .into_iter()
    .map(|(origin, record)| PromptSection {
        origin,
        record,
        text: "text".into(),
    })
    .collect::<Vec<_>>();
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.receipt.waiting_cleared = true;
    super::record_conversation(
        &workspace,
        &store,
        agent,
        &started,
        ConversationInput {
            assistant_message: None,
            questions: &[],
            sections: &sections,
            run_id: None,
            mid_turn: false,
        },
    )
    .unwrap();
    let effort = effort_records(&store);
    assert_eq!(
        effort.len(),
        3,
        "answers, harness prompts, waits and reports do not count"
    );
    assert_eq!(effort[0]["event"], "from_agent");
    assert_eq!(effort[0]["sender_kind"], "codex");
    assert_eq!(effort[0]["sender_session"], "native-sender");
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert!(entries.iter().any(
        |entry| entry.message_id.as_ref() == Some(&message.message_id)
            && entry.from.as_deref() == Some("@sender")
    ));
    assert_eq!(effort[1]["event"], "from_user");
    assert_eq!(effort[2]["event"], "from_agent");
    assert!(effort[2].get("sender_session").is_none());
    assert!(effort[2].get("sender_kind").is_none());
}

#[test]
fn replay_does_not_count_a_queued_answer_as_a_prompt_entry() {
    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let frame = conversation_frame(&workspace);
    let scoped = store.for_hook_ingress(frame.event_id.clone(), frame.ts);
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.observation.prompt = crate::agents::SanitizedPrompt::new(Some("new task"));
    started.observation.ask_queue = Some(crate::agents::AskQueueEdit {
        answered: vec![crate::agents::AnsweredQuestion {
            ask_id: Some(crate::ids::AskId::parse("ask_0123456789abcdef").unwrap()),
            native_key: "queued-question".into(),
            answer: "safe".into(),
        }],
        ..Default::default()
    });
    for _ in 0..2 {
        crate::hook_drain::with_frame_env(&frame, crate::hook_drain::FrameAttempt::Replay, || {
            record_conversation(
                &workspace,
                &scoped,
                agent,
                &started,
                conversation_input(None, &[], &[]),
            )
        })
        .unwrap();
    }
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(
        entries.len(),
        2,
        "the queued answer must not consume the prompt"
    );
    assert_eq!(entries[0].entry, crate::transcript::TranscriptKind::Answer);
    assert_eq!(entries[1].entry, crate::transcript::TranscriptKind::Prompt);
    assert_eq!(entries[1].text, "new task");
    assert_eq!(entries[1].ingress.as_ref(), Some(&frame.event_id));
}

#[test]
fn replay_does_not_count_a_queued_ask_as_the_blocking_ask() {
    use crate::transcript::{AskQuestion, TranscriptKind};

    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let frame = conversation_frame(&workspace);
    let scoped = store.for_hook_ingress(frame.event_id.clone(), frame.ts);
    let queued_id = crate::ids::AskId::parse("ask_0123456789abcdef").unwrap();
    let blocking_id = crate::ids::AskId::parse("ask_fedcba9876543210").unwrap();
    let question = AskQuestion {
        question: "Choose?".into(),
        options: vec![],
        multi_select: false,
        has_option_previews: false,
    };
    let mut queued = crate::transcript::TranscriptEntry::new(
        frame.ts,
        agent.spec().kind_id(),
        "sess-1".into(),
        TranscriptKind::Ask,
        String::new(),
    );
    queued.id = Some(queued_id.clone());
    queued.ingress = Some(frame.event_id.clone());
    queued.questions = vec![question.clone()];
    crate::transcript::append(store.paths(), &queued).unwrap();
    let mut waiting = recorded(LifecycleSignal::AwaitingInput {
        extra_questions: 0,
        kind: crate::agents::AskKind::Question,
        ask_id: Some(blocking_id.clone()),
        detail: None,
        native_key: None,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    waiting.observation.ask_queue = Some(crate::agents::AskQueueEdit {
        queued: vec![crate::agents::QueuedQuestion {
            ask_id: Some(queued_id),
            native_key: "queued-question".into(),
            detail: String::new(),
            question: question.clone(),
        }],
        ..Default::default()
    });
    for _ in 0..2 {
        crate::hook_drain::with_frame_env(&frame, crate::hook_drain::FrameAttempt::Replay, || {
            record_conversation(
                &workspace,
                &scoped,
                agent,
                &waiting,
                conversation_input(None, std::slice::from_ref(&question), &[]),
            )
        })
        .unwrap();
    }
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(
        entries.len(),
        2,
        "the queued ask must not consume the blocking ask"
    );
    assert_eq!(entries[0], queued);
    assert_eq!(entries[1].id, Some(blocking_id));
    assert_eq!(entries[1].ingress.as_ref(), Some(&frame.event_id));
}

#[test]
fn unheadered_system_batch_keeps_each_confirmed_message_causal() {
    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::testkit::agent_state("claude", "sess-1", recent_at());
    let first = crate::store::message::MessageRecord::new(
        workspace.workspace_id.clone(),
        &agent,
        "\nfirst\n".to_owned(),
        crate::store::message::DeliveryGate::Done,
    )
    .with_sender(crate::store::message::MessageSender::System);
    let second = crate::store::message::MessageRecord::new(
        workspace.workspace_id.clone(),
        &agent,
        "\nsecond\n".to_owned(),
        crate::store::message::DeliveryGate::Done,
    )
    .with_sender(crate::store::message::MessageSender::System);
    let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
    started.observation.prompt = crate::agents::SanitizedPrompt::new(Some("first\n\n\n\nsecond"));

    record_conversation(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &started,
        conversation_input(None, &[], &[first.clone(), second.clone()]),
    )
    .unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].message_id.as_ref(), Some(&first.message_id));
    assert_eq!(entries[1].message_id.as_ref(), Some(&second.message_id));
    assert_eq!(entries[0].from.as_deref(), Some("rimz"));
    assert_eq!(entries[1].from.as_deref(), Some("rimz"));
    assert_eq!(
        crate::store::agent_context::read_one(store.runtime_paths(), "claude", "sess-1")
            .unwrap()
            .context
            .turn_opened_by,
        vec![first.message_id, second.message_id]
    );
}

#[test]
fn in_flight_turn_openers_keep_origin_causality_and_spend() {
    use crate::store::message::{
        DeliveryGate, MessageBody, MessageRecord, MessageSender, MessageStatus,
        classify_submitted_prompt,
    };
    use crate::transcript::TranscriptKind;
    let agent_sender = MessageSender::Agent {
        agent_id: None,
        kind: crate::ids::AgentKind::new_unchecked("codex"),
        name: None,
        profile: None,
        role: Some("coder".to_owned()),
        channel: None,
    };
    for (sender, body, kind, from, user_inputs) in [
        (
            MessageSender::System,
            MessageBody::Command,
            TranscriptKind::Prompt,
            Some("rimz"),
            0,
        ),
        (
            MessageSender::Human,
            MessageBody::Command,
            TranscriptKind::Prompt,
            None,
            1,
        ),
        (
            agent_sender,
            MessageBody::Command,
            TranscriptKind::Message,
            Some("@coder"),
            0,
        ),
        (
            MessageSender::System,
            MessageBody::Prompt,
            TranscriptKind::Prompt,
            Some("rimz"),
            0,
        ),
    ] {
        let (dir, store) = store();
        let workspace = workspace();
        let agent = crate::agents::definition_by_kind("claude").unwrap();
        let state = crate::testkit::agent_state("claude", "sess-1", recent_at());
        let mut message = MessageRecord::new(
            workspace.workspace_id.clone(),
            &state,
            "/compact".to_owned(),
            DeliveryGate::Done,
        )
        .with_sender(sender)
        .with_body(body);
        message.status = MessageStatus::Sent;
        store.queue_message(&message, "session").unwrap();
        let mut started = recorded(LifecycleSignal::TurnStarted { turn_id: None });
        started.observation.prompt = crate::agents::SanitizedPrompt::new(Some("/compact"));
        let in_flight = in_flight_messages_for_lifecycle(&store, agent, &started);
        assert_eq!(in_flight.len(), 1);
        if body == MessageBody::Command {
            assert!(
                confirm_sent_message_for_lifecycle(&store, agent, &started, &workspace)
                    .delivered
                    .is_empty()
            );
        }
        let sections =
            classify_submitted_prompt("/compact", &[], &in_flight.iter().collect::<Vec<_>>());
        super::record_conversation(
            &workspace,
            &store,
            agent,
            &started,
            ConversationInput {
                assistant_message: None,
                questions: &[],
                sections: &sections,
                run_id: None,
                mid_turn: false,
            },
        )
        .unwrap();
        record_user_input_for_lifecycle(
            &workspace,
            agent,
            &started,
            crate::store::message::human_opened_turn(
                &started.observation,
                &Value::Null,
                &sections,
                &[],
                false,
            ),
            Some(dir.path()),
        );
        let entries = crate::transcript::read_all(store.paths()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].entry, kind);
        assert_eq!(entries[0].from.as_deref(), from);
        assert_eq!(entries[0].message_id.as_ref(), Some(&message.message_id));
        assert_eq!(
            store.list_messages().unwrap()[0].status,
            MessageStatus::Sent
        );
        assert_eq!(
            crate::store::agent_context::read_one(store.runtime_paths(), "claude", "sess-1")
                .unwrap()
                .context
                .turn_opened_by,
            vec![message.message_id]
        );
        assert_eq!(
            crate::agents::spending::user_input::load_in(dir.path()).len(),
            user_inputs
        );
        let typed = classify_submitted_prompt("real typed prompt", &[], &[]);
        record_user_input_for_lifecycle(
            &workspace,
            agent,
            &started,
            crate::store::message::human_opened_turn(
                &started.observation,
                &Value::Null,
                &typed,
                &[],
                false,
            ),
            Some(dir.path()),
        );
        assert_eq!(
            crate::agents::spending::user_input::load_in(dir.path()).len(),
            user_inputs + 1
        );
    }
}

#[test]
fn an_entry_takes_the_rows_lane_and_the_checkouts_only_without_a_row() {
    let workspace = ResolvedWorkspace {
        worktree_root: workspace().project_root,
        ..workspace()
    };
    let mut row = crate::testkit::agent_state("claude", "sess-1", recent_at());
    row.channel = Some("design".to_owned());
    row.lane = None;
    assert_eq!(entry_lane_name(&workspace, Some(&row), None), None);
    crate::testkit::set_lane(&mut row, "design");
    assert_eq!(
        entry_lane_name(&workspace, Some(&row), None)
            .as_ref()
            .map(|lane| lane.as_str()),
        Some("design")
    );
    assert_eq!(
        entry_lane_name(&workspace, None, None)
            .as_ref()
            .map(|lane| lane.as_str()),
        Some("root")
    );
}

#[test]
fn claimed_auto_approve_ask_keeps_harness_origin_when_hook_fires_first() {
    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let ask_id = crate::ids::AskId::parse("ask_0123456789abcdef").unwrap();

    // Open a native permission ask (which writes no TranscriptKind::Ask entry), then claim it
    // as auto-approve does immediately before pressing the key.
    let mut ask_obs = crate::agents::AgentLifecycleObservation::new(
        Some("sess-1".into()),
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: crate::agents::AskKind::Permission,
            detail: Some("Bash: ls".to_owned()),
            ask_id: Some(ask_id.clone()),
            native_key: None,
            granted_mode: Some(crate::agents::PermissionMode::Auto),
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    ask_obs.launch.mode = Some(crate::agents::PermissionMode::AutoApprove);
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: agent.spec().kind_id(),
            event_name: "PermissionRequest",
            observation: &ask_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(
        crate::store::auto_approve::claim(
            store.paths(),
            crate::store::auto_approve::AutoApproveClaim {
                ask_id: ask_id.clone(),
                kind: agent.spec().kind_id(),
                agent_id: "sess-1".into(),
                claimed_at: recent_at(),
                keys_sent: false,
                provisional: false,
            },
        )
        .unwrap()
    );
    assert!(crate::store::auto_approve::mark_sent(store.paths(), &ask_id).unwrap());

    // Decode a real Claude PostToolUse carrying native answers before the helper writes its entry.
    let payload = serde_json::json!({
        "hook_event_name": "PostToolUse",
        "session_id": "sess-1",
        "tool_name": "AskUserQuestion",
        "tool_response": {
            "answers": { "Bash: ls": "allow" }
        }
    });
    let decoded = agent
        .decode_hook("PostToolUse", &payload, &std::collections::BTreeMap::new())
        .unwrap();
    assert!(decoded.native_answers().is_some());
    let tool_obs = decoded.lifecycle().cloned().expect("lifecycle");
    let receipt = store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: agent.spec().kind_id(),
            event_name: "PostToolUse",
            observation: &tool_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(receipt.waiting_cleared);
    assert_eq!(receipt.cleared_ask_id.as_ref(), Some(&ask_id));
    let recorded = RecordedLifecycle {
        observation: tool_obs,
        model_hint: None,
        receipt,
    };

    record_native_answer(&workspace, &store, agent, &decoded, Some(&recorded));

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].entry, crate::transcript::TranscriptKind::Answer);
    assert_eq!(entries[0].id.as_ref(), Some(&ask_id));
    assert_eq!(
        entries[0].from.as_deref(),
        Some(crate::transcript::HARNESS_FROM),
        "sent auto-approve ask must keep RimZ origin, never human"
    );
    assert_eq!(entries[0].origin(), crate::transcript::EntryOrigin::Harness);
}

#[test]
fn unsent_auto_approve_claim_leaves_user_answer_as_human() {
    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let ask_id = crate::ids::AskId::parse("ask_0123456789abcde0").unwrap();

    let mut ask_obs = crate::agents::AgentLifecycleObservation::new(
        Some("sess-1".into()),
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: crate::agents::AskKind::Permission,
            detail: Some("Bash: ls".to_owned()),
            ask_id: Some(ask_id.clone()),
            native_key: None,
            granted_mode: Some(crate::agents::PermissionMode::Auto),
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    ask_obs.launch.mode = Some(crate::agents::PermissionMode::AutoApprove);
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: agent.spec().kind_id(),
            event_name: "PermissionRequest",
            observation: &ask_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    // Claim exists without `keys_sent` (simulating a failed press that sent nothing).
    assert!(
        crate::store::auto_approve::claim(
            store.paths(),
            crate::store::auto_approve::AutoApproveClaim {
                ask_id: ask_id.clone(),
                kind: agent.spec().kind_id(),
                agent_id: "sess-1".into(),
                claimed_at: recent_at(),
                keys_sent: false,
                provisional: false,
            },
        )
        .unwrap()
    );

    let payload = serde_json::json!({
        "hook_event_name": "PostToolUse",
        "session_id": "sess-1",
        "tool_name": "AskUserQuestion",
        "tool_response": {
            "answers": { "Bash: ls": "allow" }
        }
    });
    let decoded = agent
        .decode_hook("PostToolUse", &payload, &std::collections::BTreeMap::new())
        .unwrap();
    let tool_obs = decoded.lifecycle().cloned().expect("lifecycle");
    let receipt = store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: agent.spec().kind_id(),
            event_name: "PostToolUse",
            observation: &tool_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    let recorded = RecordedLifecycle {
        observation: tool_obs,
        model_hint: None,
        receipt,
    };

    record_native_answer(&workspace, &store, agent, &decoded, Some(&recorded));

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id.as_ref(), Some(&ask_id));
    assert_eq!(
        entries[0].from.as_deref(),
        Some(crate::transcript::HUMAN_FROM),
        "unsent claim must leave the user's later answer attributed to the user"
    );
    assert_eq!(entries[0].origin(), crate::transcript::EntryOrigin::Human);
}

#[test]
fn claimed_auto_approve_ask_deduplicates_without_restamping_when_helper_writes_first() {
    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let ask_id = crate::ids::AskId::parse("ask_fedcba9876543210").unwrap();

    let mut ask_obs = crate::agents::AgentLifecycleObservation::new(
        Some("sess-1".into()),
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: crate::agents::AskKind::Permission,
            detail: Some("Bash: ls".to_owned()),
            ask_id: Some(ask_id.clone()),
            native_key: None,
            granted_mode: Some(crate::agents::PermissionMode::Auto),
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    ask_obs.launch.mode = Some(crate::agents::PermissionMode::AutoApprove);
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: agent.spec().kind_id(),
            event_name: "PermissionRequest",
            observation: &ask_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(
        crate::store::auto_approve::claim(
            store.paths(),
            crate::store::auto_approve::AutoApproveClaim {
                ask_id: ask_id.clone(),
                kind: agent.spec().kind_id(),
                agent_id: "sess-1".into(),
                claimed_at: recent_at(),
                keys_sent: true,
                provisional: false,
            },
        )
        .unwrap()
    );

    // Helper already wrote its RimZ-origin answer before PostToolUse reaches record_native_answer.
    let mut helper_entry = crate::transcript::TranscriptEntry::new(
        recent_at(),
        agent.spec().kind_id(),
        "sess-1".into(),
        crate::transcript::TranscriptKind::Answer,
        "allow".to_owned(),
    );
    helper_entry.id = Some(ask_id.clone());
    helper_entry.from = Some(crate::transcript::HARNESS_FROM.to_owned());
    assert!(crate::transcript::append_answer_if_missing(store.paths(), &helper_entry).unwrap());

    let payload = serde_json::json!({
        "hook_event_name": "PostToolUse",
        "session_id": "sess-1",
        "tool_name": "AskUserQuestion",
        "tool_response": {
            "answers": { "Bash: ls": "allow" }
        }
    });
    let decoded = agent
        .decode_hook("PostToolUse", &payload, &std::collections::BTreeMap::new())
        .unwrap();
    let tool_obs = decoded.lifecycle().cloned().expect("lifecycle");
    let receipt = store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: agent.spec().kind_id(),
            event_name: "PostToolUse",
            observation: &tool_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    let recorded = RecordedLifecycle {
        observation: tool_obs,
        model_hint: None,
        receipt,
    };

    record_native_answer(&workspace, &store, agent, &decoded, Some(&recorded));

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 1, "idempotent dedup must keep one answer");
    assert_eq!(entries[0].id.as_ref(), Some(&ask_id));
    assert_eq!(
        entries[0].from.as_deref(),
        Some(crate::transcript::HARNESS_FROM)
    );
    assert_eq!(entries[0].origin(), crate::transcript::EntryOrigin::Harness);
}

#[test]
fn record_native_answer_skips_store_read_when_hook_has_no_answers() {
    let (_dir, store) = store();
    let workspace = workspace();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let ask_id = crate::ids::AskId::parse("ask_0123456789abcdef").unwrap();

    let ask_obs = crate::agents::AgentLifecycleObservation::new(
        Some("sess-1".into()),
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: crate::agents::AskKind::Permission,
            detail: Some("Bash: ls".to_owned()),
            ask_id: Some(ask_id),
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: agent.spec().kind_id(),
            event_name: "PermissionRequest",
            observation: &ask_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    let _ = store.snapshot_cached().unwrap();

    let payload = serde_json::json!({
        "hook_event_name": "PostToolUse",
        "session_id": "sess-1",
        "tool_name": "Bash",
        "tool_input": { "command": "ls" }
    });
    let decoded = agent
        .decode_hook("PostToolUse", &payload, &std::collections::BTreeMap::new())
        .unwrap();
    assert!(decoded.native_answers().is_none());

    let rows_before = crate::testkit::rollup_rows_materialized();
    let reads_before = crate::testkit::sidecar_read_counts();
    record_native_answer(&workspace, &store, agent, &decoded, None);
    let rows_after = crate::testkit::rollup_rows_materialized();
    let reads_after = crate::testkit::sidecar_read_counts();

    assert_eq!(
        rows_after - rows_before,
        0,
        "hook without native answers must not read agent state from the store"
    );
    assert_eq!(
        reads_after, reads_before,
        "hook without native answers must not read sidecars"
    );
    assert!(
        crate::transcript::read_all(store.paths())
            .unwrap()
            .is_empty()
    );
}
