use super::super::transcript::{with_codex_config_path, with_codex_sessions_root};
use super::*;
use crate::agents::SessionOrigin;
use crate::agents::testkit::{hook_lifecycle, hook_observation, hook_output};

#[test]
fn hook_observation_reads_the_window_from_the_latest_task_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    std::fs::write(
        &path,
        concat!(
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":120,"total_tokens":128},"model_context_window":258400}}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_started","model_context_window":828400}}"#,
        ),
    )
    .unwrap();
    let observation = hook_observation(
        &CodexAdapter,
        "UserPromptSubmit",
        &json!({"session_id": "sess-1", "prompt": "next", "transcript_path": path}),
    )
    .unwrap();
    assert_eq!(observation.usage.context_window, Some(828_400));
    assert_eq!(
        observation
            .usage
            .reading()
            .and_then(crate::agents::context::reading::ContextReading::occupancy_tokens),
        Some(120)
    );
}

#[test]
fn observe_lifecycle_maps_each_event_to_its_signal() {
    // Each root event payload maps to its lifecycle signal.
    // Identity and subagent boundaries are covered separately below.
    use LifecycleSignal::*;
    let cases: &[(&str, serde_json::Value, Option<LifecycleSignal>)] = &[
        (
            "SessionStart",
            json!({"session_id":"s","source":"compact"}),
            Some(CompactionEnded {
                auto: None,
                failed: false,
                echo: true,
            }),
        ),
        (
            "SessionStart",
            json!({"session_id":"s","source":"startup"}),
            Some(Registered),
        ),
        (
            "SessionStart",
            json!({"session_id":"s","source":"resume"}),
            Some(Registered),
        ),
        (
            "SessionStart",
            json!({"session_id":"s","source":"clear"}),
            Some(Registered),
        ),
        (
            "SessionStart",
            json!({"session_id":"s","source":"future"}),
            Some(Registered),
        ),
        (
            "PreCompact",
            json!({"session_id":"s","trigger":"manual"}),
            Some(Compacting),
        ),
        (
            "PostCompact",
            json!({"session_id":"s","trigger":"auto"}),
            Some(CompactionEnded {
                auto: Some(true),
                failed: false,
                echo: false,
            }),
        ),
        (
            "PostCompact",
            json!({"session_id":"s","trigger":"manual"}),
            Some(CompactionEnded {
                auto: Some(false),
                failed: false,
                echo: false,
            }),
        ),
        (
            "PostCompact",
            json!({"session_id":"s","trigger":"future"}),
            Some(CompactionEnded {
                auto: None,
                failed: false,
                echo: false,
            }),
        ),
        (
            "PostCompact",
            json!({"session_id":"s"}),
            Some(CompactionEnded {
                auto: None,
                failed: false,
                echo: false,
            }),
        ),
        (
            "PreToolUse",
            json!({"session_id":"s","tool_name":"shell"}),
            Some(ToolUsed {
                effect: ToolEffect::Observed,
                name: None,
                native_key: None,
                turn_id: None,
            }),
        ),
        (
            "PostToolUse",
            json!({"session_id":"s","turn_id":"turn-1","tool_name":"shell"}),
            Some(ToolUsed {
                effect: ToolEffect::Mutating,
                name: Some("shell".to_owned()),
                native_key: None,
                turn_id: Some("turn-1".to_owned()),
            }),
        ),
        (
            "PostToolUse",
            json!({"session_id":"s","tool_name":"Bash"}),
            Some(ToolUsed {
                effect: ToolEffect::Mutating,
                name: Some("Bash".to_owned()),
                native_key: None,
                turn_id: None,
            }),
        ),
        (
            "PostToolUse",
            json!({"session_id":"s","tool_name":"read"}),
            Some(ToolUsed {
                effect: ToolEffect::Observed,
                name: Some("read".to_owned()),
                native_key: None,
                turn_id: None,
            }),
        ),
        (
            "PostToolUse",
            json!({"session_id":"s","tool_name":"request_user_input"}),
            Some(ToolUsed {
                effect: ToolEffect::Observed,
                name: Some("request_user_input".to_owned()),
                native_key: None,
                turn_id: None,
            }),
        ),
        (
            "Stop",
            json!({"session_id":"s"}),
            Some(TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            }),
        ),
        (
            "Stop",
            json!({"session_id":"s","turn_id":"turn-1"}),
            Some(TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: Some("turn-1".to_owned()),
            }),
        ),
        (
            "UserPromptSubmit",
            json!({"session_id":"s","turn_id":"turn-1","prompt":"next"}),
            Some(TurnStarted { turn_id: None }),
        ),
        (
            "Stop",
            json!({"session_id":"s","status":"failed"}),
            Some(TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            }),
        ),
        (
            "Interrupt",
            json!({"session_id":"s","turn_id":"turn-1"}),
            Some(TurnInterrupted {
                turn_id: Some("turn-1".to_owned()),
            }),
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(event, payload, _)| {
            hook_observation(&CodexAdapter, event, payload).map(|obs| obs.signal)
        })
        .collect();
    let expected: Vec<_> = cases.iter().map(|(_, _, signal)| signal.clone()).collect();
    assert_eq!(actual, expected);

    // A SessionStart carries the session as the agent identity and no task.
    let session = hook_lifecycle(
        &CodexAdapter,
        "SessionStart",
        &json!({"session_id":"sess-1","source":"startup"}),
    );
    assert_eq!(session.agent_id.as_deref(), Some("sess-1"));
    assert_eq!(session.task, None);
}

#[test]
fn stop_on_resting_plan_becomes_plan_approval_with_detail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-plan.jsonl");
    std::fs::write(
        &path,
        concat!(
            r##"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","text":"# Ship\n\nImplement it."}}}"##,
            "\n",
        ),
    )
    .unwrap();
    let payload = json!({
        "session_id": "sess-plan",
        "turn_id": "turn-plan",
        "transcript_path": path,
        "last_assistant_message": "Codex says:"
    });

    let observation = hook_lifecycle(&CodexAdapter, "Stop", &payload);
    assert_eq!(
        observation.signal,
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::PlanApproval,
            ask_id: None,
            detail: Some("Requesting plan approval:".to_owned()),
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: Some("# Ship Implement it.".to_owned()),
        }
    );
    let mut output = hook_output(&CodexAdapter, "Stop", &payload);
    let questions = output.questions().to_vec();
    assert_eq!(
        questions[0].question,
        "Requesting plan approval:\n\n# Ship\n\nImplement it."
    );
    assert_eq!(questions[0].options[0].label, "implement");
    assert_eq!(
        output.take_lifecycle().unwrap().signal,
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::PlanApproval,
            ask_id: None,
            detail: Some("Requesting plan approval:".to_owned()),
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: Some("# Ship Implement it.".to_owned()),
        }
    );
}

#[test]
fn stop_over_a_rollout_error_ends_the_turn_errored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-error.jsonl");
    std::fs::write(
        &path,
        concat!(
            r#"{"timestamp":"2026-07-13T10:00:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"}}"#,
            "\n",
            r#"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"stream_error","message":"provider failed"}}"#,
            "\n",
        ),
    )
    .unwrap();

    let output = hook_output(
        &CodexAdapter,
        "Stop",
        &json!({
            "session_id": "sess-1",
            "turn_id": "turn-1",
            "transcript_path": path,
        }),
    );
    assert!(output.turn_error().is_some());
    assert_eq!(
        output.lifecycle().map(|observation| &observation.signal),
        Some(&LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: Some("turn-1".to_owned()),
        })
    );
}

