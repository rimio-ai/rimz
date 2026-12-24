use super::*;

use std::collections::BTreeSet;

use crate::agents::lifecycle::{PriorTurnIds, TurnPhase, step};
use crate::agents::testkit::{hook_lifecycle, hook_observation, hook_output};
use crate::agents::{
    AgentErr, AgentHookClass, AgentStatus, HookInstallOptions, ManagedIntegration, TurnErrorClass,
};
use serde_json::json;

#[test]
fn deadline_context_reply_matches_native_post_tool_contract() {
    let (post, other) = crate::agents::testkit::deadline_context_replies("copilot", "postToolUse");
    insta::assert_json_snapshot!(post, @r#"
    {
      "additionalContext": "deadline context"
    }
    "#);
    insta::assert_json_snapshot!(other, @"null");
}

#[test]
fn wiring_paths_resolve_from_the_login_env() {
    let wired = |pairs: &[(&str, &str)]| {
        let env: BTreeMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        CopilotAdapter
            .managed_integration()
            .unwrap()
            .wiring_input_paths(CopilotAdapter.spec(), &env)
    };
    let paths = |hooks: &str, settings: &str| [hooks, settings].map(PathBuf::from).to_vec();
    assert_eq!(
        [
            wired(&[("HOME", "/login")]),
            wired(&[("HOME", "/login"), ("COPILOT_HOME", "/work")]),
            wired(&[
                ("COPILOT_HOME", "/work"),
                ("RIMZ_COPILOT_HOOKS", "/override/hooks.json"),
                ("RIMZ_COPILOT_SETTINGS", "/override/settings.json"),
            ]),
            wired(&[]),
        ],
        [
            paths(
                "/login/.copilot/hooks/rimz.json",
                "/login/.copilot/settings.json"
            ),
            paths("/work/hooks/rimz.json", "/work/settings.json"),
            paths("/override/hooks.json", "/override/settings.json"),
            Vec::new(),
        ]
    );
}

#[test]
fn version_parser_ignores_the_copilot_update_notice() {
    assert_eq!(
        CopilotAdapter
            .parse_version(
                "GitHub Copilot CLI 1.0.71.\nA newer version is available: 1.0.72\n",
                "",
            )
            .as_deref(),
        Some("1.0.71")
    );
    assert_eq!(
        CopilotAdapter.parse_version("A newer version is available: 1.0.72", ""),
        None
    );
    assert_eq!(
        CopilotAdapter.parse_version("Copilot CLI 1.0.71.", ""),
        None
    );
}

#[test]
fn account_usage_surface_is_declared_statically() {
    assert!(CopilotAdapter.spec().capabilities.direct_account_usage);
}

#[test]
fn classifies_native_asks_and_lifecycle_events() {
    let permission = hook_output(
        &CopilotAdapter,
        "permissionRequest",
        &json!({"sessionId":"s","toolName":"bash"}),
    );
    assert_eq!(permission.class(), AgentHookClass::AwaitingUser);
    assert_eq!(permission.ask_kind(), Some(AskKind::Permission));

    let question = hook_output(
        &CopilotAdapter,
        "preToolUse",
        &json!({"sessionId":"s","toolName":"ask_user"}),
    );
    assert_eq!(question.class(), AgentHookClass::AwaitingUser);
    assert_eq!(question.ask_kind(), Some(AskKind::Question));

    assert_eq!(
        hook_output(
            &CopilotAdapter,
            "preToolUse",
            &json!({"sessionId":"s","toolName":"bash"})
        )
        .class(),
        AgentHookClass::Lifecycle
    );
    assert_eq!(
        hook_observation(
            &CopilotAdapter,
            "permissionRequest",
            &json!({"sessionId":"s","toolName":"bash"})
        )
        .map(|observation| observation.signal),
        Some(LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Permission,
            ask_id: None,
            detail: Some("bash".to_owned()),
            native_key: None,
            granted_mode: None,
            permission_tool: Some(crate::agent_activity::ToolUse {
                name: "bash".to_owned(),
                target: None,
            }),
            plan_excerpt: None,
        })
    );
    assert_eq!(
        hook_observation(
            &CopilotAdapter,
            "preToolUse",
            &json!({"sessionId":"s","toolName":"ask_user"})
        )
        .map(|observation| observation.signal),
        Some(LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Question,
            ask_id: None,
            detail: None,
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        })
    );
    assert_eq!(
        hook_observation(
            &CopilotAdapter,
            "preToolUse",
            &json!({"sessionId":"s","toolName":"bash"})
        )
        .map(|observation| observation.signal),
        Some(LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: None,
            turn_id: None,
        })
    );

    let batched_question = json!({
        "sessionId":"s",
        "toolCalls":[
            {"name":"view","args":{"path":"a.rs"}},
            {"name":"ask_user","args":"{\"question\":\"Proceed?\"}"}
        ]
    });
    assert_eq!(
        hook_output(&CopilotAdapter, "preToolUse", &batched_question).ask_kind(),
        Some(AskKind::Question)
    );
    assert_eq!(
        hook_output(&CopilotAdapter, "preToolUse", &batched_question)
            .questions()
            .to_vec()[0]
            .question,
        "Proceed?"
    );
}

#[test]
fn lifecycle_signals_drive_the_shared_state_machine() {
    let registered = observation("sessionStart", json!({"sessionId":"s","cwd":"/tmp/work"}));
    assert_eq!(registered.signal, LifecycleSignal::Registered);
    assert_eq!(registered.worktree_path.as_deref(), Some("/tmp/work"));
    assert_eq!(registered.origin, None);
    let mut state = step(None, None, PriorTurnIds::default(), &registered.signal).next;

    let started = observation(
        "userPromptSubmitted",
        json!({"sessionId":"s","prompt":"  fix auth  "}),
    );
    assert_eq!(started.task.as_deref(), Some("fix auth"));
    state = step(Some(&state), None, PriorTurnIds::default(), &started.signal).next;
    assert_eq!(state.status, AgentStatus::Running);
    assert_eq!(state.phase, TurnPhase::Reasoning);

    let tool = observation("postToolUse", json!({"sessionId":"s","toolName":"edit"}));
    state = step(Some(&state), None, PriorTurnIds::default(), &tool.signal).next;
    assert_eq!(state.phase, TurnPhase::Acting);

    let compacting = observation("preCompact", json!({"sessionId":"s","trigger":"auto"}));
    state = step(
        Some(&state),
        None,
        PriorTurnIds::default(),
        &compacting.signal,
    )
    .next;
    assert!(state.compacting);
    state = step(
        Some(&state),
        None,
        PriorTurnIds::default(),
        &LifecycleSignal::TurnStarted { turn_id: None },
    )
    .next;
    assert!(
        !state.compacting,
        "the next lifecycle edge closes the bracket"
    );

    let stopped = observation("agentStop", json!({"sessionId":"s"}));
    state = step(Some(&state), None, PriorTurnIds::default(), &stopped.signal).next;
    assert_eq!(state.status, AgentStatus::Success);

    let ended = observation("sessionEnd", json!({"sessionId":"s"}));
    state = step(Some(&state), None, PriorTurnIds::default(), &ended.signal).next;
    assert_eq!(state.status, AgentStatus::Success);
}