#[test]
fn messageless_stop_keeps_raw_turn_error_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-messageless.jsonl");
    std::fs::write(
        &path,
        concat!(
            r#"{"timestamp":"2026-07-13T10:00:03Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-messageless","last_agent_message":null}}"#,
            "\n",
        ),
    )
    .unwrap();

    let observation = hook_lifecycle(
        &CodexAdapter,
        "Stop",
        &json!({
            "session_id": "sess-messageless",
            "turn_id": "turn-messageless",
            "transcript_path": path,
        }),
    );

    assert_eq!(
        observation.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: Some("turn-messageless".to_owned()),
        }
    );
}

#[test]
fn root_and_child_lifecycle_events_keep_identity_boundaries() {
    let prompt = hook_lifecycle(
        &CodexAdapter,
        "UserPromptSubmit",
        &json!({ "session_id": "sess-1", "prompt": "fix auth flow" }),
    );
    assert_eq!(prompt.agent_id.as_deref(), Some("sess-1"));
    assert_eq!(
        prompt.signal,
        LifecycleSignal::TurnStarted { turn_id: None }
    );
    assert_eq!(prompt.task.as_deref(), Some("fix auth flow"));

    let start = hook_lifecycle(
        &CodexAdapter,
        "SubagentStart",
        &json!({
            "session_id": "sess-parent",
            "agent_id": "child-thread-1",
            "agent_type": "review",
        }),
    );
    assert_eq!(start.agent_id.as_deref(), Some("child-thread-1"));
    assert_eq!(start.signal, LifecycleSignal::SubagentStarted);
    assert_eq!(start.agent_name.as_deref(), Some("review"));
    assert_eq!(start.task.as_deref(), Some("review"));
    assert_eq!(start.launch.role.as_deref(), Some("review"));
    assert_eq!(start.parent_agent_id.as_deref(), Some("sess-parent"));

    let stop = hook_lifecycle(
        &CodexAdapter,
        "SubagentStop",
        &json!({
            "session_id": "sess-parent",
            "agent_id": "child-thread-1",
            "agent_type": "review",
        }),
    );
    assert_eq!(stop.agent_id.as_deref(), Some("child-thread-1"));
    assert_eq!(
        stop.signal,
        LifecycleSignal::SubagentStopped { errored: false }
    );
    assert_eq!(stop.subagent_outcome, None);
    assert_eq!(stop.task.as_deref(), Some("review"));
    assert_eq!(stop.parent_agent_id.as_deref(), Some("sess-parent"));

    let permission = hook_lifecycle(
        &CodexAdapter,
        "PermissionRequest",
        &json!({
            "session_id": "sess-parent",
            "agent_id": "child-thread-1",
            "agent_type": "review",
            "tool_name": "shell",
        }),
    );
    assert_eq!(permission.agent_id.as_deref(), Some("child-thread-1"));
    assert_eq!(
        permission.signal,
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Permission,
            ask_id: None,
            detail: None,
            native_key: None,
            granted_mode: None,
            permission_tool: Some(crate::agent_activity::ToolUse {
                name: "shell".to_owned(),
                target: None,
            }),
            plan_excerpt: None,
        }
    );
    assert_eq!(permission.task.as_deref(), Some("review"));
    assert_eq!(permission.parent_agent_id.as_deref(), Some("sess-parent"));

    let question = hook_lifecycle(
        &CodexAdapter,
        "PreToolUse",
        &json!({
            "session_id": "sess-parent",
            "agent_id": "child-thread-1",
            "agent_type": "review",
            "tool_name": "request_user_input",
        }),
    );
    assert_eq!(question.agent_id.as_deref(), Some("child-thread-1"));
    assert_eq!(
        question.signal,
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Question,
            ask_id: None,
            detail: None,
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        }
    );
    assert_eq!(question.task.as_deref(), Some("review"));
    assert_eq!(question.parent_agent_id.as_deref(), Some("sess-parent"));

    for (event, payload) in [
        (
            "UserPromptSubmit",
            json!({
                "session_id": "sess-parent",
                "agent_id": "child-thread-1",
                "agent_type": "review",
                "prompt": "continue",
            }),
        ),
        (
            "PostToolUse",
            json!({
                "session_id": "sess-parent",
                "agent_id": "child-thread-1",
                "agent_type": "review",
                "tool_name": "shell",
            }),
        ),
        (
            "PreToolUse",
            json!({
                "session_id": "sess-parent",
                "agent_id": "child-thread-1",
                "agent_type": "review",
                "tool_name": "shell",
            }),
        ),
        (
            "PreCompact",
            json!({
                "session_id": "sess-parent",
                "agent_id": "child-thread-1",
                "agent_type": "review",
                "trigger": "auto",
            }),
        ),
        (
            "PostCompact",
            json!({
                "session_id": "sess-parent",
                "agent_id": "child-thread-1",
                "agent_type": "review",
                "trigger": "auto",
            }),
        ),
    ] {
        let child = hook_observation(&CodexAdapter, event, &payload)
            .unwrap_or_else(|| panic!("{event} should update the child"));
        assert_eq!(child.agent_id.as_deref(), Some("child-thread-1"), "{event}");
        assert_eq!(
            child.parent_agent_id.as_deref(),
            Some("sess-parent"),
            "{event}"
        );
        assert_eq!(child.task.as_deref(), Some("review"), "{event}");
    }

    let root = hook_lifecycle(
        &CodexAdapter,
        "PostToolUse",
        &json!({ "session_id": "sess-parent", "tool_name": "shell" }),
    );
    assert_eq!(root.agent_id.as_deref(), Some("sess-parent"));
    assert_eq!(root.parent_agent_id, None);
}

#[test]
fn v2_child_rollout_enriches_every_hook_without_parent_transcript_leakage() {
    let dir = tempfile::tempdir().unwrap();
    let day_dir = dir.path().join("2026").join("06").join("26");
    std::fs::create_dir_all(&day_dir).unwrap();
    let parent_path = day_dir.join("rollout-parent.jsonl");
    std::fs::write(
        &parent_path,
        concat!(
            r#"{"type":"session_meta","payload":{"id":"sess-parent","thread_source":"user"}}"#,
            "\n",
            r#"{"type":"turn_context","payload":{"model":"parent-model","effort":"low"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":999,"cached_input_tokens":0,"output_tokens":1,"total_tokens":1000},"model_context_window":2000}}}"#,
            "\n",
        ),
    )
    .unwrap();
    let child_path = day_dir.join("rollout-2026-06-26T00-00-01-child-thread-1.jsonl");
    std::fs::write(
        &child_path,
        concat!(
            r#"{"timestamp":"2026-06-26T00:00:00Z","type":"session_meta","payload":{"id":"child-thread-1","thread_source":"subagent","parent_thread_id":"nested-parent","agent_nickname":"Atlas","agent_path":"//root//research/explore_hooks/","agent_role":"explorer","multi_agent_version":"v2","source":{"subagent":{"thread_spawn":{"parent_thread_id":"nested-parent","depth":2}}}}}"#,
            "\n",
            r#"{"type":"turn_context","payload":{"model":"child-model","effort":"xhigh"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":300,"cached_input_tokens":200,"cache_write_input_tokens":50,"output_tokens":21,"total_tokens":321},"total_token_usage":{"input_tokens":9999,"output_tokens":9999},"model_context_window":1000}}}"#,
            "\n",
            r#"{"timestamp":"2026-06-26T00:00:05Z","type":"event_msg","payload":{"type":"stream_error","message":"child failed"}}"#,
            "\n",
        ),
    )
    .unwrap();

    let start = with_codex_sessions_root(dir.path(), || {
        hook_lifecycle(
            &CodexAdapter,
            "SubagentStart",
            &json!({
                "session_id": "sess-parent",
                "agent_id": "child-thread-1",
                "agent_type": "default",
                "transcript_path": parent_path,
            }),
        )
    });
    assert_eq!(start.parent_agent_id.as_deref(), Some("sess-parent"));
    assert_eq!(start.agent_name.as_deref(), Some("Atlas"));
    assert_eq!(start.task.as_deref(), Some("research/explore_hooks"));
    assert_eq!(start.launch.role.as_deref(), Some("explorer"));
    assert_eq!(start.launch.model.as_deref(), Some("child-model"));
    assert_eq!(start.launch.effort.as_deref(), Some("xhigh"));
    let start_reading = start.usage.reading().expect("child reading");
    let start_call = start_reading.call().expect("child call split");
    assert_eq!(start_reading.occupancy_tokens(), Some(300));
    assert_eq!(start.usage.context_window, Some(1000));
    assert_eq!(start_call.cache_read(), 200);
    assert_eq!(start_call.cache_write(), 50);
    assert_eq!(start_call.fresh_input(), 50);
    assert_eq!(start_call.output(), 21);
    assert_eq!(start.transcript_path.as_deref(), child_path.to_str());

    let stop = hook_lifecycle(
        &CodexAdapter,
        "SubagentStop",
        &json!({
            "session_id": "sess-parent",
            "agent_id": "child-thread-1",
            "agent_type": "default",
            "transcript_path": parent_path,
            "agent_transcript_path": child_path,
        }),
    );
    assert_eq!(
        stop.signal,
        LifecycleSignal::SubagentStopped { errored: true }
    );
    assert_eq!(
        stop.subagent_outcome,
        Some(crate::agents::SubagentOutcome::Failed)
    );
    assert_eq!(stop.launch.model.as_deref(), Some("child-model"));
    assert_ne!(stop.launch.model.as_deref(), Some("parent-model"));
    assert_eq!(
        stop.usage
            .reading()
            .and_then(crate::agents::context::reading::ContextReading::occupancy_tokens),
        Some(300)
    );
}

#[test]
fn child_header_fields_fall_back_one_by_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-2026-06-26T00-00-01-c.jsonl");
    let start = |header: &str, payload: Value| {
        std::fs::write(&path, format!("{header}\n")).unwrap();
        let mut payload = payload;
        payload["agent_transcript_path"] = json!(path);
        let observation = with_codex_sessions_root(dir.path(), || {
            hook_lifecycle(&CodexAdapter, "SubagentStart", &payload)
        });
        (
            observation.agent_name,
            observation.task,
            observation.launch.role,
        )
    };
    let partial = r#"{"type":"session_meta","payload":{"id":"c","thread_source":"subagent","agent_nickname":"Atlas"}}"#;
    let review = || Some("review".to_owned());
    assert_eq!(
        start(
            partial,
            json!({"session_id":"p","agent_id":"c","agent_type":"review"})
        ),
        (Some("Atlas".to_owned()), review(), review())
    );
    assert_eq!(
        start(partial, json!({"session_id":"p","agent_id":"c"})),
        (Some("Atlas".to_owned()), None, None)
    );
    assert_eq!(
        start(
            r#"{"type":"session_meta","payload":{"id":"c","thread_source":"user","agent_nickname":"Ignored"}}"#,
            json!({"session_id":"p","agent_id":"c","agent_type":"review"})
        ),
        (review(), review(), review())
    );
}

#[test]
fn child_question_reply_keeps_name_and_role_without_a_task() {
    let dir = tempfile::tempdir().unwrap();
    let submit = |prompt: &str| {
        with_codex_sessions_root(dir.path(), || {
            hook_lifecycle(
                &CodexAdapter,
                "UserPromptSubmit",
                &json!({"session_id":"p","agent_id":"c","agent_type":"review","prompt":prompt}),
            )
        })
    };
    let reply = submit("<send_user_message_question_reply>[]</send_user_message_question_reply>");
    assert_eq!(reply.agent_name.as_deref(), Some("review"));
    assert_eq!(reply.launch.role.as_deref(), Some("review"));
    assert_eq!(reply.task, None);
    assert!(reply.prompt.is_none());
    assert_eq!(reply.ask_queue.map(|edit| edit.clear_all), Some(false));
    let ordinary = submit("continue");
    assert_eq!(ordinary.task.as_deref(), Some("review"));
    assert_eq!(ordinary.prompt.as_deref(), Some("continue"));
    assert_eq!(ordinary.ask_queue.map(|edit| edit.clear_all), Some(true));
}

#[test]
fn root_identity_events_stamp_codex_session_origin() {
    let dir = tempfile::tempdir().unwrap();
    let day_dir = dir.path().join("2026").join("06").join("26");
    std::fs::create_dir_all(&day_dir).unwrap();
    let write_rollout = |session_id: &str, head: &str| {
        std::fs::write(
            day_dir.join(format!("rollout-2026-06-26T00-00-00-{session_id}.jsonl")),
            format!("{head}\n"),
        )
        .unwrap();
    };
    write_rollout(
        "fresh",
        r#"{"type":"session_meta","payload":{"id":"fresh"}}"#,
    );
    write_rollout(
        "fork",
        r#"{"type":"session_meta","payload":{"id":"fork","forked_from_id":"fresh"}}"#,
    );

    with_codex_sessions_root(dir.path(), || {
        let registered = hook_lifecycle(
            &CodexAdapter,
            "SessionStart",
            &json!({"session_id":"fresh","source":"startup"}),
        );
        assert_eq!(registered.origin, Some(SessionOrigin::Fresh));

        let unflushed = dir.path().join("unflushed.jsonl");
        for (case, source, path, origin) in [
            ("side", "fork", None, Some(SessionOrigin::SideConversation)),
            ("fork", "fork", None, Some(SessionOrigin::Forked)),
            ("ephemeral-root", "startup", None, None),
            (
                "unflushed-fork",
                "fork",
                Some(unflushed.to_str().unwrap()),
                None,
            ),
        ] {
            let start = hook_lifecycle(
                &CodexAdapter,
                "SessionStart",
                &json!({"session_id":case,"source":source,"transcript_path":path}),
            );
            assert_eq!(start.origin, origin, "{case}");
            assert_eq!(start.signal, LifecycleSignal::Registered, "{case}");
            assert_eq!(start.transcript_path.is_some(), case == "fork");
        }

        let turn_started = hook_lifecycle(
            &CodexAdapter,
            "UserPromptSubmit",
            &json!({"session_id":"fork","prompt":"continue"}),
        );
        assert_eq!(turn_started.origin, Some(SessionOrigin::Forked));

        let stop = hook_lifecycle(&CodexAdapter, "Stop", &json!({"session_id":"fresh"}));
        assert_eq!(stop.origin, None);
    });
}

#[test]
fn compact_session_start_stamps_the_named_predecessor() {
    let dir = tempfile::tempdir().unwrap();
    let day_dir = dir.path().join("2026").join("06").join("26");
    std::fs::create_dir_all(&day_dir).unwrap();
    std::fs::write(
        day_dir.join("rollout-2026-06-26T00-00-00-successor.jsonl"),
        r#"{"type":"session_meta","payload":{"id":"successor","forked_from_id":"predecessor"}}"#,
    )
    .unwrap();

    with_codex_sessions_root(dir.path(), || {
        let compact = hook_lifecycle(
            &CodexAdapter,
            "SessionStart",
            &json!({"session_id":"successor","source":"compact"}),
        );
        assert_eq!(compact.origin, Some(SessionOrigin::Forked));
        assert_eq!(compact.compacted_from.as_deref(), Some("predecessor"));

        for source in ["startup", "resume", "clear"] {
            let other = hook_lifecycle(
                &CodexAdapter,
                "SessionStart",
                &json!({"session_id":"successor","source":source}),
            );
            assert_eq!(other.compacted_from, None, "{source}");
        }

        let missing = hook_lifecycle(
            &CodexAdapter,
            "SessionStart",
            &json!({"session_id":"missing","source":"compact"}),
        );
        assert_eq!(missing.origin, None);
        assert_eq!(missing.compacted_from, None);
    });
}