#[test]
fn keyed_permission_waits_for_its_command_or_the_turn_end() {
    let ask = observation(
        "permissionRequest",
        json!({"sessionId":"s","toolName":"bash","toolInput":{"command":"cargo test"}}),
    );
    let LifecycleSignal::AwaitingInput {
        native_key: Some(key),
        ..
    } = &ask.signal
    else {
        panic!("keyed permission: {:?}", ask.signal);
    };
    let waiting = step(None, None, PriorTurnIds::default(), &ask.signal).next;
    let signals = [
        observation("preToolUse", json!({"sessionId":"s","toolName":"view"})).signal,
        observation(
            "postToolUse",
            json!({
                "sessionId": "s",
                "toolCalls": [
                    {"name":"bash","args":{"command":"cargo test"}},
                    {"name":"view"}
                ]
            }),
        )
        .signal,
        observation(
            "postToolUse",
            json!({"sessionId":"s","toolName":"bash","toolArgs":{"command":"cargo test"}}),
        )
        .signal,
        observation("agentStop", json!({"sessionId":"s"})).signal,
    ];
    let actual = signals.map(|signal| {
        let transition = step(Some(&waiting), Some(key), PriorTurnIds::default(), &signal);
        (transition.next.status, transition.waiting_cleared)
    });
    assert_eq!(
        actual,
        [
            (AgentStatus::Waiting, false),
            (AgentStatus::Waiting, false),
            (AgentStatus::Running, true),
            (AgentStatus::Success, true),
        ]
    );
}

#[test]
fn batched_ask_waits_and_post_tool_completion_clears_before_assistant_output() {
    let mut state = step(
        None,
        None,
        PriorTurnIds::default(),
        &LifecycleSignal::TurnStarted { turn_id: None },
    )
    .next;
    let ask = observation(
        "preToolUse",
        json!({"sessionId":"s","toolCalls":[{"name":"view"},{"name":"ask_user"}]}),
    );
    state = step(Some(&state), None, PriorTurnIds::default(), &ask.signal).next;
    assert_eq!(state.status, AgentStatus::Waiting);

    let answered = observation(
        "postToolUse",
        json!({"sessionId":"s","toolCalls":[{"name":"ask_user","args":{"answer":"yes"}}]}),
    );
    assert_eq!(
        answered.signal,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: None,
            turn_id: None,
        }
    );
    state = step(
        Some(&state),
        None,
        PriorTurnIds::default(),
        &answered.signal,
    )
    .next;
    assert_eq!(state.status, AgentStatus::Running);
}

#[test]
fn native_prompt_before_registration_keeps_the_turn_running() {
    let started = observation(
        "userPromptSubmitted",
        json!({"sessionId":"s","prompt":"start first"}),
    );
    let mut state = step(None, None, PriorTurnIds::default(), &started.signal).next;
    assert_eq!(state.status, AgentStatus::Running);

    let session_start = observation(
        "sessionStart",
        json!({"sessionId":"s","source":"startup","initialPrompt":"start first"}),
    );
    assert_eq!(
        session_start.signal,
        LifecycleSignal::TurnStarted { turn_id: None }
    );
    assert_eq!(session_start.origin, Some(SessionOrigin::Fresh));
    assert!(
        session_start.prompt.is_none(),
        "the duplicate signal carries no prompt"
    );
    state = step(
        Some(&state),
        None,
        PriorTurnIds::default(),
        &session_start.signal,
    )
    .next;
    assert_eq!(state.status, AgentStatus::Running);
    assert_eq!(state.phase, TurnPhase::Reasoning);

    state = step(
        Some(&state),
        None,
        PriorTurnIds::default(),
        &observation("agentStop", json!({"sessionId":"s"})).signal,
    )
    .next;
    assert_eq!(state.status, AgentStatus::Success);
}

#[test]
fn promptless_session_start_registers_idle() {
    for payload in [
        json!({"sessionId":"s","source":"startup"}),
        json!({"sessionId":"s","source":"startup","initialPrompt":"  "}),
    ] {
        let session_start = observation("sessionStart", payload);
        assert_eq!(session_start.signal, LifecycleSignal::Registered);
        let running = step(
            None,
            None,
            PriorTurnIds::default(),
            &LifecycleSignal::TurnStarted { turn_id: None },
        )
        .next;
        assert_eq!(
            step(
                Some(&running),
                None,
                PriorTurnIds::default(),
                &session_start.signal
            )
            .next
            .status,
            AgentStatus::Idle,
        );
    }
}

#[test]
fn agent_stop_accepts_a_matching_native_transcript_and_reads_final_text() {
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("session-1");
    std::fs::create_dir(&session_dir).unwrap();
    let path = session_dir.join("events.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"assistant.message\",\"timestamp\":\"2026-07-13T15:13:23Z\",\"data\":{\"content\":\"final text\"}}\n",
    )
    .unwrap();
    let payload = json!({
        "sessionId": "session-1",
        "transcriptPath": path,
    });
    let stopped = observation("agentStop", payload.clone());
    assert_eq!(
        stopped.transcript_path.as_deref(),
        path.to_str(),
        "validated native path replaces derivation"
    );
    assert_eq!(
        hook_output(&CopilotAdapter, "agentStop", &payload)
            .final_message()
            .map(str::to_owned)
            .as_deref(),
        Some("final text")
    );

    let mismatched = observation(
        "agentStop",
        json!({"sessionId":"other-session","transcriptPath":path}),
    );
    assert_ne!(mismatched.transcript_path.as_deref(), path.to_str());
}

#[test]
fn child_hook_without_a_transcript_does_not_publish_a_phantom_path() {
    let stopped = observation(
        "agentStop",
        json!({
            "sessionId":"toolu_child-with-no-session-state-rimz-test",
            "transcriptPath":""
        }),
    );

    assert_eq!(stopped.transcript_path, None);
}