#[test]
fn root_lifecycle_effort_falls_back_to_rollout_turn_context() {
    let dir = tempfile::tempdir().unwrap();
    let day_dir = dir.path().join("2026").join("06").join("26");
    std::fs::create_dir_all(&day_dir).unwrap();
    std::fs::write(
        day_dir.join("rollout-2026-06-26T00-00-00-sess-live.jsonl"),
        "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5\",\"effort\":\"xhigh\"}}\n",
    )
    .unwrap();

    let turn_started = with_codex_sessions_root(dir.path(), || {
        hook_lifecycle(
            &CodexAdapter,
            "UserPromptSubmit",
            &json!({"session_id":"sess-live","prompt":"continue"}),
        )
    });

    assert_eq!(turn_started.launch.model.as_deref(), Some("gpt-5"));
    assert_eq!(turn_started.launch.effort.as_deref(), Some("xhigh"));
}

#[test]
fn codex_0_177_1_hook_reads_configuration_update_effort_and_tracks_changes() {
    use std::io::Write as _;

    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("rollout-2026-12-11T15-44-09-sess-effort.jsonl");
    let token_count = r#"{"timestamp":"2026-12-11T15:44:11.000Z","ordinal":14,"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1200,"cached_input_tokens":0,"output_tokens":40,"total_tokens":1240},"model_context_window":475000}}}"#;
    let append = |lines: &[&str]| {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
    };
    let stop_effort = || {
        hook_lifecycle(
            &CodexAdapter,
            "Stop",
            &json!({
                "session_id": "sess-effort",
                "turn_id": "turn-1",
                "transcript_path": path,
                "model": "gpt-6.2-sol",
                "stop_hook_active": false,
                "last_assistant_message": "ok",
            }),
        )
        .launch
        .effort
    };

    append(&[
        r#"{"timestamp":"2026-12-11T15:44:09.427Z","ordinal":0,"type":"session_meta","payload":{"id":"sess-effort","cwd":"/workspace/sample","history_mode":"paginated"}}"#,
        r#"{"timestamp":"2026-12-11T15:44:10.184Z","ordinal":9,"type":"turn_context","payload":{"model":"gpt-6.2-sol"}}"#,
        r#"{"timestamp":"2026-12-11T15:44:10.447Z","ordinal":13,"type":"response_item","payload":{"type":"configuration_update","reasoning":{"effort":"low"}},"metadata":{"harness_authored_configuration":true}}"#,
        token_count,
    ]);
    let turn1_default = stop_effort();

    append(&[
        r#"{"timestamp":"2026-12-11T15:44:12.000Z","ordinal":15,"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1","last_agent_message":"ok"}}"#,
        r#"{"timestamp":"2026-12-11T15:44:20.184Z","ordinal":16,"type":"turn_context","payload":{"model":"gpt-6.2-sol"}}"#,
        token_count,
    ]);
    let turn2_carried = stop_effort();

    append(&[
        r#"{"timestamp":"2026-12-11T15:44:22.000Z","ordinal":18,"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-2","last_agent_message":"ok"}}"#,
        r#"{"timestamp":"2026-12-11T15:44:30.184Z","ordinal":19,"type":"turn_context","payload":{"model":"gpt-6.2-sol"}}"#,
        r#"{"timestamp":"2026-12-11T15:44:30.447Z","ordinal":20,"type":"response_item","payload":{"type":"configuration_update","reasoning":{"effort":"high"}},"metadata":{"harness_authored_configuration":true}}"#,
        token_count,
    ]);
    let turn3_changed = stop_effort();

    append(&[
        r#"{"timestamp":"2026-12-11T15:44:32.000Z","ordinal":22,"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-3","last_agent_message":"ok"}}"#,
        r#"{"timestamp":"2026-12-11T15:44:40.184Z","ordinal":23,"type":"turn_context","payload":{"model":"gpt-6.2-sol","effort":"xhigh"}}"#,
        token_count,
    ]);
    let turn4_turn_context_wins = stop_effort();

    append(&[
        r#"{"timestamp":"2026-12-11T15:44:42.000Z","ordinal":25,"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-4","last_agent_message":"ok"}}"#,
        r#"{"timestamp":"2026-12-11T15:44:50.184Z","ordinal":26,"type":"turn_context","payload":{"model":"gpt-6.2-sol"}}"#,
        r#"{"timestamp":"2026-12-11T15:44:50.447Z","ordinal":27,"type":"response_item","payload":{"type":"configuration_update","reasoning":{"effort":"low"}},"metadata":{"harness_authored_configuration":true}}"#,
        token_count,
    ]);
    let turn5_config_update_wins = stop_effort();

    assert_eq!(
        [
            ("turn1_default", turn1_default.as_deref()),
            ("turn2_carried", turn2_carried.as_deref()),
            ("turn3_changed", turn3_changed.as_deref()),
            (
                "turn4_turn_context_wins",
                turn4_turn_context_wins.as_deref()
            ),
            (
                "turn5_config_update_wins",
                turn5_config_update_wins.as_deref(),
            ),
        ],
        [
            ("turn1_default", Some("low")),
            ("turn2_carried", Some("low")),
            ("turn3_changed", Some("high")),
            ("turn4_turn_context_wins", Some("xhigh")),
            ("turn5_config_update_wins", Some("low")),
        ]
    );
}

#[test]
fn subagent_lifecycle_effort_falls_back_to_codex_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"
model_reasoning_effort = "xhigh"
"#,
    )
    .unwrap();

    let start = with_codex_config_path(&path, || {
        hook_lifecycle(
            &CodexAdapter,
            "SubagentStart",
            &json!({
                "session_id": "sess-parent",
                "agent_id": "child-thread-1",
                "agent_type": "review",
            }),
        )
    });

    assert_eq!(start.parent_agent_id.as_deref(), Some("sess-parent"));
    assert_eq!(start.launch.effort.as_deref(), Some("xhigh"));
}

#[test]
fn expiry_predicates_match_observed_root_signals() {
    for (event, payload) in [
        ("SessionStart", json!({ "session_id": "sess-1" })),
        (
            "SessionStart",
            json!({ "session_id": "sess-1", "source": "compact" }),
        ),
        ("UserPromptSubmit", json!({ "session_id": "sess-1" })),
        ("Stop", json!({ "session_id": "sess-1" })),
        (
            "PostToolUse",
            json!({ "session_id": "sess-1", "tool_name": "shell" }),
        ),
        ("PreToolUse", json!({ "session_id": "sess-1" })),
        ("PreCompact", json!({ "session_id": "sess-1" })),
        ("PostCompact", json!({ "session_id": "sess-1" })),
    ] {
        let decoded = hook_output(&CodexAdapter, event, &payload);
        let obs = decoded
            .lifecycle()
            .cloned()
            .unwrap_or_else(|| panic!("{event} should be observed"));
        assert_eq!(
            decoded.ends_session(),
            matches!(obs.signal, LifecycleSignal::Ended),
            "{event} session-end predicate"
        );
    }
}