#[test]
fn adapter_correlates_child_hook_ids_through_the_parent_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("parent-session");
    std::fs::create_dir(&session_dir).unwrap();
    let path = session_dir.join("events.jsonl");
    std::fs::write(&path, include_str!("tests/fixtures/subagents.jsonl")).unwrap();
    let child_id = AgentSessionId::from("toolu_alpha");
    let parent_id = AgentSessionId::from("parent-session");

    assert_eq!(
        CopilotAdapter.correlate_subagent(SubagentCorrelationInput {
            child_agent_id: &child_id,
            child_workspace: Some(dir.path()),
            parent_agent_id: &parent_id,
            parent_workspace: Some(dir.path()),
            login_env: &std::collections::BTreeMap::new(),
            parent_transcript_path: Some(&path),
        }),
        Some(SubagentCorrelation {
            agent_name: Some("researcher".to_owned()),
            role: None,
            task: Some("Inspect auth retry".to_owned()),
            prompt: Some("Trace the retry flow".to_owned()),
            model: Some("claude-haiku-4.5".to_owned()),
        })
    );
}

#[test]
fn session_start_marks_only_fresh_identity_sources() {
    for (source, expected) in [
        ("startup", Some(SessionOrigin::Fresh)),
        ("new", Some(SessionOrigin::Fresh)),
        ("resume", None),
    ] {
        let registered = observation(
            "sessionStart",
            json!({"sessionId":"s","cwd":"/tmp/work","source":source}),
        );
        assert_eq!(registered.origin, expected, "{source}");
    }
}

#[test]
fn tool_mapping_uses_camel_case_names() {
    for (tool, expected) in [
        ("edit", ToolEffect::Editing),
        ("bash", ToolEffect::Mutating),
        ("read", ToolEffect::Observed),
    ] {
        let signal = hook_observation(
            &CopilotAdapter,
            "postToolUseFailure",
            &json!({"sessionId":"s","toolName":tool,"error":"tool failed"}),
        )
        .map(|observation| observation.signal);
        assert_eq!(
            signal,
            Some(LifecycleSignal::ToolUsed {
                effect: expected,
                name: None,
                native_key: None,
                turn_id: None,
            }),
            "{tool}"
        );
    }

    let signal = hook_observation(
        &CopilotAdapter,
        "postToolUse",
        &json!({"sessionId":"s","toolCalls":[{"name":"bash","args":{"command":"ls"}},{"name":"view"},{"name":"edit"}]}),
    )
    .map(|observation| observation.signal);
    assert_eq!(
        signal,
        Some(LifecycleSignal::ToolUsed {
            effect: ToolEffect::Editing,
            name: None,
            native_key: None,
            turn_id: None,
        })
    );

    assert_eq!(
        hook_observation(
            &CopilotAdapter,
            "postToolUseFailure",
            &json!({"sessionId":"s"})
        )
        .map(|observation| observation.signal),
        Some(LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: None,
            turn_id: None,
        })
    );
}

#[test]
fn error_marker_only_accepts_non_recoverable_errors() {
    let marker = hook_output(
        &CopilotAdapter,
        "errorOccurred",
        &json!({
            "sessionId":"s",
            "timestamp":1700000000000i64,
            "recoverable":false,
            "errorContext":"model_call",
            "error":{"name":"Error","message":"network error"}
        }),
    )
    .turn_error()
    .cloned()
    .expect("marker");
    assert_eq!(marker.class, TurnErrorClass::PausedOverloaded);
    assert_eq!(marker.label.as_deref(), Some("network error"));
    assert_eq!(marker.at, Timestamp::from_second(1_700_000_000).unwrap());
    assert!(
        hook_output(
            &CopilotAdapter,
            "errorOccurred",
            &json!({"recoverable":true,"error":{"message":"retry"}})
        )
        .turn_error()
        .cloned()
        .is_none()
    );
    assert!(
        hook_output(
            &CopilotAdapter,
            "errorOccurred",
            &json!({"recoverable":false,"error":{}})
        )
        .turn_error()
        .cloned()
        .is_none()
    );
}

#[test]
fn ask_details_are_best_effort() {
    let questions = hook_output(
        &CopilotAdapter,
        "preToolUse",
        &json!({"toolName":"ask_user","toolArgs":"{\"question\":\"Which branch?\"}"}),
    )
    .questions()
    .to_vec();
    assert_eq!(questions[0].question, "Which branch?");
    assert_eq!(
        hook_output(
            &CopilotAdapter,
            "permissionRequest",
            &json!({"toolName":"powershell"})
        )
        .ask_detail()
        .map(str::to_owned),
        Some("powershell".to_owned())
    );
    assert!(
        hook_output(
            &CopilotAdapter,
            "preToolUse",
            &json!({"toolName":"ask_user","toolArgs":{}})
        )
        .questions()
        .to_vec()
        .is_empty()
    );
}

#[test]
fn neutral_output_is_empty_for_both_blocking_events() {
    let question = hook_output(&CopilotAdapter, "preToolUse", &Value::Null)
        .json_reply()
        .cloned();
    insta::assert_snapshot!(format!("{question:?}"), @"None");
    let permission = hook_output(&CopilotAdapter, "permissionRequest", &Value::Null)
        .json_reply()
        .cloned();
    insta::assert_snapshot!(format!("{permission:?}"), @"None");
    let notification = hook_output(
        &CopilotAdapter,
        "notification",
        &json!({"notification_type":"elicitation_dialog","message":"Please answer"}),
    )
    .json_reply()
    .cloned();
    insta::assert_snapshot!(format!("{notification:?}"), @"None");
}

#[test]
fn elicitation_notifications_raise_questions_only() {
    let payload = json!({"session_id":"s","notification_type":"elicitation_dialog","message":"Please answer"});
    let output = hook_output(&CopilotAdapter, "notification", &payload);
    assert_eq!(output.class(), AgentHookClass::AwaitingUser);
    assert_eq!(output.ask_kind(), Some(AskKind::Question));
    assert_eq!(output.ask_detail(), Some("Please answer"));
    assert_eq!(
        hook_observation(&CopilotAdapter, "notification", &payload)
            .unwrap()
            .signal,
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Question,
            ask_id: None,
            detail: Some("Please answer".to_owned()),
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        }
    );
    for notification in [
        "permission_prompt",
        "agent_idle",
        "agent_completed",
        "shell_completed",
        "unknown",
    ] {
        let payload = json!({"session_id":"s","notification_type":notification,"message":"Notice"});
        assert_eq!(
            hook_output(&CopilotAdapter, "notification", &payload).ask_kind(),
            None,
            "{notification}"
        );
        assert!(
            hook_observation(&CopilotAdapter, "notification", &payload).is_none(),
            "{notification}"
        );
    }
}