#[test]
fn codex_context_refreshes_are_bounded_to_turn_and_progress_events() {
    let workspace_id =
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/workspace"));
    let ctx = crate::agents::LifecycleRefreshCtx {
        agent_id: "sess-1",
        workspace_id: &workspace_id,
        model_hint: Some("gpt-5"),
        server_url: None,
    };
    let spawn = CodexAdapter
        .context_refresh_spawn(crate::agents::RefreshTrigger::Hook("Stop"), &ctx)
        .expect("Stop refreshes");
    let request: crate::agents::LifecycleRefreshRequest =
        serde_json::from_str(&spawn.args[3]).expect("decode refresh request");
    assert_eq!(request.kind.as_str(), "codex");
    assert_eq!(request.session_id, "sess-1");
    assert_eq!(request.workspace_id, workspace_id);
    assert_eq!(request.model.as_deref(), Some("gpt-5"));
    assert_eq!(request.server_url, None);
    let tick_spawn = CodexAdapter
        .context_refresh_spawn(crate::agents::RefreshTrigger::Tick, &ctx)
        .expect("producer tick refreshes");
    assert_eq!(tick_spawn.args, spawn.args);
    let bare = crate::agents::LifecycleRefreshCtx {
        model_hint: None,
        ..ctx
    };
    assert!(
        !CodexAdapter
            .context_refresh_spawn(crate::agents::RefreshTrigger::Hook("SessionStart"), &bare)
            .unwrap()
            .args[3]
            .contains("gpt-5")
    );
    for event in ["PreToolUse", "PostToolUse", "SubagentStop", "Notification"] {
        assert!(
            CodexAdapter
                .context_refresh_spawn(crate::agents::RefreshTrigger::Hook(event), &ctx)
                .is_none(),
            "{event}"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-session.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5\"}}\n\
             {\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\
             \"last_token_usage\":{\"input_tokens\":500,\"cached_input_tokens\":300,\
             \"output_tokens\":20,\"total_tokens\":520},\
             \"model_context_window\":1000}}}\n",
    )
    .unwrap();
    let path = path.to_string_lossy().into_owned();
    let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
    let ctx = crate::agents::LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &std::collections::BTreeMap::new(),
        agent_id: "sess-1",
        model_hint: Some("gpt-5"),
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: Some(&path),
        prior_transcript_stat: None,
        prior_spend_fold: None,
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: &pricing_cache_path,
    };
    let refresh = CodexAdapter
        .local_context_refresh(crate::agents::RefreshTrigger::Hook("PostToolUse"), &ctx)
        .expect("PostToolUse reads local transcript context");
    // The refresh carries the window and current-usage breakdown; the gauge
    // derives the percentage (500 of 1000 = 50%) downstream rather than baking
    // it into the sidecar.
    assert_eq!(
        refresh
            .context
            .tokens
            .as_value()
            .and_then(|tokens| tokens.context_window_size),
        Some(1000)
    );
    assert!(
        CodexAdapter
            .local_context_refresh(crate::agents::RefreshTrigger::Hook("PreToolUse"), &ctx)
            .is_none()
    );
    assert!(
        CodexAdapter
            .local_context_refresh(
                crate::agents::RefreshTrigger::Hook("PermissionRequest"),
                &ctx
            )
            .is_none()
    );
}

#[test]
fn generated_session_title_reaches_activity_description_on_post_tool_refresh() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("session_index.jsonl"),
        "{\"id\":\"sess-1\",\"thread_name\":\"Draft a migration plan\"}\n\
         {malformed}\n\
         {\"id\":\"foreign\",\"thread_name\":\"Ignore this title\"}\n\
         {\"id\":\"sess-1\",\"thread_name\":\"Plan database migration\"}\n",
    )
    .unwrap();
    let transcript_path = dir.path().join("rollout-session.jsonl");
    std::fs::write(
        &transcript_path,
        "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5\"}}\n",
    )
    .unwrap();
    let transcript_path = transcript_path.to_string_lossy().into_owned();
    let transcript_stat =
        crate::agents::TranscriptStat::from_path(std::path::Path::new(&transcript_path)).unwrap();
    let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
    let ctx = crate::agents::LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &std::collections::BTreeMap::new(),
        agent_id: "sess-1",
        model_hint: Some("gpt-5"),
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: Some(&transcript_path),
        prior_transcript_stat: Some(&transcript_stat),
        prior_spend_fold: None,
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: &pricing_cache_path,
    };

    let refresh = refresh_local_context_under(&ctx, Some(dir.path())).unwrap();
    assert_eq!(
        refresh.transcript_path.as_deref(),
        Some(transcript_path.as_str())
    );
    assert_eq!(refresh.transcript_stat, Some(transcript_stat));
    let mut context =
        crate::agents::AgentContext::new("codex", jiff::Timestamp::from_second(1_000).unwrap());
    context.session_preview = Some("Draft a migration plan".to_owned());
    refresh.context.apply(&mut context, CodexAdapter.spec());

    assert_eq!(
        crate::agents::state::select_activity_description(
            Some(&context),
            None,
            None,
            Some("Draft a migration plan"),
            Some("latest prompt"),
        ),
        Some("Plan database migration")
    );

    let unchanged_ctx = crate::agents::LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &std::collections::BTreeMap::new(),
        prior_session_name: Some("Plan database migration"),
        prior_model_display_name: None,
        prior_model_context_limits_key: refresh.model_context_limits_key.as_ref(),
        ..ctx
    };
    assert!(refresh_local_context_under(&unchanged_ctx, Some(dir.path())).is_none());
}

fn codex_post_tool_use(tool_name: &str, tool_input: Value, tool_response: Option<Value>) -> Value {
    let mut payload = json!({
        "session_id": "sess-1",
        "turn_id": "turn-1",
        "transcript_path": "/nonexistent/rollout.jsonl",
        "cwd": "/repo",
        "hook_event_name": "PostToolUse",
        "model": "gpt-5.5",
        "permission_mode": "default",
        "tool_name": tool_name,
        "tool_use_id": "call_1",
        "tool_input": tool_input,
    });
    if let Some(response) = tool_response {
        payload["tool_response"] = response;
    }
    payload
}

/// Synthetic values in the key shapes Codex sends: both question tools (the
/// blocking one with a plain answer and with a user note), a large shell and
/// patch output, an MCP content array, and a response that is absent and one
/// that is null.
fn codex_guard_payloads() -> Vec<Value> {
    let body = "fn main() {}\n".repeat(2_000);
    let questions = json!({"questions": [{"id": "path", "header": "Migration", "question": "Pick a path?", "options": [{"label": "Blue", "description": "Safer"}]}]});
    let shell =
        |response| codex_post_tool_use("Bash", json!({"command": "cat src/main.rs"}), response);
    vec![
        codex_post_tool_use(
            "request_user_input",
            questions.clone(),
            Some(json!("{\"answers\":{\"path\":{\"answers\":[\"Blue\"]}}}")),
        ),
        codex_post_tool_use(
            "request_user_input",
            questions,
            Some(json!(
                "{\"answers\":{\"path\":{\"answers\":[\"Blue\",\"user_note: gradual\"]}}}"
            )),
        ),
        codex_post_tool_use(
            "request_user_input_async",
            json!({"questions": [{"title": "Which branch?", "options": ["main", "dev"]}]}),
            Some(json!("{\"accepted\":true}")),
        ),
        shell(Some(json!(body))),
        codex_post_tool_use(
            "apply_patch",
            json!({"command": format!("*** Begin Patch\n*** Update File: src/main.rs\n{body}*** End Patch")}),
            Some(json!(
                "Success. Updated the following files:\nM src/main.rs"
            )),
        ),
        codex_post_tool_use(
            "mcp__rimz__lsp",
            json!({"op": "refs"}),
            Some(json!([{"type": "text", "text": body}])),
        ),
        shell(None),
        shell(Some(Value::Null)),
    ]
}

#[test]
fn queued_post_tool_use_reads_as_the_received_one() {
    for payload in codex_guard_payloads() {
        crate::agents::testkit::assert_queued_post_tool_use_reads_alike(&CodexAdapter, &payload);
    }
}

#[test]
fn queued_post_tool_use_reads_alike_under_readers_without_the_keep_rule() {
    let reads = |payload: &Value| {
        let post: super::super::payloads::CodexPostToolUse =
            crate::agents::payload::decode_or_default(payload);
        let answers = match (
            post.tool_name.as_deref(),
            post.tool_input.as_ref(),
            post.tool_response.as_ref(),
        ) {
            (Some(name), Some(input), Some(response)) => {
                super::super::ask::answer_detail(name, input, response)
            }
            _ => None,
        };
        (answers, super::super::ask::queued_questions(&post))
    };
    for payload in codex_guard_payloads() {
        let queued = CodexAdapter
            .queued_hook_payload("PostToolUse", &payload)
            .unwrap_or_else(|| payload.clone());
        assert_eq!(reads(&payload), reads(&queued), "{payload}");
    }
}

#[test]
fn queued_post_tool_use_keeps_only_the_tool_output_rimz_reads() {
    let payloads = codex_guard_payloads();
    let responses: Vec<_> = payloads
        .iter()
        .map(|payload| {
            let queued = CodexAdapter.queued_hook_payload("PostToolUse", payload)?;
            let without_response = |payload: &Value| {
                let mut payload = payload.clone();
                payload.as_object_mut().unwrap().remove("tool_response");
                payload
            };
            assert_eq!(without_response(&queued), without_response(payload));
            Some(queued["tool_response"].clone())
        })
        .collect();
    assert_eq!(
        responses,
        [
            None,
            None,
            None,
            Some(json!({})),
            Some(json!({})),
            Some(json!({})),
            None,
            None
        ]
    );
    let shell = &payloads[3];
    for (event, payload) in [
        ("PreToolUse", shell.clone()),
        ("Stop", shell.clone()),
        ("PostToolUse", json!("not an object")),
        ("PostToolUse", Value::Null),
        ("PostToolUse", {
            let mut nameless = shell.clone();
            nameless.as_object_mut().unwrap().remove("tool_name");
            nameless
        }),
    ] {
        assert_eq!(
            CodexAdapter.queued_hook_payload(event, &payload),
            None,
            "{event} {payload}"
        );
    }
}

#[test]
fn post_tool_use_decode_hands_readers_the_kept_tool_output() {
    let payloads = codex_guard_payloads();
    let CodexHook::PostToolUse(shell) = CodexHook::parse("PostToolUse", &payloads[3]) else {
        panic!("PostToolUse decodes as itself");
    };
    assert_eq!(shell.tool_response, Some(json!({})));
}

#[test]
fn launch_identity_and_decode_hook_read_passed_login_env() {
    let mut homes = crate::agents::testkit::AccountHomes::new("CODEX_HOME");
    homes.bind_path("RIMZ_CODEX_CONFIG", "config.toml");
    homes.write_pair(
        "config.toml",
        "model = \"gpt-ambient\"\nmodel_reasoning_effort = \"low\"\n",
        "model = \"gpt-named\"\nmodel_reasoning_effort = \"xhigh\"\n",
    );
    let named_root = homes.write_pair(
        "sessions/2026/06/26/rollout-2026-06-26T00-00-00-sess-1.jsonl",
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"sess-1\"}}\n",
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"sess-1\",\"forked_from_id\":\"prev-named\"}}\n",
    );
    let named_child = homes.write_pair(
        "sessions/2026/06/26/rollout-2026-06-26T00-00-01-child-1.jsonl",
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"child-1\",\"thread_source\":\"subagent\",\"parent_thread_id\":\"sess-1\",\"agent_nickname\":\"Ambient\"}}\n",
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"child-1\",\"thread_source\":\"subagent\",\"parent_thread_id\":\"sess-1\",\"agent_nickname\":\"Named\"}}\n",
    );

    assert_eq!(
        CodexAdapter
            .default_launch_model(&homes.named_env)
            .as_deref(),
        Some("gpt-named")
    );
    assert_eq!(
        CodexAdapter.configured_identity(&homes.named_env),
        (Some("gpt-named".to_owned()), Some("xhigh".to_owned()))
    );

    let root = CodexAdapter
        .decode_hook(
            "SessionStart",
            &json!({ "session_id": "sess-1", "source": "compact" }),
            &homes.named_env,
        )
        .unwrap();
    let root_obs = root.lifecycle().unwrap();
    assert_eq!(
        root_obs.transcript_path.as_deref(),
        Some(named_root.to_string_lossy().as_ref())
    );
    assert_eq!(root_obs.origin, Some(SessionOrigin::Forked));
    assert_eq!(root_obs.compacted_from.as_deref(), Some("prev-named"));

    let child = CodexAdapter
        .decode_hook(
            "SubagentStart",
            &json!({ "session_id": "sess-1", "agent_id": "child-1" }),
            &homes.named_env,
        )
        .unwrap();
    let child_obs = child.lifecycle().unwrap();
    assert_eq!(
        child_obs.transcript_path.as_deref(),
        Some(named_child.to_string_lossy().as_ref())
    );
    assert_eq!(child_obs.agent_name.as_deref(), Some("Named"));
    assert_eq!(child_obs.launch.model.as_deref(), Some("gpt-named"));
    assert_eq!(child_obs.launch.effort.as_deref(), Some("xhigh"));

    // A login env carrying only CODEX_HOME (no RIMZ_CODEX_CONFIG) resolves
    // config.toml and rollouts from that home, while bare ambient HOME stays
    // ignored in unit tests.
    let codex_home_only = BTreeMap::from([(
        "CODEX_HOME".to_owned(),
        homes.named_env["CODEX_HOME"].clone(),
    )]);
    assert_eq!(
        CodexAdapter
            .default_launch_model(&codex_home_only)
            .as_deref(),
        Some("gpt-named")
    );
    assert_eq!(
        CodexAdapter.configured_identity(&codex_home_only),
        (Some("gpt-named".to_owned()), Some("xhigh".to_owned()))
    );
    let child_only = CodexAdapter
        .decode_hook(
            "SubagentStart",
            &json!({ "session_id": "sess-1", "agent_id": "child-1" }),
            &codex_home_only,
        )
        .unwrap();
    let child_only_obs = child_only.lifecycle().unwrap();
    assert_eq!(child_only_obs.launch.model.as_deref(), Some("gpt-named"));
    assert_eq!(child_only_obs.launch.effort.as_deref(), Some("xhigh"));
    let nested = std::path::PathBuf::from(&homes.named_env["CODEX_HOME"]).join(".codex");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("config.toml"), "model = \"gpt-home-only\"\n").unwrap();
    let home_only = BTreeMap::from([("HOME".to_owned(), homes.named_env["CODEX_HOME"].clone())]);
    assert_eq!(CodexAdapter.default_launch_model(&home_only), None);
}