#[test]
fn malformed_payloads_degrade_without_inventing_lifecycle_data() {
    let malformed = hook_lifecycle(&CopilotAdapter, "userPromptSubmitted", &json!(null));
    assert!(malformed.agent_id.is_none());
    assert!(malformed.prompt.is_none());
    insta::assert_json_snapshot!(json!({
        "class": format!("{:?}", hook_output(&CopilotAdapter, "preToolUse", &json!(null)).class()),
        "observation": format!("{:?}", malformed.signal),
    }), @r###"
    {
      "class": "Lifecycle",
      "observation": "TurnStarted { turn_id: None }"
    }
    "###);
}

#[test]
fn room_env_uses_private_defaults_and_preserves_user_exporters() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = crate::disk::paths::RuntimePaths::under(
        crate::ids::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    assert_eq!(
        super::room_env_from(&runtime, None, None, None, None),
        std::collections::BTreeMap::from([
            (
                "COPILOT_OTEL_FILE_EXPORTER_PATH".to_owned(),
                runtime.copilot_otel_path().to_string_lossy().into_owned(),
            ),
            (
                "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT".to_owned(),
                "false".to_owned(),
            ),
        ])
    );
    assert_eq!(
        super::room_env_from(
            &runtime,
            Some(std::ffi::OsStr::new("/user/otel.jsonl")),
            None,
            None,
            Some(std::ffi::OsStr::new("true")),
        ),
        std::collections::BTreeMap::from([
            (
                "COPILOT_OTEL_FILE_EXPORTER_PATH".to_owned(),
                "/user/otel.jsonl".to_owned(),
            ),
            (
                "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT".to_owned(),
                "true".to_owned(),
            ),
        ])
    );
    assert_eq!(
        super::room_env_from(
            &runtime,
            None,
            Some(std::ffi::OsStr::new("http://otel")),
            None,
            None,
        ),
        std::collections::BTreeMap::from([(
            "OTEL_EXPORTER_OTLP_ENDPOINT".to_owned(),
            "http://otel".to_owned(),
        )])
    );
    assert_eq!(
        super::room_env_from(
            &runtime,
            None,
            None,
            Some(std::ffi::OsStr::new("otlp-http")),
            None,
        ),
        std::collections::BTreeMap::from([(
            "COPILOT_OTEL_EXPORTER_TYPE".to_owned(),
            "otlp-http".to_owned(),
        )])
    );
    assert_eq!(
        super::room_env_from(
            &runtime,
            None,
            Some(std::ffi::OsStr::new("http://unused")),
            Some(std::ffi::OsStr::new("file")),
            None,
        )
        .get("COPILOT_OTEL_FILE_EXPORTER_PATH"),
        Some(&runtime.copilot_otel_path().to_string_lossy().into_owned())
    );
}

#[test]
fn launch_resume_permissions_and_presets_are_pinned() {
    assert_eq!(
        CopilotAdapter.spec().launch.picker,
        Some(["copilot", "--resume"].as_slice())
    );
    assert_eq!(
        CopilotAdapter.launch_command(&["--banner".to_owned()], Some("review this")),
        Some(vec![
            "copilot".to_owned(),
            "--banner".to_owned(),
            "--interactive".to_owned(),
            "review this".to_owned()
        ])
    );
    assert_eq!(
        CopilotAdapter.launch_command(&[], None),
        Some(vec!["copilot".to_owned()])
    );
    assert_eq!(
        CopilotAdapter.launch_env(),
        vec![(
            "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT",
            "false"
        )]
    );
    assert_eq!(
        CopilotAdapter.resume_command("sess-1", Path::new("/tmp")),
        Some(vec![
            "copilot".to_owned(),
            "--resume".to_owned(),
            "sess-1".to_owned()
        ])
    );
    assert_eq!(CopilotAdapter.spec().launch.fork_command("sess-1"), None);
    assert_eq!(
        CopilotAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Ask),
        vec!["--mode", "interactive"]
    );
    assert_eq!(
        CopilotAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Plan),
        vec!["--plan"]
    );
    assert_eq!(
        CopilotAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Auto),
        vec!["--autopilot"]
    );
    assert_eq!(
        CopilotAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Yolo),
        vec!["--allow-all"]
    );
    let mut args = vec!["--mode".to_owned(), "interactive".to_owned()];
    CopilotAdapter
        .spec()
        .launch
        .strip_permission_args(&mut args);
    args.extend(
        CopilotAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Yolo),
    );
    assert_eq!(args, vec!["--allow-all"]);
}

#[test]
fn effort_aliases_remain_replaceable() {
    let matcher = CopilotAdapter
        .spec()
        .launch
        .preset_arg_matcher(crate::agents::PresetField::Effort)
        .unwrap();
    for spelling in [vec!["--effort", "high"], vec!["--effort=high"]] {
        let mut args: Vec<String> = spelling.into_iter().map(str::to_owned).collect();
        matcher.remove_occurrences(&mut args);
        assert!(args.is_empty());
    }
}

#[test]
fn process_names_include_launchers_and_target_triples() {
    let definition = CopilotAdapter.spec();
    assert!(definition.runs_as("copilot"));
    assert!(definition.runs_as("node"));
    assert!(definition.runs_as("copilot-aarch64-unknown-linux-gnu"));
    assert!(!definition.runs_as("zsh"));
}

#[test]
fn install_preview_reclaim_and_uninstall_own_only_marked_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hooks/rimz.json");
    let report = COPILOT_MANAGED_SOURCE.install_into(&path).unwrap();
    assert!(!report.files[0].existed);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), HOOK_SOURCE);
    assert!(COPILOT_MANAGED_SOURCE.installed_at(&path));
    assert!(COPILOT_MANAGED_SOURCE.outdated_files_at(&path).is_empty());

    std::fs::write(&path, "{\"_rimz_managed\":\"drifted\"}\n").unwrap();
    assert_eq!(
        COPILOT_MANAGED_SOURCE.outdated_files_at(&path),
        std::slice::from_ref(&path)
    );
    assert!(COPILOT_MANAGED_SOURCE.install_into(&path).unwrap().files[0].existed);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), HOOK_SOURCE);
    assert_eq!(
        COPILOT_MANAGED_SOURCE.preview_at(&path).unwrap().files[0].candidate,
        HOOK_SOURCE
    );
    assert!(COPILOT_MANAGED_SOURCE.uninstall_from(&path).unwrap().files[0].existed);
    assert!(!path.exists());

    let user_path = dir.path().join("user.json");
    std::fs::write(&user_path, "{\"version\":1}\n").unwrap();
    assert!(matches!(
        COPILOT_MANAGED_SOURCE.install_into(&user_path).unwrap_err(),
        AgentErr::Install {
            agent: "copilot",
            ..
        }
    ));
    assert!(
        COPILOT_MANAGED_SOURCE
            .uninstall_from(&user_path)
            .unwrap()
            .removed_events
            .is_empty()
    );
    assert!(user_path.exists());
}

fn install_env(hooks: &Path, settings: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "RIMZ_COPILOT_HOOKS".to_owned(),
            hooks.to_string_lossy().into_owned(),
        ),
        (
            "RIMZ_COPILOT_SETTINGS".to_owned(),
            settings.to_string_lossy().into_owned(),
        ),
    ])
}

#[test]
fn outdated_files_include_owned_statusline_drift_only() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = dir.path().join("rimz.json");
    let settings = dir.path().join("settings.json");
    let env = install_env(&hooks, &settings);
    let options = HookInstallOptions::default();
    assert!(
        install::MANAGED_INTEGRATION
            .outdated_files(&env, options)
            .is_empty()
    );
    install::MANAGED_INTEGRATION.install(&env, options).unwrap();
    assert!(
        install::MANAGED_INTEGRATION
            .outdated_files(&env, options)
            .is_empty()
    );
    let mut root: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    root["theme"] = json!("user preference");
    root["statusLine"]["padding"] = json!(5);
    std::fs::write(&settings, root.to_string()).unwrap();
    assert!(
        install::MANAGED_INTEGRATION
            .outdated_files(&env, options)
            .is_empty()
    );
    root["statusLine"]["command"] = json!("older statusline");
    std::fs::write(&settings, root.to_string()).unwrap();
    assert_eq!(
        install::MANAGED_INTEGRATION.outdated_files(&env, options),
        std::slice::from_ref(&settings)
    );
    std::fs::write(&settings, "not json").unwrap();
    assert!(
        install::MANAGED_INTEGRATION
            .outdated_files(&env, options)
            .is_empty()
    );
}

#[test]
fn two_file_install_wraps_idempotently_and_restores_the_exact_json_value() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = dir.path().join("hooks/rimz.json");
    let settings = dir.path().join("settings.json");
    let env = install_env(&hooks, &settings);
    let options = HookInstallOptions::default();
    let original_statusline = json!({
        "type": "command",
        "command": "printf user-status",
        "padding": 0,
        "refreshInterval": 5
    });
    std::fs::write(
        &settings,
        serde_json::to_string_pretty(&json!({
            "theme": "dark",
            "statusLine": original_statusline,
        }))
        .unwrap(),
    )
    .unwrap();

    let preview = install::MANAGED_INTEGRATION.preview(&env, options).unwrap();
    assert_eq!(preview.files.len(), 2);
    assert_eq!(
        preview.status_line_change,
        Some(crate::agents::StatusLineChange::Wrapping {
            original: "printf user-status".to_owned(),
        })
    );
    assert_eq!(preview.planned_events.len(), COPILOT_HOOKS.len());

    let report = install::MANAGED_INTEGRATION.install(&env, options).unwrap();
    let files: Vec<_> = report
        .files
        .iter()
        .map(|file| (file.path.as_path(), file.existed))
        .collect();
    assert_eq!(
        files,
        [(hooks.as_path(), false), (settings.as_path(), true)]
    );
    assert!(install::MANAGED_INTEGRATION.installed(&env));
    assert!(install::MANAGED_INTEGRATION.managed_artifacts_present(&env));
    assert_eq!(
        install::wrapped_statusline_command(&settings).as_deref(),
        Some("printf user-status")
    );
    let installed: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(installed["theme"], "dark");
    assert_eq!(installed["statusLine"]["command"], STATUS_LINE_COMMAND);
    assert_eq!(installed["statusLine"]["padding"], 0);
    assert_eq!(installed["statusLine"]["refreshInterval"], 5);
    assert_eq!(
        installed["statusLine"]["_rimz_wrapped"],
        original_statusline
    );

    let once = std::fs::read(&settings).unwrap();
    install::MANAGED_INTEGRATION.install(&env, options).unwrap();
    assert_eq!(std::fs::read(&settings).unwrap(), once);
    let reinstalled: Value = serde_json::from_slice(&once).unwrap();
    assert_eq!(
        reinstalled["statusLine"]["_rimz_wrapped"], original_statusline,
        "reinstall must not nest the managed wrapper"
    );

    let report = install::MANAGED_INTEGRATION.uninstall(&env).unwrap();
    let files: Vec<_> = report
        .files
        .iter()
        .map(|file| (file.path.as_path(), file.existed))
        .collect();
    assert_eq!(files, [(hooks.as_path(), true), (settings.as_path(), true)]);
    assert!(!hooks.exists());
    let restored: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(restored["theme"], "dark");
    assert_eq!(restored["statusLine"], original_statusline);
}

#[test]
fn partial_installs_are_detected_and_cleaned_independently() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = dir.path().join("hooks/rimz.json");
    let settings = dir.path().join("settings.json");
    let env = install_env(&hooks, &settings);
    let options = HookInstallOptions::default();

    COPILOT_MANAGED_SOURCE.install_into(&hooks).unwrap();
    std::fs::write(&settings, "{\"theme\":\"user\"}\n").unwrap();
    assert!(!install::MANAGED_INTEGRATION.installed(&env));
    assert!(install::MANAGED_INTEGRATION.managed_artifacts_present(&env));
    install::MANAGED_INTEGRATION.uninstall(&env).unwrap();
    assert!(!hooks.exists());
    assert_eq!(
        std::fs::read_to_string(&settings).unwrap(),
        "{\"theme\":\"user\"}\n"
    );

    install::MANAGED_INTEGRATION.install(&env, options).unwrap();
    std::fs::remove_file(&hooks).unwrap();
    assert!(!install::MANAGED_INTEGRATION.installed(&env));
    assert!(install::MANAGED_INTEGRATION.managed_artifacts_present(&env));
    install::MANAGED_INTEGRATION.uninstall(&env).unwrap();
    let restored: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(restored, json!({"theme":"user"}));
}

#[test]
fn install_refuses_conflicts_and_strict_json_without_touching_files() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = dir.path().join("rimz.json");
    let settings = dir.path().join("settings.json");
    let env = install_env(&hooks, &settings);
    let options = HookInstallOptions::default();
    std::fs::write(&hooks, "{\"version\":1}\n").unwrap();
    let error = install::MANAGED_INTEGRATION
        .preview(&env, options)
        .unwrap_err();
    assert!(error.to_string().contains("unmarked user hook file"));
    assert!(!settings.exists());

    std::fs::remove_file(&hooks).unwrap();
    for text in [
        "{\"statusLine\":\"plain string\"}\n",
        "{\"statusLine\":{\"type\":\"preset\",\"command\":\"user\"}}\n",
        "{\"statusLine\":{\"type\":\"command\"}}\n",
        "{\n // comment\n \"statusLine\": null\n}\n",
        "{\"statusLine\": null,}\n",
    ] {
        std::fs::write(&settings, text).unwrap();
        assert!(
            install::MANAGED_INTEGRATION.install(&env, options).is_err(),
            "{text}"
        );
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), text);
        assert!(!hooks.exists());
    }
}