#[test]
fn side_conversation_start_predicate_filters_fork_payloads_without_io() {
    let claude = crate::agents::registry::definition_by_kind("claude").unwrap();
    for (event, payload, expected) in [
        (
            "SessionStart",
            json!({"session_id": "s", "source": "fork", "transcript_path": null}),
            true,
        ),
        (
            "SessionStart",
            json!({"session_id": "s", "source": "fork", "transcript_path": ""}),
            true,
        ),
        (
            "SessionStart",
            json!({"session_id": "s", "source": "fork"}),
            true,
        ),
        (
            "SessionStart",
            json!({"session_id": "s", "source": "fork", "transcript_path": "/tmp/rollout.jsonl"}),
            false,
        ),
        (
            "SessionStart",
            json!({"session_id": "s", "source": "startup", "transcript_path": null}),
            false,
        ),
        (
            "SessionStart",
            json!({"session_id": "s", "source": "resume", "transcript_path": null}),
            false,
        ),
        (
            "SessionStart",
            json!({"session_id": "s", "source": "clear", "transcript_path": null}),
            false,
        ),
        (
            "SessionStart",
            json!({"session_id": "s", "source": "compact", "transcript_path": null}),
            false,
        ),
        (
            "UserPromptSubmit",
            json!({"session_id": "s", "source": "fork", "transcript_path": null}),
            false,
        ),
    ] {
        assert_eq!(
            CodexAdapter.may_start_side_conversation(event, &payload),
            expected,
            "codex {event} {payload}"
        );
        assert!(
            !claude.may_start_side_conversation(event, &payload),
            "claude must always return false for {event} {payload}"
        );
    }
}

#[test]
fn pre_tool_use_emits_tool_start_and_excludes_asks_and_post_tool() {
    use crate::agent_activity::ToolUse;

    let pre = hook_output(
        &CodexAdapter,
        "PreToolUse",
        &json!({
            "session_id": "sess-1",
            "cwd": "/repo",
            "tool_name": "Bash",
            "tool_input": { "command": "cargo check" }
        }),
    );
    assert_eq!(
        pre.tool_start(),
        Some(&ToolUse {
            name: "Bash".to_owned(),
            target: Some("cargo check".to_owned()),
        })
    );
    assert_eq!(
        pre.lifecycle().map(|obs| &obs.signal),
        Some(&LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: None,
            turn_id: None,
        })
    );

    let ask = hook_output(
        &CodexAdapter,
        "PreToolUse",
        &json!({
            "session_id": "sess-1",
            "tool_name": "request_user_input",
            "tool_input": { "questions": [{ "question": "Continue?" }] }
        }),
    );
    assert_eq!(ask.tool_start(), None);

    let post = hook_output(
        &CodexAdapter,
        "PostToolUse",
        &json!({
            "session_id": "sess-1",
            "tool_name": "Bash"
        }),
    );
    assert_eq!(post.tool_start(), None);
}

#[test]
fn permission_request_emits_permission_tool_with_target_and_keeps_detail_none() {
    use crate::agent_activity::ToolUse;

    let mut decoded = hook_output(
        &CodexAdapter,
        "PermissionRequest",
        &json!({
            "session_id": "sess-1",
            "cwd": "/repo",
            "tool_name": "Bash",
            "tool_input": { "command": "echo ok" }
        }),
    );
    assert_eq!(
        decoded.permission_tool(),
        Some(&ToolUse {
            name: "Bash".to_owned(),
            target: Some("echo ok".to_owned()),
        })
    );
    assert_eq!(
        decoded.take_lifecycle().unwrap().signal,
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Permission,
            ask_id: None,
            detail: None,
            native_key: None,
            granted_mode: None,
            permission_tool: Some(ToolUse {
                name: "Bash".to_owned(),
                target: Some("echo ok".to_owned()),
            }),
            plan_excerpt: None,
        }
    );

    let question = hook_output(
        &CodexAdapter,
        "PreToolUse",
        &json!({
            "session_id": "sess-1",
            "tool_name": "request_user_input",
            "tool_input": { "questions": [{ "question": "Continue?" }] }
        }),
    );
    assert_eq!(question.permission_tool(), None);
}

#[test]
fn stop_plan_proposal_emits_full_plan_body_and_bounded_signal_excerpt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-long-plan.jsonl");
    let full_plan = format!("# Ship Plan\n\n{}", "Verify step ".repeat(25));
    let record = serde_json::json!({
        "timestamp": "2026-07-13T10:00:01Z",
        "type": "event_msg",
        "payload": {
            "type": "item_completed",
            "turn_id": "turn-plan",
            "item": { "type": "Plan", "text": full_plan }
        }
    });
    std::fs::write(&path, format!("{record}\n")).unwrap();
    let payload = json!({
        "session_id": "sess-plan",
        "turn_id": "turn-plan",
        "transcript_path": path,
        "last_assistant_message": "Codex says:"
    });

    let mut output = hook_output(&CodexAdapter, "Stop", &payload);
    assert_eq!(output.plan_body(), Some(full_plan.trim()));
    assert_eq!(
        output.questions()[0].question,
        format!("Requesting plan approval:\n\n{}", full_plan.trim())
    );
    match output.take_lifecycle().expect("lifecycle").signal {
        LifecycleSignal::AwaitingInput {
            kind: AskKind::PlanApproval,
            plan_excerpt,
            ..
        } => {
            let excerpt = plan_excerpt.expect("bounded plan excerpt");
            assert_eq!(excerpt.chars().count(), 160);
            assert!(excerpt.starts_with("# Ship Plan Verify step"));
            assert!(excerpt.ends_with('…'));
        }
        other => panic!("expected PlanApproval awaiting input, got {other:?}"),
    }
}

#[test]
fn subagent_stop_maps_child_rollout_terminal_outcomes() {
    use crate::agents::SubagentOutcome;

    let dir = tempfile::tempdir().unwrap();
    for (name, tail, expected_errored, expected_outcome) in [
        (
            "completed",
            r#"{"timestamp":"2026-06-26T00:00:05Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"done"}}"#,
            false,
            Some(SubagentOutcome::Succeeded),
        ),
        (
            "aborted",
            r#"{"timestamp":"2026-06-26T00:00:05Z","type":"event_msg","payload":{"type":"turn_aborted","turn_id":"t1"}}"#,
            false,
            Some(SubagentOutcome::Cancelled),
        ),
        (
            "errored",
            r#"{"timestamp":"2026-06-26T00:00:05Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","error":{"message":"boom"}}}"#,
            true,
            Some(SubagentOutcome::Failed),
        ),
        (
            "messageless",
            r#"{"timestamp":"2026-06-26T00:00:05Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":null}}"#,
            false,
            None,
        ),
    ] {
        let child_path = dir.path().join(format!("rollout-{name}.jsonl"));
        std::fs::write(
            &child_path,
            format!(
                r#"{{"timestamp":"2026-06-26T00:00:00Z","type":"session_meta","payload":{{"id":"child-{name}","thread_source":"subagent","parent_thread_id":"sess-parent","source":{{"subagent":{{"thread_spawn":{{"parent_thread_id":"sess-parent","depth":1}}}}}}}}}}{newline}{tail}{newline}"#,
                newline = '\n',
            ),
        )
        .unwrap();
        let stop = hook_lifecycle(
            &CodexAdapter,
            "SubagentStop",
            &json!({
                "session_id": "sess-parent",
                "agent_id": format!("child-{name}"),
                "agent_type": "review",
                "agent_transcript_path": child_path,
            }),
        );
        assert_eq!(
            stop.signal,
            LifecycleSignal::SubagentStopped {
                errored: expected_errored
            },
            "{name}"
        );
        assert_eq!(stop.subagent_outcome, expected_outcome, "{name}");
    }
}

#[test]
fn codex_0_177_1_stop_reads_same_turn_plan_before_task_complete_and_ignores_earlier_turns() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        (
            "upstream_order_before_task_complete",
            "turn-plan",
            concat!(
                r#"{"timestamp":"2026-12-11T12:00:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-plan","model_context_window":475000}}"#,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:00Z","type":"turn_context","payload":{"turn_id":"turn-plan","model":"gpt-6.2-sol","collaboration_mode":{"mode":"plan"}}}"#,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:01Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"UserMessage","id":"u1","content":[{"type":"text","text":"Plan the rollout."}]}}}"#,
                "\n",
                r##"{"timestamp":"2026-12-11T12:00:02Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","id":"turn-plan-plan","text":"# Plan\n\n1. Update reader.\n2. Verify replay."}}}"##,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:02Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"<proposed_plan>\n# Plan\n\n1. Update reader.\n2. Verify replay.\n</proposed_plan>"}]}}"#,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:03Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":120,"cached_input_tokens":20,"output_tokens":40,"total_tokens":160},"total_token_usage":{"input_tokens":120,"cached_input_tokens":20,"output_tokens":40,"total_tokens":160},"model_context_window":475000}}}"#,
                "\n",
            ),
            (
                true,
                Some("# Plan\n\n1. Update reader.\n2. Verify replay."),
                Some("# Plan 1. Update reader. 2. Verify replay."),
            ),
        ),
        (
            "raced_task_complete_already_on_disk",
            "turn-plan",
            concat!(
                r##"{"timestamp":"2026-12-11T12:00:02Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","id":"turn-plan-plan","text":"# Ship\n\nImplement it."}}}"##,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:03Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-plan","last_agent_message":"Ready to implement."}}"#,
                "\n",
            ),
            (
                true,
                Some("# Ship\n\nImplement it."),
                Some("# Ship Implement it."),
            ),
        ),
        (
            "earlier_turn_plan_ignored_on_later_turn_stop",
            "turn-2",
            concat!(
                r##"{"timestamp":"2026-12-11T12:00:02Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-1","item":{"type":"Plan","id":"turn-1-plan","text":"# Old Plan\n\nDo not raise."}}}"##,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:03Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1","last_agent_message":"Old plan."}}"#,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:10Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-2","model_context_window":475000}}"#,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:11Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"UserMessage","id":"u2","content":[{"type":"text","text":"Now run tests."}]}}}"#,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:12Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"AgentMessage","id":"a2","content":[{"type":"Text","text":"All tests passed."}]}}}"#,
                "\n",
            ),
            (false, None, None),
        ),
        (
            "earlier_turn_plan_at_tail_ignored_when_stop_names_new_turn",
            "turn-2",
            concat!(
                r##"{"timestamp":"2026-12-11T12:00:02Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-1","item":{"type":"Plan","id":"turn-1-plan","text":"# Old Plan\n\nStill at tail."}}}"##,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:03Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1","last_agent_message":"Old plan."}}"#,
                "\n",
            ),
            (false, None, None),
        ),
        (
            "plan_followed_by_mid_turn_steer_ignored",
            "turn-plan",
            concat!(
                r##"{"timestamp":"2026-12-11T12:00:02Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","id":"turn-plan-plan","text":"# Superseded Plan"}}}"##,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:03Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"UserMessage","id":"u2","content":[{"type":"text","text":"Skip the plan and answer directly."}]}}}"#,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:04Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"AgentMessage","id":"a2","content":[{"type":"Text","text":"Direct answer."}]}}}"#,
                "\n",
            ),
            (false, None, None),
        ),
        (
            "plan_followed_by_turn_aborted_ignored",
            "turn-plan",
            concat!(
                r##"{"timestamp":"2026-12-11T12:00:02Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","id":"turn-plan-plan","text":"# Dead Plan"}}}"##,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:03Z","type":"event_msg","payload":{"type":"turn_aborted","turn_id":"turn-plan","reason":"interrupted"}}"#,
                "\n",
            ),
            (false, None, None),
        ),
        (
            "plan_followed_by_errored_task_complete_ignored",
            "turn-plan",
            concat!(
                r##"{"timestamp":"2026-12-11T12:00:02Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","id":"turn-plan-plan","text":"# Dead Plan"}}}"##,
                "\n",
                r#"{"timestamp":"2026-12-11T12:00:03Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-plan","last_agent_message":null,"error":{"message":"You've hit your usage limit.","codex_error_info":"usage_limit_exceeded"}}}"#,
                "\n",
            ),
            (false, None, None),
        ),
    ];

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (name, turn_id, body, want) in cases {
        let path = dir.path().join(format!("rollout-{name}.jsonl"));
        std::fs::write(&path, body).unwrap();
        let mut output = hook_output(
            &CodexAdapter,
            "Stop",
            &json!({
                "session_id": format!("sess-{name}"),
                "turn_id": turn_id,
                "transcript_path": path,
                "last_assistant_message": "Codex says:"
            }),
        );
        let plan_body = output.plan_body().map(str::to_owned);
        let (is_plan_ask, plan_excerpt) = match output.take_lifecycle().unwrap().signal {
            LifecycleSignal::AwaitingInput {
                kind: AskKind::PlanApproval,
                plan_excerpt,
                ..
            } => (true, plan_excerpt),
            _ => (false, None),
        };
        actual.push((name, is_plan_ask, plan_body, plan_excerpt));
        expected.push((
            name,
            want.0,
            want.1.map(str::to_owned),
            want.2.map(str::to_owned),
        ));
    }
    assert_eq!(actual, expected);
}

#[test]
fn child_identity_per_event_distinguishes_child_from_root_through_decode_hook() {
    let shared_events = [
        ("UserPromptSubmit", json!({ "prompt": "continue" })),
        ("PreToolUse", json!({ "tool_name": "shell" })),
        ("PermissionRequest", json!({ "tool_name": "shell" })),
        ("PostToolUse", json!({ "tool_name": "shell" })),
        ("PreCompact", json!({ "trigger": "auto" })),
        ("PostCompact", json!({ "trigger": "auto" })),
    ];
    let subagent_only_events = [("SubagentStart", json!({})), ("SubagentStop", json!({}))];

    for (event, base) in shared_events.iter().chain(subagent_only_events.iter()) {
        let mut distinct = base.clone();
        let obj = distinct.as_object_mut().unwrap();
        obj.insert("session_id".into(), json!("sess-root"));
        obj.insert("agent_id".into(), json!("child-1"));
        obj.insert("agent_type".into(), json!("review"));
        let child = hook_observation(&CodexAdapter, event, &distinct)
            .unwrap_or_else(|| panic!("{event} with distinct agent_id must resolve to child"));
        assert_eq!(child.agent_id.as_deref(), Some("child-1"), "{event}");
        assert_eq!(
            child.parent_agent_id.as_deref(),
            Some("sess-root"),
            "{event}"
        );
    }

    for (event, base) in &shared_events {
        let mut same_id = base.clone();
        let obj = same_id.as_object_mut().unwrap();
        obj.insert("session_id".into(), json!("sess-root"));
        obj.insert("agent_id".into(), json!("sess-root"));
        obj.insert("agent_type".into(), json!("review"));
        let root = hook_observation(&CodexAdapter, event, &same_id)
            .unwrap_or_else(|| panic!("{event} with agent_id == session_id must resolve to root"));
        assert_eq!(root.agent_id.as_deref(), Some("sess-root"), "{event}");
        assert_eq!(root.parent_agent_id, None, "{event}");
    }

    for (event, base) in &subagent_only_events {
        let mut same_id = base.clone();
        let obj = same_id.as_object_mut().unwrap();
        obj.insert("session_id".into(), json!("sess-root"));
        obj.insert("agent_id".into(), json!("sess-root"));
        assert!(
            hook_observation(&CodexAdapter, event, &same_id).is_none(),
            "{event} with agent_id == session_id must be quarantined"
        );
    }
}