#[test]
fn marker_recovery_does_not_wrap_rimz_recursively() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = dir.path().join("hooks/rimz.json");
    let settings = dir.path().join("settings.json");
    let env = install_env(&hooks, &settings);
    std::fs::write(
        &settings,
        serde_json::to_vec(&json!({
            "statusLine": {
                "type": "command",
                "command": format!("env X=1 {RIMZ_STATUS_LINE_MARKER}"),
                "padding": 2
            }
        }))
        .unwrap(),
    )
    .unwrap();

    install::MANAGED_INTEGRATION
        .install(&env, HookInstallOptions::default())
        .unwrap();

    let installed: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(installed["statusLine"]["command"], STATUS_LINE_COMMAND);
    assert_eq!(installed["statusLine"]["padding"], 2);
    assert!(installed["statusLine"].get("_rimz_wrapped").is_none());
    assert_eq!(install::wrapped_statusline_command(&settings), None);
}

#[test]
fn read_only_statusline_probes_accept_later_jsonc_edits() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = dir.path().join("hooks/rimz.json");
    let settings = dir.path().join("settings.json");
    let env = install_env(&hooks, &settings);
    std::fs::write(
        &settings,
        r#"{"statusLine":{"type":"command","command":"printf user"}}"#,
    )
    .unwrap();
    install::MANAGED_INTEGRATION
        .install(&env, HookInstallOptions::default())
        .unwrap();
    let mut installed = std::fs::read_to_string(&settings).unwrap();
    installed.insert_str(2, "// retained user comment\n");
    installed = installed.replacen("\n}", ",\n}\n", 1);
    std::fs::write(&settings, installed).unwrap();

    assert!(install::statusline_installed(&settings));
    assert_eq!(
        install::wrapped_statusline_command(&settings).as_deref(),
        Some("printf user")
    );
    assert!(install::MANAGED_INTEGRATION.uninstall(&env).is_err());
    assert!(
        hooks.exists(),
        "strict uninstall fails before removing hooks"
    );
}

#[test]
fn two_file_transactions_roll_back_both_install_and_uninstall_failures() {
    let dir = tempfile::tempdir().unwrap();
    let blocked_parent = dir.path().join("blocked");
    let hooks = blocked_parent.join("rimz.json");
    let settings = dir.path().join("settings.json");
    let env = install_env(&hooks, &settings);
    let options = HookInstallOptions::default();
    std::fs::write(&blocked_parent, "not a directory").unwrap();
    assert!(install::MANAGED_INTEGRATION.install(&env, options).is_err());
    assert!(
        !settings.exists(),
        "failed hook write restores absent settings"
    );

    std::fs::remove_file(&blocked_parent).unwrap();
    install::MANAGED_INTEGRATION.install(&env, options).unwrap();
    let installed_settings = std::fs::read(&settings).unwrap();
    let error = install::uninstall_with(&hooks, &settings, |_| {
        Err(AgentErr::Install {
            agent: "copilot",
            reason: "injected hook removal failure".to_owned(),
        })
    })
    .unwrap_err();
    assert!(error.to_string().contains("injected hook removal failure"));
    assert_eq!(std::fs::read(&settings).unwrap(), installed_settings);
    assert!(hooks.exists());
}

#[test]
fn statusline_health_suppresses_otel_and_replacement_restores_it() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = dir.path().join("hooks/rimz.json");
    let settings = dir.path().join("settings.json");
    let env = install_env(&hooks, &settings);
    let otel = dir.path().join("otel.jsonl");
    std::fs::write(&otel, include_str!("tests/fixtures/otel.jsonl")).unwrap();
    let pricing = dir.path().join("pricing.json");
    let ctx = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &env,
        agent_id: "session-fixture",
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: otel.to_str(),
        prior_transcript_stat: None,
        prior_spend_fold: None,
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: &pricing,
    };

    install::MANAGED_INTEGRATION
        .install(&env, HookInstallOptions::default())
        .unwrap();
    assert!(
        CopilotAdapter
            .local_context_refresh(RefreshTrigger::Tick, &ctx)
            .is_none(),
        "a healthy statusline is the authoritative enrichment source"
    );
    std::fs::write(
        &settings,
        r#"{"statusLine":{"type":"command","command":"printf user"}}"#,
    )
    .unwrap();
    let fallback = CopilotAdapter
        .local_context_refresh(RefreshTrigger::Tick, &ctx)
        .expect("missing or replaced statusline restores OTel");
    assert_eq!(
        fallback.context.model_id.as_set().map(String::as_str),
        Some("gpt-5-mini")
    );
    assert!(fallback.context.tokens.as_value().is_some());
}

#[test]
fn embedded_hook_file_matches_the_declared_wire() {
    let document: Value = serde_json::from_str(HOOK_SOURCE).expect("valid hooks JSON");
    let hooks = document["hooks"].as_object().expect("hooks object");
    let actual: BTreeSet<_> = hooks.keys().map(String::as_str).collect();
    let expected: BTreeSet<_> = COPILOT_HOOKS.iter().map(|hook| hook.event).collect();
    assert_eq!(actual, expected);
    for (event, entries) in hooks {
        let entries = entries.as_array().expect("entry list");
        assert_eq!(entries.len(), 1, "{event}");
        let command = entries[0]["bash"].as_str().expect("bash command");
        assert_eq!(
            command,
            format!(
                "RIMZ_AGENT_PID=$PPID rimz hooks feed --source copilot --event {event} || true"
            )
        );
        let matcher = (event == "preToolUse").then_some("ask_user");
        assert_eq!(entries[0]["matcher"].as_str(), matcher);
        assert_eq!(
            COPILOT_HOOKS
                .iter()
                .find(|hook| hook.event == event)
                .unwrap()
                .matcher,
            matcher
        );
        assert_eq!(entries[0]["timeoutSec"], 30);
    }
}

#[test]
fn disabled_hooks_resolve_repo_precedence_and_named_account_jsonc() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let cwd = repo.join("nested");
    let settings = repo.join(".github/copilot");
    let home = dir.path().join("named account");
    for path in [&cwd, &settings, &home] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(repo.join(".git"), "gitdir: elsewhere").unwrap();
    let env = BTreeMap::from([
        ("HOME".to_owned(), dir.path().to_string_lossy().into_owned()),
        (
            "COPILOT_HOME".to_owned(),
            home.to_string_lossy().into_owned(),
        ),
    ]);
    let user = home.join("settings.json");
    std::fs::write(&user, "{ // account override\n\"disableAllHooks\": true, }").unwrap();
    let conflict = CopilotAdapter
        .hooks_disabled(&cwd, &env)
        .expect("user disables hooks");
    assert_eq!(conflict.path, user);
    assert_eq!(conflict.key, "disableAllHooks");
    assert_eq!(conflict.value, json!(true));
    let display = conflict.to_string();
    for part in [user.to_str().unwrap(), "disableAllHooks", "true", "false"] {
        assert!(display.contains(part), "{display}");
    }
    let shared = settings.join("settings.json");
    std::fs::write(&shared, r#"{"disableAllHooks":false}"#).unwrap();
    assert!(CopilotAdapter.hooks_disabled(&cwd, &env).is_none());
    let local = settings.join("settings.local.json");
    std::fs::write(&local, r#"{"disableAllHooks":true}"#).unwrap();
    assert_eq!(
        CopilotAdapter.hooks_disabled(&cwd, &env).unwrap().path,
        local
    );
    std::fs::write(&local, "malformed").unwrap();
    assert!(CopilotAdapter.hooks_disabled(&cwd, &env).is_none());
    std::fs::remove_file(&shared).unwrap();
    std::fs::write(&user, "malformed").unwrap();
    assert!(CopilotAdapter.hooks_disabled(&cwd, &env).is_none());
    let override_path = dir.path().join("override.json");
    std::fs::write(&override_path, r#"{"disableAllHooks":true}"#).unwrap();
    let mut overridden = env.clone();
    overridden.insert(
        "RIMZ_COPILOT_SETTINGS".to_owned(),
        override_path.to_string_lossy().into_owned(),
    );
    assert_eq!(
        CopilotAdapter
            .hooks_disabled(&cwd, &overridden)
            .unwrap()
            .path,
        override_path
    );
}

#[test]
fn ask_defaults_report_user_and_repository_fixes() {
    let dir = tempfile::tempdir().unwrap();
    let user = dir.path().join("settings.json");
    let env = BTreeMap::from([(
        "COPILOT_HOME".to_owned(),
        dir.path().to_string_lossy().into_owned(),
    )]);
    for mode in ["assisted", "allow-all"] {
        std::fs::write(&user, json!({"defaultPermissionMode":mode}).to_string()).unwrap();
        let conflict = CopilotAdapter
            .ask_unenforced(dir.path(), &env)
            .expect("non-manual default");
        assert_eq!(conflict.path, user);
        assert_eq!(conflict.key, "defaultPermissionMode");
        assert_eq!(conflict.value, json!(mode));
        assert!(conflict.fix.contains("COPILOT_HOME="));
        assert!(
            conflict
                .fix
                .contains("copilot config defaultPermissionMode manual")
        );
    }
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let repo = dir.path().join(".github/copilot");
    std::fs::create_dir_all(&repo).unwrap();
    let shared = repo.join("settings.json");
    std::fs::write(&shared, r#"{"defaultPermissionMode":"manual"}"#).unwrap();
    assert!(CopilotAdapter.ask_unenforced(dir.path(), &env).is_none());
    std::fs::write(&shared, r#"{"defaultPermissionMode":"assisted"}"#).unwrap();
    let conflict = CopilotAdapter.ask_unenforced(dir.path(), &env).unwrap();
    assert_eq!(conflict.path, shared);
    assert!(conflict.fix.contains(shared.to_str().unwrap()));
    assert!(conflict.fix.contains("manual"));
    std::fs::remove_file(&shared).unwrap();
    let default_home = dir.path().join(".copilot");
    std::fs::create_dir(&default_home).unwrap();
    std::fs::write(
        default_home.join("settings.json"),
        r#"{"defaultPermissionMode":"assisted"}"#,
    )
    .unwrap();
    let default_env =
        BTreeMap::from([("HOME".to_owned(), dir.path().to_string_lossy().into_owned())]);
    assert!(
        !CopilotAdapter
            .ask_unenforced(dir.path(), &default_env)
            .unwrap()
            .fix
            .contains("COPILOT_HOME=")
    );
}

fn observation(event: &str, payload: Value) -> AgentLifecycleObservation {
    hook_lifecycle(&CopilotAdapter, event, &payload)
}

#[test]
fn installed_commands_fail_open_and_preserve_stdout_and_owner() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    let empty = dir.path().join("empty");
    std::fs::create_dir(&bin).unwrap();
    std::fs::create_dir(&empty).unwrap();
    let stub = bin.join("rimz");
    let capture = dir.path().join("capture");
    let input = dir.path().join("input.json");
    std::fs::write(&input, r#"{"sessionId":"session","toolName":"ask_user"}"#).unwrap();
    std::fs::write(&stub, "#!/bin/sh\nprintf '%s\\n' \"$RIMZ_AGENT_PID\" \"$@\" > \"$RIMZ_TEST_CAPTURE\"\nprintf '%s' \"$RIMZ_TEST_STDOUT\"\nexit \"$RIMZ_TEST_EXIT\"\n").unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let document: Value = serde_json::from_str(HOOK_SOURCE).unwrap();
    for (shell, program) in ["sh", "bash", "zsh"]
        .into_iter()
        .filter_map(|shell| which::which(shell).ok().map(|program| (shell, program)))
    {
        for (event, entries) in document["hooks"].as_object().unwrap() {
            for (path, exit, stdout) in [
                (&empty, "0", ""),
                (&bin, "1", ""),
                (&bin, "2", ""),
                (&bin, "101", ""),
                (&bin, "0", "{\"additionalContext\":\"deadline\"}\n"),
            ] {
                let output = Command::new(&program)
                    .args(["-c", entries[0]["bash"].as_str().unwrap()])
                    .env_clear()
                    .env("HOME", dir.path())
                    .env("PATH", path)
                    .env("RIMZ_TEST_CAPTURE", &capture)
                    .env("RIMZ_TEST_EXIT", exit)
                    .env("RIMZ_TEST_STDOUT", stdout)
                    .stdin(Stdio::from(std::fs::File::open(&input).unwrap()))
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{shell} {event} {exit}: {output:?}"
                );
                assert_eq!(output.stdout, stdout.as_bytes(), "{shell} {event} {exit}");
                if path == &bin {
                    assert_eq!(
                        std::fs::read_to_string(&capture).unwrap(),
                        format!(
                            "{}\nhooks\nfeed\n--source\ncopilot\n--event\n{event}\n",
                            std::process::id()
                        )
                    );
                }
            }
        }
    }
}

#[test]
fn awaiting_input_channels_stay_event_specific() {
    let payload = json!({"sessionId":"s","toolName":"ask_user","toolArgs":{"question":"  First?\nSecond?  ","command":"ls"},"notification_type":"elicitation_dialog","message":"  Notice\nLine 2  "});
    let mut actual = Vec::new();
    for event in ["preToolUse", "permissionRequest", "notification"] {
        let output = hook_output(&CopilotAdapter, event, &payload);
        assert_eq!(output.class(), AgentHookClass::AwaitingUser, "{event}");
        assert!(output.json_reply().is_none(), "{event}");
        let LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind,
            ask_id: None,
            detail,
            native_key,
            granted_mode: None,
            ..
        } = output.lifecycle().unwrap().signal.clone()
        else {
            panic!("{event} must await input");
        };
        let questions = output
            .questions()
            .iter()
            .map(|question| question.question.clone())
            .collect::<Vec<_>>();
        actual.push((
            kind,
            detail,
            native_key,
            questions,
            output.ask_detail().map(str::to_owned),
        ));
    }
    assert_eq!(
        actual,
        [
            (
                AskKind::Question,
                Some("First?".to_owned()),
                None,
                vec!["First?\nSecond?".to_owned()],
                Some("First?\nSecond?".to_owned())
            ),
            (
                AskKind::Permission,
                Some("ask_user".to_owned()),
                Some("ask_user:f5179f8b3f478bbe".to_owned()),
                vec![],
                Some("ask_user".to_owned())
            ),
            (
                AskKind::Question,
                Some("  Notice\nLine 2  ".to_owned()),
                None,
                vec![],
                Some("  Notice\nLine 2  ".to_owned())
            ),
        ]
    );
}

#[test]
fn decode_hook_reads_session_transcript_from_passed_login_env() {
    let homes = crate::agents::testkit::AccountHomes::new("COPILOT_HOME");
    let event = |reply| {
        format!(
            "{{\"type\":\"assistant.message\",\"timestamp\":\"2026-07-13T15:13:23.939Z\",\"data\":{{\"content\":\"{reply}\"}}}}\n"
        )
    };
    let subagents = include_str!("tests/fixtures/subagents.jsonl");
    let expected = homes.write_pair(
        "session-state/sess-1/events.jsonl",
        &format!(
            "{}{}",
            event("ambient reply"),
            subagents.replace("researcher", "ambient")
        ),
        &format!("{}{subagents}", event("named reply")),
    );

    let decoded = CopilotAdapter
        .decode_hook(
            "agentStop",
            &json!({ "sessionId": "sess-1" }),
            &homes.named_env,
        )
        .unwrap();
    assert_eq!(
        decoded
            .lifecycle()
            .and_then(|obs| obs.transcript_path.as_deref()),
        Some(expected.to_string_lossy().as_ref())
    );
    assert_eq!(decoded.final_message(), Some("named reply"));

    let parent_id = AgentSessionId::from("sess-1");
    let child_id = AgentSessionId::from("toolu_alpha");
    let check = |login_env| {
        let correlated = CopilotAdapter
            .correlate_subagent(SubagentCorrelationInput {
                child_agent_id: &child_id,
                child_workspace: None,
                parent_agent_id: &parent_id,
                parent_workspace: None,
                parent_transcript_path: None,
                login_env,
            })
            .and_then(|found| found.agent_name);
        let spawned = CopilotAdapter
            .spawned_subagents(SubagentSpawnInput {
                parent_agent_id: &parent_id,
                parent_transcript_path: None,
                parent_workspace: None,
                login_env,
            })
            .into_iter()
            .find(|child| child.child_agent_id == child_id)
            .and_then(|child| child.agent_name);
        (correlated, spawned)
    };
    assert_eq!(
        (check(&homes.named_env), check(&BTreeMap::new())),
        (
            (Some("researcher".to_owned()), Some("researcher".to_owned())),
            (None, None),
        )
    );
}

#[test]
fn permission_request_emits_permission_tool_from_object_and_json_string_args() {
    use crate::agent_activity::ToolUse;

    let obj = hook_output(
        &CopilotAdapter,
        "permissionRequest",
        &json!({
            "sessionId": "s",
            "cwd": "/repo",
            "toolName": "edit",
            "toolArgs": { "path": "/repo/src/main.rs" }
        }),
    );
    assert_eq!(
        obj.permission_tool(),
        Some(&ToolUse {
            name: "edit".to_owned(),
            target: Some("src/main.rs".to_owned()),
        })
    );

    let encoded = hook_output(
        &CopilotAdapter,
        "permissionRequest",
        &json!({
            "sessionId": "s",
            "toolName": "bash",
            "toolArgs": "{\"command\":\"cargo test\"}"
        }),
    );
    assert_eq!(
        encoded.permission_tool(),
        Some(&ToolUse {
            name: "bash".to_owned(),
            target: Some("cargo test".to_owned()),
        })
    );

    let question = hook_output(
        &CopilotAdapter,
        "preToolUse",
        &json!({
            "sessionId": "s",
            "toolName": "ask_user",
            "toolArgs": { "question": "Proceed?" }
        }),
    );
    assert_eq!(question.permission_tool(), None);
}

#[test]
fn hook_env_keys_capture_otlp_only_config_for_hook_refreshes() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("copilot-home");
    let otel_dir = home.join("otel");
    std::fs::create_dir_all(&otel_dir).unwrap();
    std::fs::write(
        otel_dir.join("stale.jsonl"),
        include_str!("tests/fixtures/otel.jsonl"),
    )
    .unwrap();
    let settings = dir.path().join("settings.json");
    let pricing = dir.path().join("pricing.json");
    let capture_for_hook = |process_env: &[(&str, String)]| {
        let keys = CopilotAdapter.hook_env_keys();
        process_env
            .iter()
            .filter(|(name, _)| {
                name.starts_with("RIMZ_")
                    || CopilotAdapter.config_home_env_keys().contains(name)
                    || keys.contains(name)
            })
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    let run_refresh = |login_env: &BTreeMap<String, String>| {
        let ctx = LocalContextRefreshCtx {
            open_permission_since: None,
            prior_permission_settle: None,
            login_env,
            agent_id: "session-fixture",
            model_hint: None,
            prior_session_name: None,
            prior_model_display_name: None,
            current_transcript_path: None,
            prior_transcript_path: None,
            prior_transcript_stat: None,
            prior_spend_fold: None,
            prior_model_context_limits_key: None,
            shared_pricing_cache_path: &pricing,
        };
        CopilotAdapter.local_context_refresh(RefreshTrigger::Hook("agentStop"), &ctx)
    };

    let base_env = vec![
        ("COPILOT_HOME", home.to_string_lossy().into_owned()),
        (
            "RIMZ_COPILOT_SETTINGS",
            settings.to_string_lossy().into_owned(),
        ),
    ];
    assert!(
        run_refresh(&capture_for_hook(&base_env)).is_some(),
        "stale home OTel file must load when no OTLP-only exporter is configured"
    );

    for (key, value) in [
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4318"),
        ("COPILOT_OTEL_EXPORTER_TYPE", "otlp"),
    ] {
        let mut env = base_env.clone();
        env.push((key, value.to_owned()));
        let captured = capture_for_hook(&env);
        assert_eq!(
            captured.get(key).map(String::as_str),
            Some(value),
            "hook_env_keys must retain {key}"
        );
        assert!(
            run_refresh(&captured).is_none(),
            "OTLP-only hook refresh with {key} must not read stale $COPILOT_HOME/otel"
        );
    }
}
