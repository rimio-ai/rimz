use std::fs;
use std::io::Write as _;

use serde_json::{Value, json};

use super::*;

#[test]
fn outdated_files_compare_only_owned_json() {
    crate::agents::testkit::outdated_json_source(
        &install::MANAGED_SOURCE,
        QWEN_HOOKS,
        crate::agents::managed_json_hooks::SyncEncoding::HandlerAsync,
        Some("/ui/statusLine/command"),
    );
}

use crate::agents::testkit::{hook_lifecycle, hook_observation, hook_output, hook_signal};
use crate::agents::transcript::TranscriptCursor;
use crate::agents::{AgentHookClass, AskKind, CostCoverage};

#[test]
fn deadline_context_reply_matches_native_post_tool_contract() {
    let (post, other) = crate::agents::testkit::deadline_context_replies("qwen", "PostToolUse");
    insta::assert_json_snapshot!(post, @r#"
    {
      "hookSpecificOutput": {
        "additionalContext": "deadline context",
        "hookEventName": "PostToolUse"
      }
    }
    "#);
    insta::assert_json_snapshot!(other, @"null");
}

const REWOUND_SESSION: &str = include_str!("tests/fixtures/rewound-session.jsonl");

#[test]
fn classifies_native_asks_and_keeps_neutral_stdout_silent() {
    let adapter = QwenAdapter;
    for (tool_name, ask_kind) in [
        ("ask_user_question", AskKind::Question),
        ("exit_plan_mode", AskKind::PlanApproval),
        ("run_shell_command", AskKind::Permission),
    ] {
        let classified = hook_output(
            &adapter,
            "PermissionRequest",
            &json!({"tool_name":tool_name}),
        );
        assert_eq!(classified.class(), AgentHookClass::AwaitingUser);
        assert_eq!(classified.ask_kind(), Some(ask_kind));
    }
    let pre_tool = hook_output(
        &adapter,
        "PreToolUse",
        &json!({"tool_name":"ask_user_question"}),
    );
    assert_eq!(pre_tool.class(), AgentHookClass::AwaitingUser);
    assert_eq!(pre_tool.ask_kind(), Some(AskKind::Question));
    let ordinary = hook_output(
        &adapter,
        "PreToolUse",
        &json!({"tool_name":"run_shell_command"}),
    );
    assert_eq!(ordinary.class(), AgentHookClass::Lifecycle);
    assert_eq!(ordinary.ask_kind(), None);
    insta::assert_debug_snapshot!(hook_output(&adapter, "PermissionRequest", &Value::Null).json_reply().cloned(), @"None");
}

#[test]
fn launch_and_permission_argv_match_qwen_cli() {
    assert_eq!(
        QwenAdapter.spec().launch.picker,
        Some(["qwen", "--resume"].as_slice())
    );
    let adapter = QwenAdapter;
    assert_eq!(adapter.default_launch_model(&BTreeMap::new()), None);
    assert_eq!(
        adapter.launch_command(&[], None),
        Some(vec!["qwen".to_owned()])
    );
    assert_eq!(
        adapter.launch_command(
            &["--model".to_owned(), "qwen3".to_owned()],
            Some("start here")
        ),
        Some(vec![
            "qwen".to_owned(),
            "--model".to_owned(),
            "qwen3".to_owned(),
            "-i".to_owned(),
            "start here".to_owned(),
        ])
    );
    assert_eq!(
        adapter.launch_command(&[], Some("")),
        Some(vec!["qwen".to_owned()])
    );
    assert_eq!(
        adapter.spec().launch.permission_args(PermissionMode::Ask),
        ["--approval-mode", "default"]
    );
    assert_eq!(
        adapter.spec().launch.permission_args(PermissionMode::Auto),
        ["--approval-mode", "auto-edit"]
    );
    assert_eq!(
        adapter.spec().launch.max_turns_args(7),
        Some(vec!["--max-session-turns".to_owned(), "7".to_owned()])
    );
    assert_eq!(
        crate::agents::AgentDefinition::new(&QwenAdapter)
            .plan_compact(crate::agents::CompactRequest::Plain)
            .recipe()
            .map(|recipe| recipe.render("")),
        Some("/compress".to_owned())
    );
}

#[test]
fn installs_restores_and_leaves_preset_statusline_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(&path, r#"{"ui":{"statusLine":{"type":"command","command":"myline","refreshInterval":5}},"theme":"dark"}"#).unwrap();
    let report = install::MANAGED_SOURCE.install_into(&path).unwrap();
    assert_eq!(report.installed_events.len(), 14);
    assert!(install::MANAGED_SOURCE.installed_at(&path));
    assert!(install::MANAGED_SOURCE.managed_artifacts_at(&path));
    assert!(install::MANAGED_SOURCE.outdated_files_at(&path).is_empty());
    let installed: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    for entries in installed["hooks"].as_object().unwrap().values() {
        assert_eq!(entries[0]["hooks"][0]["timeout"], 2);
    }
    assert_eq!(
        installed
            .pointer("/ui/statusLine/command")
            .and_then(Value::as_str),
        Some(STATUS_LINE_COMMAND)
    );
    assert_eq!(
        installed
            .pointer("/ui/statusLine/_rimz_wrapped/command")
            .and_then(Value::as_str),
        Some("myline")
    );
    let pre_tool = installed
        .pointer("/hooks/PreToolUse/0")
        .and_then(Value::as_object)
        .expect("managed PreToolUse hook");
    assert_eq!(
        pre_tool.get("matcher").and_then(Value::as_str),
        Some("ask_user_question|exit_plan_mode")
    );
    assert_eq!(
        pre_tool
            .get("hooks")
            .and_then(Value::as_array)
            .and_then(|hooks| hooks.first())
            .and_then(|hook| hook.get("async"))
            .and_then(Value::as_bool),
        None
    );
    install::MANAGED_SOURCE.uninstall_from(&path).unwrap();
    assert!(!install::MANAGED_SOURCE.installed_at(&path));
    let restored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        restored
            .pointer("/ui/statusLine/command")
            .and_then(Value::as_str),
        Some("myline")
    );
    assert!(restored.get("hooks").is_none());

    fs::write(
        &path,
        r#"{"ui":{"statusLine":{"type":"preset","name":"minimal"}}}"#,
    )
    .unwrap();
    let preview = install::MANAGED_SOURCE.preview_at(&path).unwrap();
    assert_eq!(preview.status_line_change, None);
    let candidate: Value = serde_json::from_str(&preview.files[0].candidate).unwrap();
    assert_eq!(
        candidate
            .pointer("/ui/statusLine/type")
            .and_then(Value::as_str),
        Some("preset")
    );

    for original in [
        json!({"ui": "compact"}),
        json!({"ui": {"statusLine": "compact"}}),
    ] {
        fs::write(&path, serde_json::to_string(&original).unwrap()).unwrap();
        let preview = install::MANAGED_SOURCE.preview_at(&path).unwrap();
        assert_eq!(preview.status_line_change, None);
        let candidate: Value = serde_json::from_str(&preview.files[0].candidate).unwrap();
        assert_eq!(candidate.get("ui"), original.get("ui"));
    }
}

#[test]
fn settings_path_prefers_login_env_override_then_login_home() {
    let env = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<_, _>>()
    };
    let resolved = |pairs: &[(&str, &str)]| install::qwen_settings_path(&env(pairs)).unwrap();
    assert_eq!(
        resolved(&[("HOME", "/home")]),
        Path::new("/home/.qwen/settings.json")
    );
    assert_eq!(
        resolved(&[("HOME", "/home"), ("QWEN_HOME", "/work")]),
        Path::new("/work/settings.json")
    );
    assert_eq!(
        resolved(&[
            ("HOME", "/home"),
            ("QWEN_HOME", "/work"),
            ("RIMZ_QWEN_SETTINGS", "/override/settings.json"),
        ]),
        Path::new("/override/settings.json")
    );
    assert_eq!(
        resolved(&[("QWEN_HOME", "/work"), ("RIMZ_QWEN_SETTINGS", "")]),
        Path::new("/work/settings.json")
    );
    assert!(matches!(
        install::qwen_settings_path(&BTreeMap::new()),
        Err(crate::agents::AgentErr::Install { agent: "qwen", .. })
    ));
}

#[test]
fn spending_sources_follow_the_login_env_home_and_runtime_dir() {
    use crate::agents::capabilities::SpendingCapability as _;
    let temp = tempfile::tempdir().unwrap();
    let named = temp.path().join("named");
    let output = temp.path().join("output");
    let runtime = temp.path().join("runtime");
    let session = "projects/project/chats/session.jsonl";
    for root in [&named, &output, &runtime] {
        let path = root.join(session);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "{}\n").unwrap();
    }
    let files = |env: &BTreeMap<String, String>| {
        QwenAdapter
            .spending_sources(env)
            .into_iter()
            .flat_map(|source| source.complete_files())
            .collect::<Vec<_>>()
    };
    let mut env = BTreeMap::from([
        (
            "QWEN_CODE_SYSTEM_SETTINGS_PATH".to_owned(),
            temp.path().join("system.json").display().to_string(),
        ),
        (
            "QWEN_CODE_SYSTEM_DEFAULTS_PATH".to_owned(),
            temp.path().join("defaults.json").display().to_string(),
        ),
    ]);
    assert!(QwenAdapter.spending_sources(&env).is_empty());
    env.insert("QWEN_HOME".to_owned(), named.display().to_string());
    assert_eq!(files(&env), vec![named.join(session)]);
    fs::write(
        named.join("settings.json"),
        json!({"advanced": {"runtimeOutputDir": output}}).to_string(),
    )
    .unwrap();
    assert_eq!(files(&env), vec![output.join(session)]);
    env.insert("QWEN_RUNTIME_DIR".to_owned(), runtime.display().to_string());
    assert_eq!(files(&env), vec![runtime.join(session)]);
}

#[test]
fn reinstall_reclaims_stale_and_matcherless_owned_pre_tool_use_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(
        &path,
        format!(
            r#"{{"hooks":{{"PreToolUse":[{{"matcher":"exit_plan_mode|ask_user_question","_rimz_managed":true,"hooks":[{{"type":"command","command":"{RIMZ_HOOK_COMMAND}"}}]}},{{"_rimz_managed":true,"hooks":[{{"type":"command","command":"{RIMZ_HOOK_COMMAND}"}}]}},{{"matcher":"custom_tool","hooks":[{{"type":"command","command":"custom-hook"}}]}}]}}}}"#
        ),
    )
    .unwrap();

    install::MANAGED_SOURCE.install_into(&path).unwrap();

    let installed: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let pre_tool = installed
        .pointer("/hooks/PreToolUse")
        .and_then(Value::as_array)
        .unwrap();
    assert_eq!(pre_tool.len(), 2);
    let matchers = pre_tool
        .iter()
        .filter_map(|entry| entry.get("matcher").and_then(Value::as_str))
        .collect::<Vec<_>>();
    assert_eq!(
        matchers,
        ["custom_tool", "ask_user_question|exit_plan_mode"]
    );
}

#[test]
fn rejects_async_managed_blocking_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(&path, format!(r#"{{"hooks":{{"PermissionRequest":[{{"_rimz_managed":true,"hooks":[{{"type":"command","command":"{RIMZ_HOOK_COMMAND}","async":true}}]}}]}}}}"#)).unwrap();
    let error = install::MANAGED_SOURCE
        .install_into(&path)
        .unwrap_err()
        .to_string();
    assert!(error.contains("async"));

    fs::write(&path, format!(r#"{{"hooks":{{"PreToolUse":[{{"matcher":"ask_user_question|exit_plan_mode","_rimz_managed":true,"hooks":[{{"type":"command","command":"{RIMZ_HOOK_COMMAND}","async":true}}]}}]}}}}"#)).unwrap();
    let error = install::MANAGED_SOURCE
        .install_into(&path)
        .unwrap_err()
        .to_string();
    assert!(error.contains("PreToolUse"));
    assert!(error.contains("async"));
}

#[test]
fn maps_prompts_and_permission_requests_to_lifecycle_signals() {
    let adapter = QwenAdapter;
    for prompt in ["", "  "] {
        assert_eq!(
            hook_observation(
                &adapter,
                "UserPromptSubmit",
                &json!({"session_id":"s1","prompt":prompt})
            ),
            None
        );
    }
    for payload in [json!({"session_id":"s1","prompt":"fix the bug"}), json!({})] {
        assert_eq!(
            hook_signal(&adapter, "UserPromptSubmit", &payload),
            LifecycleSignal::TurnStarted { turn_id: None }
        );
    }
    for (payload, label) in [
        (
            json!({"prompt":"Review the diff\n<file contents>","submitted_prompt":"/review"}),
            "/review",
        ),
        (
            json!({"prompt":"fix the bug","submitted_prompt":""}),
            "fix the bug",
        ),
    ] {
        assert_eq!(
            hook_lifecycle(&adapter, "UserPromptSubmit", &payload)
                .prompt
                .as_deref(),
            Some(label)
        );
    }
    for (tool_name, kind, permission_tool) in [
        ("ask_user_question", AskKind::Question, None),
        ("exit_plan_mode", AskKind::PlanApproval, None),
        (
            "run_shell_command",
            AskKind::Permission,
            Some(crate::agent_activity::ToolUse {
                name: "run_shell_command".to_owned(),
                target: None,
            }),
        ),
    ] {
        assert_eq!(
            hook_signal(
                &adapter,
                "PermissionRequest",
                &json!({"session_id":"s1","tool_name":tool_name})
            ),
            LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind,
                ask_id: None,
                detail: Some(tool_name.to_owned()),
                native_key: None,
                granted_mode: None,
                permission_tool,
                plan_excerpt: None,
            }
        );
    }
    assert_eq!(
        hook_signal(
            &adapter,
            "PermissionRequest",
            &json!({"session_id":"s1","tool_name":"ask_user_question","tool_use_id":"ask-1"})
        ),
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Question,
            ask_id: None,
            detail: Some("ask_user_question".to_owned()),
            native_key: Some("ask-1".to_owned()),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        }
    );
    for (tool_name, kind, native_key) in [
        ("ask_user_question", Some(AskKind::Question), Some("ask-1")),
        (
            "exit_plan_mode",
            Some(AskKind::PlanApproval),
            Some("plan-1"),
        ),
        ("run_shell_command", None, Some("shell-1")),
    ] {
        let observed = hook_observation(
            &adapter,
            "PreToolUse",
            &json!({"session_id":"s1","tool_name":tool_name,"tool_use_id":native_key}),
        );
        assert_eq!(
            observed.map(|observation| observation.signal),
            kind.map(|kind| LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind,
                ask_id: None,
                detail: Some(tool_name.to_owned()),
                native_key: native_key.map(ToOwned::to_owned),
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            })
        );
    }
}

#[test]
fn reads_gate_details_from_permission_requests() {
    let adapter = QwenAdapter;
    let question = json!({
        "tool_name":"ask_user_question",
        "tool_input":{
            "questions":[{
                "question":"Which path?\nMore context",
                "options":[{"label":"Safe","description":"Keep the current behavior"}],
                "multiSelect":false
            }]
        }
    });
    let questions = hook_output(&adapter, "PermissionRequest", &question)
        .questions()
        .to_vec();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].question, "Which path?\nMore context");
    assert_eq!(
        hook_output(&adapter, "PreToolUse", &question)
            .questions()
            .to_vec()[0]
            .question,
        "Which path?\nMore context"
    );
    assert_eq!(
        hook_output(&adapter, "PermissionRequest", &question)
            .ask_detail()
            .map(str::to_owned)
            .as_deref(),
        Some("Which path?")
    );

    let permission = json!({
        "tool_name":"run_shell_command",
        "tool_input":{"command":"cargo xtask gate"}
    });
    assert_eq!(
        hook_output(&adapter, "PermissionRequest", &permission)
            .ask_detail()
            .map(str::to_owned)
            .as_deref(),
        Some("run_shell_command: cargo xtask gate")
    );
    assert_eq!(
        hook_output(&adapter, "PreToolUse", &question)
            .ask_detail()
            .map(str::to_owned)
            .as_deref(),
        Some("Which path?")
    );
}

#[test]
fn shared_questionnaire_and_permission_normalization_preserves_qwen_details() {
    let questions = hook_output(
        &QwenAdapter,
        "PermissionRequest",
        &json!({
            "tool_name": "ask_user_question",
            "tool_input": {
                "questions": [
                    {"question": "Camel?", "multiSelect": true},
                    {"question": "Snake?", "multi_select": true},
                    {"question": "OpenCode?", "multiple": true, "options": [
                        {"label": " keep ", "description": "   "},
                        {"label": "   "}
                    ]},
                    {"question": "   "}
                ]
            }
        }),
    )
    .questions()
    .to_vec();
    assert_eq!(questions.len(), 3);
    assert!(questions.iter().all(|question| question.multi_select));
    assert_eq!(questions[2].options.len(), 1);
    assert_eq!(questions[2].options[0].description, None);

    let plan = hook_output(
        &QwenAdapter,
        "PermissionRequest",
        &json!({"tool_name": "exit_plan_mode", "tool_input": {"plan": " Ship it "}}),
    )
    .questions()
    .to_vec();
    assert_eq!(plan[0].question, "Requesting plan approval:\n\nShip it");
    assert!(plan[0].options.is_empty());

    for payload in [
        json!({"tool_name": " run_shell_command "}),
        json!({"tool_name": " run_shell_command ", "tool_input": {}}),
        json!({"tool_name": " run_shell_command ", "tool_input": null}),
    ] {
        assert_eq!(
            hook_output(&QwenAdapter, "PermissionRequest", &payload).ask_detail(),
            Some("run_shell_command")
        );
    }

    let detail = hook_output(
        &QwenAdapter,
        "PermissionRequest",
        &json!({
            "tool_name": "run_shell_command",
            "tool_input": {"command": "x".repeat(200)}
        }),
    )
    .ask_detail()
    .expect("detail")
    .to_owned();
    assert_eq!(
        detail
            .strip_prefix("run_shell_command: ")
            .expect("summary")
            .chars()
            .count(),
        160
    );
}

#[test]
fn maps_lifecycle_context_background_and_subagents() {
    let adapter = QwenAdapter;
    let start = hook_lifecycle(
        &adapter,
        "SessionStart",
        &json!({"session_id":"s1","source":"startup","model":"qwen3"}),
    );
    assert_eq!(start.signal, LifecycleSignal::Registered);
    assert_eq!(start.origin, Some(SessionOrigin::Fresh));
    let tool = hook_lifecycle(
        &adapter,
        "PostToolUse",
        &json!({"session_id":"s1","tool_name":"write_file","tool_use_id":"write-1"}),
    );
    assert_eq!(
        tool.signal,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Editing,
            name: None,
            native_key: Some("write-1".to_owned()),
            turn_id: None,
        }
    );
    let parked = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({"session_id":"s1","background_tasks":[{"status":"running"}],"context_usage":1.2,"context_limit":131072}),
    );
    assert_eq!(
        parked.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: None,
        }
    );
    assert_eq!(parked.usage.reading_percent(), Some(100));
    assert_eq!(parked.usage.context_window, Some(131072));
    let child = hook_lifecycle(
        &adapter,
        "SubagentStart",
        &json!({"session_id":"parent","agent_id":"child","agent_type":"review"}),
    );
    assert_eq!(child.signal, LifecycleSignal::SubagentStarted);
    assert_eq!(child.task.as_deref(), Some("review"));
    assert_eq!(child.launch.model, None);
    assert!(child.parent_agent_id.is_some());
    assert_eq!(
        hook_signal(
            &adapter,
            "SessionStart",
            &json!({"session_id":"s1","source":"compact"})
        ),
        LifecycleSignal::CompactionEnded {
            auto: None,
            failed: false,
            echo: true,
        }
    );
    assert_eq!(
        hook_signal(
            &adapter,
            "PostCompact",
            &json!({"session_id":"s1","trigger":"auto"})
        ),
        LifecycleSignal::CompactionEnded {
            auto: Some(true),
            failed: false,
            echo: false,
        }
    );
}

#[test]
fn transcript_tail_and_statusline_supply_context() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s1.jsonl");
    fs::write(&path, "{\"uuid\":\"a1\",\"type\":\"assistant\",\"model\":\"qwen3\",\"contextWindowSize\":131072,\"usageMetadata\":{\"promptTokenCount\":420,\"totalTokenCount\":450}}\n{\"uuid\":\"title-1\",\"parentUuid\":\"a1\",\"type\":\"system\",\"subtype\":\"custom_title\",\"systemPayload\":{\"customTitle\":\"Stable Qwen title\"}}\n").unwrap();
    let adapter = QwenAdapter;
    let observation = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({"session_id":"s1","transcript_path":path}),
    );
    assert_eq!(observation.usage.reading_tokens(), Some(420));
    assert_eq!(observation.usage.context_window, Some(131072));
    assert_eq!(
        observation.description.as_deref(),
        Some("Stable Qwen title")
    );

    let context = adapter.observe_context("qwen", &json!({
        "session_id":"s1",
        "version":"0.19.10",
        "model":{"display_name":"[DeepSeek] deepseek-v4-pro"},
        "context_window":{"context_window_size":1000000,"used_percentage":3.9,"remaining_percentage":96.1,"current_usage":38727,"total_input_tokens":30000,"total_output_tokens":5000},
        "metrics":{"models":{"qwen3":{"tokens":{"prompt":30000,"completion":5000,"cached":10000,"thoughts":2000}}},"files":{"total_lines_added":12,"total_lines_removed":3}},
        "vim":{"mode":"INSERT"}
    })).unwrap().context;
    assert_eq!(
        context.model_display_name.as_deref(),
        Some("deepseek-v4-pro")
    );
    let malformed_context = adapter
        .observe_context(
            "qwen",
            &json!({"session_id":"s1","model":{"display_name":"[DeepSeek]"}}),
        )
        .unwrap()
        .context;
    assert_eq!(
        malformed_context.model_display_name.as_deref(),
        Some("[DeepSeek]")
    );
    let tokens = context.tokens.as_ref().unwrap();
    let fill = crate::agents::context::reading::ContextFill::from_reading(
        tokens.reading().unwrap(),
        tokens.context_window_size,
    );
    assert_eq!(fill.display_percent(), Some(3));
    assert_eq!(tokens.context_window_size, Some(1_000_000));
    assert_eq!(tokens.reading_tokens(), Some(38_727));
    assert_eq!(tokens.reading_call(), None);
    assert_eq!(tokens.session_usage, None);
    assert_eq!(
        context
            .cost
            .as_ref()
            .and_then(|cost| cost.total_lines_added),
        Some(12)
    );
}

#[test]
fn subagent_stop_reads_model_and_description_from_meta_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("projects/project-a");
    let transcript = project.join("chats/parent.jsonl");
    let meta = project.join("subagents/parent/agent-child.meta.json");
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    fs::create_dir_all(meta.parent().unwrap()).unwrap();
    fs::write(&transcript, "").unwrap();
    fs::write(
        &meta,
        r#"{
            "agentId":"child",
            "agentType":"general-purpose",
            "subagentName":"general-purpose",
            "description":"Inspect the lifecycle seam",
            "createdAt":"2026-07-16T12:50:49.268Z",
            "persistedCliFlags":{"model":"deepseek-v4-pro"}
        }"#,
    )
    .unwrap();

    let observation = hook_lifecycle(
        &QwenAdapter,
        "SubagentStop",
        &json!({
            "session_id":"parent",
            "agent_id":"child",
            "agent_type":"general-purpose",
            "transcript_path":transcript,
        }),
    );
    assert_eq!(observation.launch.model.as_deref(), Some("deepseek-v4-pro"));
    assert_eq!(
        observation.description.as_deref(),
        Some("Inspect the lifecycle seam")
    );
    assert_eq!(observation.task.as_deref(), Some("general-purpose"));
}

#[test]
fn subagent_start_reads_model_and_description_from_meta_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("projects/project-a");
    let transcript = project.join("chats/parent.jsonl");
    let meta = project.join("subagents/parent/agent-child.meta.json");
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    fs::create_dir_all(meta.parent().unwrap()).unwrap();
    fs::write(&transcript, "").unwrap();
    fs::write(
        &meta,
        r#"{
            "agentId":"child",
            "agentType":"general-purpose",
            "subagentName":"general-purpose",
            "description":"Inspect the lifecycle seam",
            "createdAt":"2026-07-16T12:50:49.268Z",
            "persistedCliFlags":{"model":"deepseek-v4-pro"}
        }"#,
    )
    .unwrap();

    let observation = hook_lifecycle(
        &QwenAdapter,
        "SubagentStart",
        &json!({
            "session_id":"parent",
            "agent_id":"child",
            "agent_type":"general-purpose",
            "transcript_path":transcript,
        }),
    );
    assert_eq!(observation.signal, LifecycleSignal::SubagentStarted);
    assert_eq!(observation.launch.model.as_deref(), Some("deepseek-v4-pro"));
    assert_eq!(
        observation.description.as_deref(),
        Some("Inspect the lifecycle seam")
    );
    assert_eq!(observation.task.as_deref(), Some("general-purpose"));
}

#[test]
fn statusline_uses_numeric_string_context_occupancy_without_session_categories() {
    let context = QwenAdapter
        .observe_context(
            "qwen",
            &json!({
                "session_id": "s1",
                "context_window": {
                    "context_window_size": 1_000_000,
                    "used_percentage": 7.2,
                    "current_usage": "72000"
                },
                "metrics": {
                    "models": {
                        "model-a": {
                            "tokens": {
                                "prompt": "100",
                                "completion": "50",
                                "cached": "25",
                                "thoughts": "20",
                                "future_counter": 99
                            }
                        },
                        "model-b": {
                            "tokens": {
                                "prompt": 200,
                                "completion": 30,
                                "cached": 50,
                                "thoughts": 40
                            }
                        },
                        "malformed-future-model": true
                    }
                }
            }),
        )
        .unwrap()
        .context;
    let tokens = context.tokens.unwrap();
    let fill = crate::agents::context::reading::ContextFill::from_reading(
        tokens.reading().unwrap(),
        tokens.context_window_size,
    );
    assert_eq!(tokens.context_window_size, Some(1_000_000));
    assert_eq!(fill.display_percent(), Some(7));
    assert_eq!(tokens.reading_tokens(), Some(72_000));
    assert_eq!(tokens.reading_call(), None);
    assert_eq!(tokens.session_usage, None);
}

#[test]
fn statusline_context_occupancy_preserves_zero_absence_and_malformed_values() {
    let absent = QwenAdapter
        .observe_context(
            "qwen",
            &json!({
                "session_id": "s1",
                "context_window": {"context_window_size": 10_000},
                "metrics": {
                    "models": {
                        "empty": {"tokens": {}},
                        "unaccounted-output": {"tokens": {"completion": "50"}}
                    }
                }
            }),
        )
        .unwrap()
        .context;
    let tokens = absent.tokens.unwrap();
    assert_eq!(tokens.reading(), None);
    assert_eq!(tokens.session_usage, None);

    let zero = QwenAdapter
        .observe_context(
            "qwen",
            &json!({
                "session_id": "s1",
                "context_window": {"current_usage": 0}
            }),
        )
        .unwrap()
        .context;
    assert_eq!(zero.tokens.unwrap().reading_tokens(), Some(0));

    let malformed = QwenAdapter
        .observe_context(
            "qwen",
            &json!({
                "session_id": "s1",
                "context_window": {
                    "context_window_size": 10_000,
                    "current_usage": "unknown"
                }
            }),
        )
        .unwrap()
        .context;
    let tokens = malformed.tokens.unwrap();
    assert_eq!(tokens.reading(), None);
    assert_eq!(tokens.session_usage, None);
}

#[test]
fn statusline_cost_prices_every_decorated_routed_model() {
    let prices = PriceBook::from_litellm_json(
        r#"{
            "model-a": {"input_cost_per_token": 0.000001, "output_cost_per_token": 0.000002, "cache_read_input_token_cost": 0.0000001},
            "model-b": {"input_cost_per_token": 0.00001, "output_cost_per_token": 0.00002, "cache_read_input_token_cost": 0.000001}
        }"#,
    );
    let payload = json!({
        "model": {"display_name": "model-a"},
        "metrics": {
            "models": {
                "[Provider A] model-a": {"tokens": {"prompt": 100, "total": 120, "cached": 40}},
                "model-b": {"tokens": {"prompt": 10, "total": 15, "cached": 2}}
            }
        }
    });
    let cost = QwenAdapter
        .context_cost(&payload, &|| std::sync::Arc::new(prices.clone()))
        .unwrap();
    assert_eq!(cost.coverage, CostCoverage::Session);
    assert!((cost.total_cost_usd.unwrap() - 0.000_286).abs() < 1e-15);
}

#[test]
fn statusline_cost_requires_every_material_bucket_to_be_priceable() {
    let prices = PriceBook::from_litellm_json(
        r#"{
            "model-a": {"input_cost_per_token": 0.000001, "output_cost_per_token": 0.000002}
        }"#,
    );
    let partial = json!({
        "metrics": {
            "models": {
                "model-a": {"tokens": {"prompt": 100, "total": 120}},
                "unknown": {"tokens": {"prompt": 1, "total": 2}}
            }
        }
    });
    assert_eq!(
        QwenAdapter.context_cost(&partial, &|| std::sync::Arc::new(prices.clone())),
        None
    );

    let complete = json!({
        "metrics": {
            "models": {
                "model-a": {"tokens": {"prompt": 100, "total": 120}},
                "unknown-zero": {"tokens": {"prompt": 0, "total": 0}},
                "empty": {"tokens": {}},
                "malformed": true
            }
        }
    });
    let cost = QwenAdapter
        .context_cost(&complete, &|| std::sync::Arc::new(prices.clone()))
        .unwrap();
    assert_eq!(cost.coverage, CostCoverage::Session);
    assert!((cost.total_cost_usd.unwrap() - 0.000_14).abs() < 1e-15);
}

#[test]
fn rewound_transcript_supplies_active_hook_boundary_usage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rewound-session.jsonl");
    fs::write(&path, REWOUND_SESSION).unwrap();
    let adapter = QwenAdapter;
    for event in ["SessionStart", "Stop"] {
        let observation = hook_lifecycle(
            &adapter,
            event,
            &json!({
                "hook_event_name": event,
                "session_id": "sess-rewind",
                "source": "startup",
                "transcript_path": path,
                "input_tokens": 450
            }),
        );
        assert_eq!(
            observation.launch.model.as_deref(),
            Some("qwen-active-final")
        );
        assert_eq!(
            observation
                .usage
                .reading()
                .and_then(crate::agents::context::reading::ContextReading::occupancy_tokens),
            Some(450)
        );
        assert_eq!(observation.usage.context_window, Some(333_333));
        let call = observation.usage.reading_call().unwrap();
        assert_eq!(call.raw_cache_read(), Some(50));
        assert_eq!(call.raw_fresh_input(), Some(400));
        assert_eq!(call.raw_output(), Some(105));
    }
}

#[test]
fn stop_prompt_identity_overrides_token_equality() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("identity.jsonl");
    fs::write(&path, concat!(
        "{\"uuid\":\"u\",\"type\":\"user\",\"promptId\":\"current\"}\n",
        "{\"uuid\":\"steer\",\"parentUuid\":\"u\",\"type\":\"user\",\"subtype\":\"mid_turn_user_message\"}\n",
        "{\"uuid\":\"a\",\"parentUuid\":\"steer\",\"type\":\"assistant\",\"usageMetadata\":{\"promptTokenCount\":100,\"totalTokenCount\":105}}\n",
    )).unwrap();
    let matching = hook_lifecycle(
        &QwenAdapter,
        "Stop",
        &json!({
            "session_id":"s", "transcript_path":path, "prompt_id":"current", "input_tokens":200
        }),
    );
    let mismatched = hook_lifecycle(
        &QwenAdapter,
        "Stop",
        &json!({
            "session_id":"s", "transcript_path":path, "prompt_id":"other", "input_tokens":100
        }),
    );
    assert_eq!(
        (
            matching.usage.reading_call().and_then(|c| c.raw_output()),
            mismatched.usage.reading_call().and_then(|c| c.raw_output()),
        ),
        (Some(5), None)
    );
}

#[test]
fn prompt_identity_does_not_vouch_for_a_call_before_a_tool_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pending.jsonl");
    fs::write(&path, concat!(
        "{\"uuid\":\"u\",\"type\":\"user\",\"promptId\":\"current\"}\n",
        "{\"uuid\":\"a\",\"parentUuid\":\"u\",\"type\":\"assistant\",\"usageMetadata\":{\"promptTokenCount\":100,\"totalTokenCount\":105}}\n",
        "{\"uuid\":\"t\",\"parentUuid\":\"a\",\"type\":\"tool_result\"}\n",
    )).unwrap();
    for (tokens, expected) in [(200, None), (100, Some(5))] {
        let observation = hook_lifecycle(
            &QwenAdapter,
            "Stop",
            &json!({
                "session_id":"s", "transcript_path":path, "prompt_id":"current", "input_tokens":tokens
            }),
        );
        assert_eq!(
            observation
                .usage
                .reading_call()
                .and_then(|c| c.raw_output()),
            expected
        );
    }
}

#[test]
fn cron_opener_uses_tokens_not_an_older_prompt_identity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.jsonl");
    fs::write(&path, concat!(
        "{\"uuid\":\"u\",\"type\":\"user\",\"promptId\":\"old\"}\n",
        "{\"uuid\":\"cron\",\"parentUuid\":\"u\",\"type\":\"user\",\"subtype\":\"cron\"}\n",
        "{\"uuid\":\"a\",\"parentUuid\":\"cron\",\"type\":\"assistant\",\"usageMetadata\":{\"promptTokenCount\":100,\"totalTokenCount\":105}}\n",
    )).unwrap();
    for (tokens, expected) in [(100, Some(5)), (200, None)] {
        let observation = hook_lifecycle(
            &QwenAdapter,
            "Stop",
            &json!({
                "session_id":"s", "transcript_path":path, "prompt_id":"new", "input_tokens":tokens
            }),
        );
        assert_eq!(
            observation
                .usage
                .reading_call()
                .and_then(|c| c.raw_output()),
            expected
        );
    }
}

#[test]
fn successive_stops_publish_correlated_small_call_splits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("successive.jsonl");
    fs::write(
        &path,
        concat!(
            r#"{"uuid":"u1","type":"user"}"#,
            "\n",
            r#"{"uuid":"a1","parentUuid":"u1","type":"assistant","model":"deepseek-v4-pro","contextWindowSize":1000000,"usageMetadata":{"promptTokenCount":38727,"cachedContentTokenCount":38656,"candidatesTokenCount":85,"thoughtsTokenCount":77,"totalTokenCount":38812}}"#,
            "\n"
        ),
    )
    .unwrap();
    let adapter = QwenAdapter;
    let first = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({"session_id":"s1","transcript_path":path,"input_tokens":38727}),
    );
    assert_eq!(
        first
            .usage
            .reading()
            .and_then(crate::agents::context::reading::ContextReading::occupancy_tokens),
        Some(38_727)
    );
    let call = first.usage.reading_call().unwrap();
    assert_eq!(call.raw_cache_read(), Some(38_656));
    assert_eq!(call.raw_fresh_input(), Some(71));
    assert_eq!(call.raw_output(), Some(85));

    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(file, r#"{{"uuid":"u2","parentUuid":"a1","type":"user"}}"#).unwrap();
    writeln!(file, r#"{{"uuid":"a2","parentUuid":"u2","type":"assistant","model":"deepseek-v4-pro","contextWindowSize":1000000,"usageMetadata":{{"promptTokenCount":38735,"cachedContentTokenCount":38656,"candidatesTokenCount":92,"thoughtsTokenCount":80,"totalTokenCount":38827}}}}"#).unwrap();
    let second = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({"session_id":"s1","transcript_path":path,"input_tokens":38735}),
    );
    assert_eq!(
        second
            .usage
            .reading()
            .and_then(crate::agents::context::reading::ContextReading::occupancy_tokens),
        Some(38_735)
    );
    let call = second.usage.reading_call().unwrap();
    assert_eq!(call.raw_cache_read(), Some(38_656));
    assert_eq!(call.raw_fresh_input(), Some(79));
    assert_eq!(call.raw_output(), Some(92));
}

#[test]
fn all_cached_and_stale_transcripts_keep_categories_honest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    fs::write(
        &path,
        r#"{"uuid":"a1","type":"assistant","usageMetadata":{"promptTokenCount":100,"cachedContentTokenCount":100,"candidatesTokenCount":5,"totalTokenCount":105}}"#,
    )
    .unwrap();
    let adapter = QwenAdapter;
    let cached = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({"session_id":"s1","transcript_path":path,"input_tokens":100}),
    );
    let call = cached.usage.reading_call().unwrap();
    assert_eq!(call.raw_cache_read(), Some(100));
    assert_eq!(call.raw_fresh_input(), Some(0));
    assert_eq!(call.raw_output(), Some(5));

    fs::write(&path, "").unwrap();
    let fresh = hook_lifecycle(
        &adapter,
        "SessionStart",
        &json!({"session_id":"s2","source":"startup","transcript_path":path}),
    );
    assert_eq!(fresh.usage.reading_tokens(), Some(0));
    assert_eq!(fresh.usage.reading_call(), None);

    fs::write(
        &path,
        r#"{"uuid":"stale","type":"assistant","model":"stale-model","contextWindowSize":123456,"usageMetadata":{"promptTokenCount":100,"cachedContentTokenCount":90,"candidatesTokenCount":5,"totalTokenCount":105}}"#,
    )
    .unwrap();
    let stopped = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({"session_id":"s2","transcript_path":path,"input_tokens":200}),
    );
    assert_eq!(stopped.usage.reading_tokens(), Some(200));
    assert_eq!(stopped.launch.model, None);
    assert_eq!(stopped.usage.context_window, None);
    assert_eq!(stopped.usage.reading_call(), None);

    let explicit = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({"session_id":"s2","transcript_path":path,"input_tokens":200,"total_tokens":999}),
    );
    assert_eq!(explicit.usage.reading_tokens(), Some(999));
}

#[test]
fn rewound_fixture_replays_only_the_active_root_branch() {
    let messages = QwenAdapter.parse_transcript_messages(REWOUND_SESSION);
    let text = messages
        .iter()
        .map(|message| message.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        text,
        [
            "Start the task",
            "Initial answer",
            "Replacement question",
            "Replacement answer"
        ]
    );
    assert_eq!(messages[0].role, TranscriptRole::User);
    assert_eq!(messages[1].role, TranscriptRole::Assistant);
    assert!(messages.iter().all(|message| message.at.is_some()));
}

#[test]
fn transcript_cursor_streams_physical_appends_across_a_rewind() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stream.jsonl");
    fs::write(
        &path,
        concat!(
            r#"{"uuid":"u1","type":"user","message":{"parts":[{"text":"old user"}]}}"#,
            "\n",
            r#"{"uuid":"a1","parentUuid":"u1","type":"assistant","message":{"parts":[{"text":"old answer"}]}}"#,
            "\n"
        ),
    )
    .unwrap();
    let path_text = path.to_string_lossy().into_owned();
    let mut cursor = TranscriptCursor::new(false);
    assert!(
        cursor
            .messages(
                Some(&path_text),
                None,
                crate::agents::definition_by_kind("qwen").unwrap()
            )
            .is_empty()
    );

    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(
        file,
        r#"{{"uuid":"rewind","parentUuid":"a1","type":"system"}}"#
    )
    .unwrap();
    writeln!(file, r#"{{"uuid":"u2","parentUuid":"rewind","type":"user","message":{{"parts":[{{"text":"replacement user"}}]}}}}"#).unwrap();
    writeln!(file, r#"{{"uuid":"a2","parentUuid":"u2","type":"assistant","message":{{"parts":[{{"text":"replacement answer"}}]}}}}"#).unwrap();
    assert_eq!(
        cursor.messages(
            Some(&path_text),
            None,
            crate::agents::definition_by_kind("qwen").unwrap()
        ),
        ["replacement answer"]
    );
    assert!(
        cursor
            .messages(
                Some(&path_text),
                None,
                crate::agents::definition_by_kind("qwen").unwrap()
            )
            .is_empty()
    );

    let mut from_start = TranscriptCursor::new(true);
    assert_eq!(
        from_start.messages(
            Some(&path_text),
            None,
            crate::agents::definition_by_kind("qwen").unwrap()
        ),
        ["old answer", "replacement answer"]
    );
}

#[test]
fn projects_only_human_turn_openers_and_mid_turn_steering() {
    let lines = [
        (
            json!({"subtype":"notification", "provenance":"system"}),
            None,
        ),
        (json!({"subtype":"cron", "provenance":"system"}), None),
        (
            json!({"subtype":"goal_runtime", "provenance":"goal_runtime"}),
            None,
        ),
        (json!({"subtype":"agent_mention", "author":"child"}), None),
        (json!({"subtype":"agent_mention"}), None),
        (json!({"subtype":"agent_message"}), None),
        (json!({"subtype":"realtime_message"}), None),
        (json!({"backgroundTurn":{}}), None),
        (json!({"subtype":"future_injected"}), None),
        (json!({"provenance":"system"}), None),
        (
            json!({"subtype":"mid_turn_user_message", "provenance":"real_user"}),
            Some(TranscriptRole::Steering),
        ),
        (
            json!({"provenance":"real_user"}),
            Some(TranscriptRole::User),
        ),
        (json!({}), Some(TranscriptRole::User)),
    ];
    for (mut record, expected) in lines {
        record["type"] = "user".into();
        record["message"] = json!({"parts":[{"text":"words"}]});
        let messages = parse_messages(&record.to_string());
        assert_eq!(
            messages.first().map(|message| message.role),
            expected,
            "{record}"
        );
        if expected.is_some() {
            assert_eq!(messages[0].text, "words");
        }
    }
}

#[test]
fn parses_legacy_main_thread_transcript_and_excludes_sidechains() {
    let adapter = QwenAdapter;
    let lines = concat!(
        r#"{"type":"user","timestamp":"2026-06-02T10:00:00Z","message":{"role":"user","parts":[{"text":"hello"}]}}"#,
        "\n",
        r#"{"type":"assistant","message":{"role":"model","parts":[{"text":"thinking...","thought":true},{"text":"hi there"}]}}"#,
        "\n",
        r#"{"type":"assistant","agentId":"child","message":{"role":"model","parts":[{"text":"child work"}]}}"#,
        "\n",
        r#"{"type":"assistant","isSidechain":true,"message":{"role":"model","parts":[{"text":"sidechain"}]}}"#,
        "\n",
        r#"{"type":"tool_result","message":{"role":"user","parts":[{"functionResponse":{}}]}}"#,
        "\n",
        r#"{"type":"assistant","message":{"role":"model","parts":[{"functionCall":{"name":"edit"}}]}}"#,
    );
    let messages = adapter.parse_transcript_messages(lines);
    assert_eq!(messages.len(), 2);
    assert_eq!(
        messages[0].role,
        crate::agents::transcript::TranscriptRole::User
    );
    assert_eq!(messages[0].text, "hello");
    assert!(messages[0].at.is_some());
    assert_eq!(
        messages[1].role,
        crate::agents::transcript::TranscriptRole::Assistant
    );
    assert_eq!(messages[1].text, "hi there");
    assert_eq!(adapter.stream_assistant_messages(lines), vec!["hi there"]);
}

#[test]
fn stop_failure_maps_retryable_classes() {
    let adapter = QwenAdapter;
    assert_eq!(
        hook_output(&adapter, "StopFailure", &json!({"error":"rate_limit"}))
            .turn_error()
            .cloned()
            .unwrap()
            .class,
        TurnErrorClass::PausedRateLimit
    );
    assert_eq!(
        hook_output(&adapter, "StopFailure", &json!({"error":"server_error"}))
            .turn_error()
            .cloned()
            .unwrap()
            .class,
        TurnErrorClass::PausedOverloaded
    );
    assert_eq!(
        hook_output(
            &adapter,
            "StopFailure",
            &json!({"error":"loop_detected","last_assistant_message":"retrying after rate limit"})
        )
        .turn_error()
        .cloned()
        .unwrap()
        .class,
        TurnErrorClass::Failed
    );
    let long = format!("  {}bcd  ", "a".repeat(199));
    assert_eq!(
        hook_output(
            &adapter,
            "StopFailure",
            &json!({"error":"unknown","last_assistant_message": long})
        )
        .turn_error()
        .cloned()
        .unwrap()
        .label,
        Some(format!("{}b", "a".repeat(199)))
    );
}

#[test]
fn chat_compression_fences_active_usage_without_truncating_history_or_title() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("compressed.jsonl");
    let before = concat!(
        r#"{"uuid":"u1","type":"user","timestamp":"2026-06-02T10:00:00Z","message":{"role":"user","parts":[{"text":"before"}]}}"#,
        "\n",
        r#"{"uuid":"a1","parentUuid":"u1","type":"assistant","timestamp":"2026-06-02T10:00:01Z","model":"qwen-3","contextWindowSize":200000,"message":{"role":"model","parts":[{"text":"old reply"}]},"usageMetadata":{"promptTokenCount":5000,"cachedContentTokenCount":1000,"candidatesTokenCount":100,"totalTokenCount":5100}}"#,
        "\n",
        r#"{"uuid":"t1","parentUuid":"a1","type":"system","subtype":"custom_title","systemPayload":{"customTitle":"Compressed Session"}}"#,
        "\n",
        r#"{"uuid":"c1","parentUuid":"t1","type":"system","subtype":"chat_compression","timestamp":"2026-06-02T10:00:02Z"}"#,
        "\n"
    );
    fs::write(&path, before).unwrap();
    let adapter = QwenAdapter;
    let stop_after_compress = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({"session_id":"s-comp","transcript_path":path}),
    );
    assert!(stop_after_compress.usage.is_reading_cleared());
    assert_eq!(stop_after_compress.usage.reading(), None);
    let start_after_compress = hook_lifecycle(
        &adapter,
        "SessionStart",
        &json!({"session_id":"s-comp","source":"resume","transcript_path":path}),
    );
    assert!(start_after_compress.usage.is_reading_cleared());
    assert_eq!(
        adapter
            .parse_transcript_messages(before)
            .into_iter()
            .map(|message| message.text)
            .collect::<Vec<_>>(),
        vec!["before", "old reply"]
    );
    assert_eq!(
        payloads::fold_transcript(before).latest_active_custom_title(),
        Some("Compressed Session")
    );

    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(
        file,
        r#"{{"uuid":"u2","parentUuid":"c1","type":"user","timestamp":"2026-06-02T10:00:03Z","message":{{"role":"user","parts":[{{"text":"after"}}]}}}}"#
    )
    .unwrap();
    writeln!(
        file,
        r#"{{"uuid":"a2","parentUuid":"u2","type":"assistant","timestamp":"2026-06-02T10:00:04Z","model":"qwen-3","contextWindowSize":200000,"message":{{"role":"model","parts":[{{"text":"new reply"}}]}},"usageMetadata":{{"promptTokenCount":800,"cachedContentTokenCount":200,"candidatesTokenCount":50,"totalTokenCount":850}}}}"#
    )
    .unwrap();
    let post = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({"session_id":"s-comp","transcript_path":path,"input_tokens":800}),
    );
    assert!(!post.usage.is_reading_cleared());
    let reading = post.usage.reading().expect("post-compression call reading");
    assert_eq!(reading.occupancy_tokens(), Some(800));
    assert_eq!(
        reading
            .call()
            .map(|call| (call.input_tokens(), call.output())),
        Some((800, 50))
    );
}

#[test]
fn rejected_stop_clears_prior_call_and_blocks_equal_sum_statusline_join_through_ingress() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("session.jsonl");
    fs::write(
        &transcript,
        concat!(
            r#"{"uuid":"u1","type":"user","promptId":"p1"}"#,
            "\n",
            r#"{"uuid":"a1","parentUuid":"u1","type":"assistant","model":"qwen-3","contextWindowSize":1000000,"usageMetadata":{"promptTokenCount":38727,"cachedContentTokenCount":38656,"candidatesTokenCount":85,"totalTokenCount":38812}}"#,
            "\n"
        ),
    )
    .unwrap();

    let adapter = QwenAdapter;
    let run_scenario = |session_id: &str, rejected_payload: Value| {
        let store_dir = tempfile::tempdir().unwrap();
        let workspace_id = crate::ids::WorkspaceId::from_project_root(store_dir.path());
        let paths =
            crate::disk::paths::StatePaths::under(workspace_id.clone(), store_dir.path()).unwrap();
        let runtime =
            crate::disk::paths::RuntimePaths::under(workspace_id, store_dir.path()).unwrap();
        let store = crate::store::Store::open(paths, runtime).unwrap();
        let append = |obs: &crate::agents::AgentLifecycleObservation| {
            store
                .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                    session_name: "room",
                    agent_kind: crate::ids::AgentKind::new_unchecked("qwen"),
                    event_name: "Stop",
                    observation: obs,
                    spawned_subagents: &[],
                })
                .unwrap();
        };

        let first = hook_lifecycle(
            &adapter,
            "Stop",
            &json!({
                "session_id": session_id,
                "transcript_path": transcript,
                "prompt_id": "p1",
                "input_tokens": 38_727
            }),
        );
        append(&first);
        let rejected = hook_lifecycle(&adapter, "Stop", &rejected_payload);
        append(&rejected);

        let snap = store.snapshot_cached().unwrap();
        let mut agent = snap
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == session_id)
            .expect("qwen agent")
            .clone();
        assert_eq!(
            agent.usage.reading().and_then(|reading| reading.call()),
            None
        );

        let statusline = adapter
            .observe_context(
                "qwen",
                &json!({
                    "session_id": session_id,
                    "context_window": {
                        "context_window_size": 1_000_000,
                        "current_usage": 38_727
                    }
                }),
            )
            .unwrap();
        let mut record = crate::agents::context::record::AgentContextRecord::new(
            "qwen",
            session_id,
            crate::agents::context::AgentContext::new("qwen", jiff::Timestamp::now()),
        );
        record.apply_observation(false, "qwen", &statusline, None, &mut |_| true);
        agent.attach_context(Some(record.context));
        let fill = agent.context_fill().expect("statusline fill");
        assert_eq!(fill.tokens(), Some(38_727));
        assert_eq!(fill.call(), None);
        assert_eq!(agent.usage.reading().and_then(|r| r.call()), None);
    };

    run_scenario(
        "sess-no-scalar",
        json!({
            "session_id": "sess-no-scalar",
            "transcript_path": transcript,
            "prompt_id": "p2"
        }),
    );
    run_scenario(
        "sess-equal-sum",
        json!({
            "session_id": "sess-equal-sum",
            "transcript_path": transcript,
            "prompt_id": "p2",
            "input_tokens": 38_727
        }),
    );
}

#[test]
fn stop_zero_input_transcript_call_falls_back_to_hook_scalar_and_pct() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("zero-call.jsonl");
    fs::write(
        &transcript,
        concat!(
            r#"{"uuid":"u1","type":"user","promptId":"p1"}"#,
            "\n",
            r#"{"uuid":"a1","parentUuid":"u1","type":"assistant","model":"qwen-3","contextWindowSize":1000000,"usageMetadata":{"promptTokenCount":0,"cachedContentTokenCount":0,"candidatesTokenCount":40}}"#,
            "\n"
        ),
    )
    .unwrap();

    let with_input = hook_lifecycle(
        &QwenAdapter,
        "Stop",
        &json!({
            "session_id": "s-zero-in",
            "transcript_path": transcript,
            "prompt_id": "p1",
            "input_tokens": 12_000
        }),
    );
    let reading = with_input.usage.reading().expect("input_tokens fallback");
    assert_eq!(reading.occupancy_tokens(), Some(12_000));
    assert_eq!(reading.call(), None);

    let with_pct = hook_lifecycle(
        &QwenAdapter,
        "Stop",
        &json!({
            "session_id": "s-zero-pct",
            "transcript_path": transcript,
            "prompt_id": "p1",
            "context_usage": 0.375
        }),
    );
    let pct_reading = with_pct.usage.reading().expect("context_usage fallback");
    assert_eq!(pct_reading.occupancy_percent(), Some(37.5));
    assert_eq!(pct_reading.call(), None);

    let zero_only = hook_lifecycle(
        &QwenAdapter,
        "Stop",
        &json!({
            "session_id": "s-zero-none",
            "transcript_path": transcript,
            "prompt_id": "p1"
        }),
    );
    assert_eq!(zero_only.usage.reading(), None);
}

#[test]
fn stop_occupancy_never_uses_output_inclusive_total_token_count() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("total-only.jsonl");
    fs::write(
        &transcript,
        concat!(
            r#"{"uuid":"u1","type":"user","promptId":"p1"}"#,
            "\n",
            r#"{"uuid":"a1","parentUuid":"u1","type":"assistant","model":"qwen-3","contextWindowSize":1000000,"usageMetadata":{"candidatesTokenCount":20,"totalTokenCount":420}}"#,
            "\n"
        ),
    )
    .unwrap();

    let with_input = hook_lifecycle(
        &QwenAdapter,
        "Stop",
        &json!({
            "session_id": "s-b6-input",
            "transcript_path": transcript,
            "prompt_id": "p1",
            "input_tokens": 400
        }),
    );
    assert_eq!(
        with_input
            .usage
            .reading()
            .and_then(ContextReading::occupancy_tokens),
        Some(400)
    );

    let without_input = hook_lifecycle(
        &QwenAdapter,
        "Stop",
        &json!({
            "session_id": "s-b6-no-input",
            "transcript_path": transcript,
            "prompt_id": "p1"
        }),
    );
    assert_eq!(without_input.usage.reading(), None);
}

#[test]
fn permission_request_emits_permission_tool_with_target() {
    use crate::agent_activity::ToolUse;

    let decoded = hook_output(
        &QwenAdapter,
        "PermissionRequest",
        &json!({
            "session_id": "s1",
            "cwd": "/repo",
            "tool_name": "run_shell_command",
            "tool_input": { "command": "cargo check" }
        }),
    );
    assert_eq!(
        decoded.permission_tool(),
        Some(&ToolUse {
            name: "run_shell_command".to_owned(),
            target: Some("cargo check".to_owned()),
        })
    );
    assert_eq!(decoded.ask_detail(), Some("run_shell_command: cargo check"));
}

#[test]
fn exit_plan_mode_emits_full_plan_body_and_bounded_signal_excerpt() {
    let full_plan = format!("# Qwen Plan\n\n{}", "Do work ".repeat(30));
    for event in ["PreToolUse", "PermissionRequest"] {
        let mut decoded = hook_output(
            &QwenAdapter,
            event,
            &json!({
                "session_id": "s1",
                "tool_name": "exit_plan_mode",
                "tool_use_id": "plan-1",
                "tool_input": { "plan": full_plan }
            }),
        );
        assert_eq!(decoded.plan_body(), Some(full_plan.trim()), "{event}");
        assert_eq!(
            decoded.questions()[0].question,
            format!("Requesting plan approval:\n\n{}", full_plan.trim()),
            "{event}"
        );
        match decoded.take_lifecycle().expect("lifecycle").signal {
            LifecycleSignal::AwaitingInput {
                kind: AskKind::PlanApproval,
                plan_excerpt,
                ..
            } => {
                let excerpt = plan_excerpt.expect("bounded plan excerpt");
                assert!(excerpt.chars().count() <= 160, "{event}");
                assert!(excerpt.starts_with("# Qwen Plan Do work"), "{event}");
                assert!(excerpt.ends_with('…'), "{event}");
                assert!(!excerpt.ends_with(" …"), "{event}");
            }
            other => panic!("{event}: expected PlanApproval, got {other:?}"),
        }
    }
}

#[test]
fn statusline_cost_handles_thoughts_and_missing_prompt_count() {
    let prices = PriceBook::from_litellm_json(
        r#"{
            "model-a": {
                "input_cost_per_token": 0.000001,
                "output_cost_per_token": 0.000002,
                "cache_read_input_token_cost": 0.0000001
            }
        }"#,
    );
    let cost_of = |payload: Value| {
        QwenAdapter.context_cost(&payload, &|| std::sync::Arc::new(prices.clone()))
    };

    let additive_thoughts = cost_of(json!({
        "metrics": {
            "models": {
                "model-a": {"tokens": {"prompt": 100, "cached": 20, "completion": 30, "thoughts": 50}}
            }
        }
    }))
    .expect("additive thoughts cost");
    assert_eq!(additive_thoughts.coverage, CostCoverage::Session);
    assert!(
        (additive_thoughts.total_cost_usd.unwrap() - 0.000_242).abs() < 1e-15,
        "got {:?}",
        additive_thoughts.total_cost_usd
    );

    let overlapping_thoughts = cost_of(json!({
        "metrics": {
            "models": {
                "model-a": {"tokens": {"prompt": 100, "completion": 60, "thoughts": 20}}
            }
        }
    }))
    .expect("overlapping thoughts cost");
    assert!(
        (overlapping_thoughts.total_cost_usd.unwrap() - 0.000_220).abs() < 1e-15,
        "got {:?}",
        overlapping_thoughts.total_cost_usd
    );

    let total_wins = cost_of(json!({
        "metrics": {
            "models": {
                "model-a": {"tokens": {"prompt": 100, "completion": 30, "thoughts": 50, "total": 170}}
            }
        }
    }))
    .expect("total takes precedence");
    assert!(
        (total_wins.total_cost_usd.unwrap() - 0.000_240).abs() < 1e-15,
        "got {:?}",
        total_wins.total_cost_usd
    );

    let no_prompt_with_cached = cost_of(json!({
        "metrics": {
            "models": {
                "model-a": {"tokens": {"cached": 40, "completion": 30, "thoughts": 50, "total": 120}}
            }
        }
    }))
    .expect("cached-only without prompt prices cache reads");
    assert!(
        (no_prompt_with_cached.total_cost_usd.unwrap() - 0.000_004).abs() < 1e-15,
        "got {:?}",
        no_prompt_with_cached.total_cost_usd
    );

    let no_prompt_no_cached = cost_of(json!({
        "metrics": {
            "models": {
                "model-a": {"tokens": {"completion": 30, "thoughts": 50, "total": 120}}
            }
        }
    }));
    assert_eq!(no_prompt_no_cached, None);

    let ignored_unknown_without_prompt = cost_of(json!({
        "metrics": {
            "models": {
                "model-a": {"tokens": {"prompt": 100, "total": 120}},
                "unknown": {"tokens": {"completion": 30, "thoughts": 50, "total": 120}}
            }
        }
    }))
    .expect("unknown without prompt or cache is skipped");
    assert!(
        (ignored_unknown_without_prompt.total_cost_usd.unwrap() - 0.000_140).abs() < 1e-15,
        "got {:?}",
        ignored_unknown_without_prompt.total_cost_usd
    );

    let blocking_unknown_with_cached = cost_of(json!({
        "metrics": {
            "models": {
                "model-a": {"tokens": {"prompt": 100, "total": 120}},
                "unknown": {"tokens": {"cached": 40}}
            }
        }
    }));
    assert_eq!(blocking_unknown_with_cached, None);
}

#[test]
fn selection_dotenv_empty_value_differs_between_config_and_credential_and_skips_malformed_when_env_answers()
 {
    use crate::agents::account::{
        AccountProbe, AccountProbeError, ManagedLaunchState, file_mtime_ms,
    };
    use crate::agents::capabilities::AccountCapability;

    let alibaba_settings = |extra_env: &str| {
        format!(
            r#"{{
                "security": {{"auth": {{"selectedType": "openai"}}}},
                "model": {{"name": "qwen3-coder-plus"}},
                "modelProviders": {{
                    "openai": [{{
                        "id": "qwen3-coder-plus",
                        "baseUrl": "https://coding-intl.dashscope.aliyuncs.com/v1",
                        "envKey": "BAILIAN_CODING_PLAN_API_KEY"
                    }}]
                }},
                "env": {{{extra_env}}}
            }}"#
        )
    };

    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let settings_path = dir.path().join("settings.json");
    let dotenv_path = dir.path().join(".env");
    fs::write(
        &settings_path,
        alibaba_settings(
            r#""BAILIAN_CODING_PLAN_API_KEY": "secret", "QWEN_MODEL": "conflicting-model""#,
        ),
    )
    .unwrap();
    fs::write(&dotenv_path, "QWEN_MODEL=\n").unwrap();

    let env = BTreeMap::from([(
        "RIMZ_QWEN_SETTINGS".to_owned(),
        settings_path.display().to_string(),
    )]);
    let argv = vec!["qwen".to_owned(), "--model=qwen3-coder-plus".to_owned()];

    let bound_with_empty_dotenv =
        QwenAdapter.resolve_managed_launch(&work, &env, Some("qwen3-coder-plus"), &argv);
    let ManagedLaunchState::Bound(binding) = bound_with_empty_dotenv else {
        panic!(
            "empty QWEN_MODEL= in .env must stop config fallback, got {bound_with_empty_dotenv:?}"
        );
    };
    let expected_key = binding.account_key().to_owned();
    assert_eq!(expected_key.len(), 64);

    fs::remove_file(&dotenv_path).unwrap();
    assert_eq!(
        QwenAdapter.resolve_managed_launch(&work, &env, Some("qwen3-coder-plus"), &argv),
        ManagedLaunchState::Unresolved
    );

    fs::write(
        &settings_path,
        alibaba_settings(r#""BAILIAN_CODING_PLAN_API_KEY": "secret""#),
    )
    .unwrap();
    fs::write(&dotenv_path, "BAILIAN_CODING_PLAN_API_KEY=\n").unwrap();
    let settings_mtime = file_mtime_ms(&settings_path);
    match QwenAdapter.probe_account(&env) {
        AccountProbe::Found(account) => {
            assert_eq!(account.credentials_updated_at_ms, settings_mtime);
        }
        other => panic!("empty credential in .env must fall through to settings, got {other:?}"),
    }

    fs::write(&dotenv_path, "UNTERMINATED=\"quote\n").unwrap();
    let mut env_with_alibaba_key = env.clone();
    env_with_alibaba_key.insert(
        "BAILIAN_CODING_PLAN_API_KEY".to_owned(),
        "secret".to_owned(),
    );
    assert!(
        matches!(
            QwenAdapter.probe_account(&env_with_alibaba_key),
            AccountProbe::Found(_)
        ),
        "env credential must skip malformed .env"
    );
    assert!(
        matches!(
            QwenAdapter.probe_account(&env),
            AccountProbe::Unavailable(AccountProbeError::SourceUnavailable)
        ),
        "missing env credential must hit malformed .env"
    );

    fs::write(
        &settings_path,
        r#"{"security":{"auth":{"selectedType":"openai"}}}"#,
    )
    .unwrap();
    let mut env_with_openai = env.clone();
    env_with_openai.insert(
        "OPENAI_BASE_URL".to_owned(),
        "https://api.openai.com/v1".to_owned(),
    );
    env_with_openai.insert("OPENAI_API_KEY".to_owned(), "sk-test".to_owned());
    assert!(
        matches!(
            QwenAdapter.probe_account(&env_with_openai),
            AccountProbe::Found(_)
        ),
        "env config + credential must skip malformed .env"
    );
    env_with_openai.remove("OPENAI_BASE_URL");
    assert!(
        matches!(
            QwenAdapter.probe_account(&env_with_openai),
            AccountProbe::Unavailable(AccountProbeError::SourceUnavailable)
        ),
        "absent env config must hit malformed .env"
    );
}

#[test]
fn managed_launch_returns_unresolved_with_ancestor_project_settings() {
    use crate::agents::account::ManagedLaunchState;
    use crate::agents::capabilities::AccountCapability;

    let dir = tempfile::tempdir().unwrap();
    let user_home = dir.path().join("home");
    let user_settings = user_home.join(".qwen/settings.json");
    fs::create_dir_all(user_settings.parent().unwrap()).unwrap();
    fs::write(
        &user_settings,
        r#"{
            "security": {"auth": {"selectedType": "openai"}},
            "model": {"name": "qwen3-coder-plus"},
            "modelProviders": {
                "openai": [{
                    "id": "qwen3-coder-plus",
                    "baseUrl": "https://coding-intl.dashscope.aliyuncs.com/v1",
                    "envKey": "BAILIAN_CODING_PLAN_API_KEY"
                }]
            },
            "env": {"BAILIAN_CODING_PLAN_API_KEY": "stable-secret"}
        }"#,
    )
    .unwrap();

    let work_root = dir.path().join("workspace");
    let deep = work_root.join("nested/deep");
    fs::create_dir_all(&deep).unwrap();
    let home_sub = user_home.join("sub");
    fs::create_dir_all(&home_sub).unwrap();

    let env = BTreeMap::from([("HOME".to_owned(), user_home.display().to_string())]);
    let argv = vec!["qwen".to_owned(), "--model=qwen3-coder-plus".to_owned()];

    let from_settings =
        QwenAdapter.resolve_managed_launch(&deep, &env, Some("qwen3-coder-plus"), &argv);
    let ManagedLaunchState::Bound(settings_binding) = from_settings else {
        panic!("clean workspace must bind, got {from_settings:?}");
    };
    let mut env_secret = env.clone();
    env_secret.insert(
        "BAILIAN_CODING_PLAN_API_KEY".to_owned(),
        "stable-secret".to_owned(),
    );
    let ManagedLaunchState::Bound(env_binding) =
        QwenAdapter.resolve_managed_launch(&deep, &env_secret, Some("qwen3-coder-plus"), &argv)
    else {
        panic!("same secret in env must bind");
    };
    assert_eq!(settings_binding.account_key(), env_binding.account_key());

    assert!(matches!(
        QwenAdapter.resolve_managed_launch(&home_sub, &env, Some("qwen3-coder-plus"), &argv),
        ManagedLaunchState::Bound(_)
    ));

    let ancestor_settings = work_root.join(".qwen/settings.json");
    fs::create_dir_all(ancestor_settings.parent().unwrap()).unwrap();
    fs::write(&ancestor_settings, "{}").unwrap();
    assert_eq!(
        QwenAdapter.resolve_managed_launch(&deep, &env, Some("qwen3-coder-plus"), &argv),
        ManagedLaunchState::Unresolved
    );
}

#[test]
fn probe_account_reports_found_logged_out_and_unavailable() {
    use crate::agents::account::{AccountProbe, AccountProbeError};
    use crate::agents::capabilities::AccountCapability;

    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.json");
    let env = BTreeMap::from([(
        "RIMZ_QWEN_SETTINGS".to_owned(),
        settings.display().to_string(),
    )]);

    assert!(
        matches!(QwenAdapter.probe_account(&env), AccountProbe::LoggedOut),
        "missing settings must be LoggedOut"
    );

    fs::write(&settings, "{}").unwrap();
    assert!(
        matches!(QwenAdapter.probe_account(&env), AccountProbe::LoggedOut),
        "empty settings must be LoggedOut"
    );

    fs::write(&settings, "{not-json").unwrap();
    assert!(
        matches!(
            QwenAdapter.probe_account(&env),
            AccountProbe::Unavailable(AccountProbeError::SourceUnavailable)
        ),
        "malformed settings must be SourceUnavailable"
    );

    fs::write(
        &settings,
        r#"{
            "security": {"auth": {"selectedType": "openai"}},
            "model": {"name": "qwen3-coder-plus"},
            "modelProviders": {
                "openai": [{
                    "id": "qwen3-coder-plus",
                    "baseUrl": "https://coding-intl.dashscope.aliyuncs.com/v1",
                    "envKey": "BAILIAN_CODING_PLAN_API_KEY"
                }]
            },
            "env": {"BAILIAN_CODING_PLAN_API_KEY": "secret"}
        }"#,
    )
    .unwrap();
    match QwenAdapter.probe_account(&env) {
        AccountProbe::Found(account) => {
            assert_eq!(
                account.sub_provider.as_deref(),
                Some("Alibaba Coding Plan (International)")
            );
            assert_eq!(account.metered, Some(true));
            assert_eq!(account.plan, None);
            assert!(account.credentials_updated_at_ms.is_some());
        }
        other => panic!("expected Found, got {other:?}"),
    }
}

#[test]
fn user_prompt_submit_handles_absent_submitted_prompt() {
    let with_prompt_only = hook_lifecycle(
        &QwenAdapter,
        "UserPromptSubmit",
        &json!({"session_id": "s1", "prompt": "fix the parser"}),
    );
    assert_eq!(
        with_prompt_only.signal,
        LifecycleSignal::TurnStarted { turn_id: None }
    );
    assert_eq!(with_prompt_only.prompt.as_deref(), Some("fix the parser"));

    let with_neither = hook_lifecycle(
        &QwenAdapter,
        "UserPromptSubmit",
        &json!({"session_id": "s1"}),
    );
    assert_eq!(
        with_neither.signal,
        LifecycleSignal::TurnStarted { turn_id: None }
    );
    assert_eq!(with_neither.prompt, None);
}

#[test]
fn hook_path_strips_provider_decoration_from_model() {
    let decorated = hook_lifecycle(
        &QwenAdapter,
        "SessionStart",
        &json!({"session_id": "s1", "model": "[Alibaba] qwen3-coder-plus"}),
    );
    assert_eq!(decorated.launch.model.as_deref(), Some("qwen3-coder-plus"));

    let bracket_only = hook_lifecycle(
        &QwenAdapter,
        "SessionStart",
        &json!({"session_id": "s1", "model": "[Provider]   "}),
    );
    assert_eq!(bracket_only.launch.model.as_deref(), Some("[Provider]"));
}

#[test]
fn stop_failure_maps_every_error_variant_class_and_label() {
    let cases = [
        (
            Some("rate_limit"),
            TurnErrorClass::PausedRateLimit,
            TurnErrorClass::PausedRateLimit,
        ),
        (
            Some("server_error"),
            TurnErrorClass::PausedOverloaded,
            TurnErrorClass::PausedOverloaded,
        ),
        (
            Some("loop_detected"),
            TurnErrorClass::Failed,
            TurnErrorClass::Failed,
        ),
        (
            Some("authentication_failed"),
            TurnErrorClass::Failed,
            TurnErrorClass::PausedRateLimit,
        ),
        (
            Some("billing_error"),
            TurnErrorClass::Failed,
            TurnErrorClass::PausedRateLimit,
        ),
        (
            Some("invalid_request"),
            TurnErrorClass::Failed,
            TurnErrorClass::PausedRateLimit,
        ),
        (
            Some("max_output_tokens"),
            TurnErrorClass::Failed,
            TurnErrorClass::PausedRateLimit,
        ),
        (
            Some("unknown"),
            TurnErrorClass::Failed,
            TurnErrorClass::PausedRateLimit,
        ),
        (
            Some("future_error"),
            TurnErrorClass::Failed,
            TurnErrorClass::PausedRateLimit,
        ),
        (
            None,
            TurnErrorClass::Failed,
            TurnErrorClass::PausedRateLimit,
        ),
    ];

    for (code, plain_class, rate_text_class) in cases {
        let mut bare = json!({"session_id": "s1"});
        let mut generic = json!({"session_id": "s1", "last_assistant_message": "boom"});
        let mut rate_text =
            json!({"session_id": "s1", "last_assistant_message": "429 rate limit exceeded"});
        if let Some(code) = code {
            bare["error"] = json!(code);
            generic["error"] = json!(code);
            rate_text["error"] = json!(code);
        }

        let bare_err = hook_output(&QwenAdapter, "StopFailure", &bare)
            .turn_error()
            .cloned()
            .expect("bare turn error");
        assert_eq!(bare_err.class, plain_class, "bare code={code:?}");
        assert_eq!(bare_err.label, None, "bare code={code:?}");

        let generic_err = hook_output(&QwenAdapter, "StopFailure", &generic)
            .turn_error()
            .cloned()
            .expect("generic turn error");
        assert_eq!(generic_err.class, plain_class, "generic code={code:?}");
        assert_eq!(
            generic_err.label.as_deref(),
            Some("boom"),
            "generic code={code:?}"
        );

        let rate_err = hook_output(&QwenAdapter, "StopFailure", &rate_text)
            .turn_error()
            .cloned()
            .expect("rate text turn error");
        assert_eq!(rate_err.class, rate_text_class, "rate text code={code:?}");
        assert_eq!(
            rate_err.label.as_deref(),
            Some("429 rate limit exceeded"),
            "rate text code={code:?}"
        );
    }
}

#[test]
fn managed_launch_enforces_override_layers_and_stable_account_key_digest() {
    use crate::agents::account::{AccountProbe, AccountProbeError, ManagedLaunchState};
    use crate::agents::capabilities::AccountCapability;

    let settings_json = |endpoint: &str, env_key: &str, extra_env: &str| {
        format!(
            r#"{{
                "security": {{"auth": {{"selectedType": "openai"}}}},
                "model": {{"name": "qwen3-coder-plus"}},
                "modelProviders": {{
                    "openai": [{{
                        "id": "qwen3-coder-plus",
                        "baseUrl": "{endpoint}",
                        "envKey": "{env_key}"
                    }}]
                }},
                "env": {{{extra_env}}}
            }}"#
        )
    };

    let intl = "https://coding-intl.dashscope.aliyuncs.com/v1";
    let cn = "https://coding.dashscope.aliyuncs.com/v1";
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let settings_path = dir.path().join("settings.json");
    let dotenv_path = dir.path().join(".env");
    let base_env = BTreeMap::from([(
        "RIMZ_QWEN_SETTINGS".to_owned(),
        settings_path.display().to_string(),
    )]);
    let argv = vec!["qwen".to_owned(), "--model=qwen3-coder-plus".to_owned()];

    fs::write(
        &settings_path,
        settings_json(
            intl,
            "BAILIAN_CODING_PLAN_API_KEY",
            r#""BAILIAN_CODING_PLAN_API_KEY": "stable-secret""#,
        ),
    )
    .unwrap();
    let ManagedLaunchState::Bound(intl_settings) =
        QwenAdapter.resolve_managed_launch(&work, &base_env, Some("qwen3-coder-plus"), &argv)
    else {
        panic!("expected Bound for intl settings");
    };
    let intl_key = intl_settings.account_key().to_owned();

    fs::write(&dotenv_path, "BAILIAN_CODING_PLAN_API_KEY=stable-secret\n").unwrap();
    let ManagedLaunchState::Bound(intl_dotenv) =
        QwenAdapter.resolve_managed_launch(&work, &base_env, Some("qwen3-coder-plus"), &argv)
    else {
        panic!("expected Bound for intl dotenv");
    };
    assert_eq!(intl_dotenv.account_key(), intl_key);
    fs::remove_file(&dotenv_path).unwrap();

    let mut env_secret = base_env.clone();
    env_secret.insert(
        "BAILIAN_CODING_PLAN_API_KEY".to_owned(),
        "stable-secret".to_owned(),
    );
    let ManagedLaunchState::Bound(intl_env) =
        QwenAdapter.resolve_managed_launch(&work, &env_secret, Some("qwen3-coder-plus"), &argv)
    else {
        panic!("expected Bound for intl env");
    };
    assert_eq!(intl_env.account_key(), intl_key);

    fs::write(
        &settings_path,
        settings_json(
            cn,
            "BAILIAN_CODING_PLAN_API_KEY",
            r#""BAILIAN_CODING_PLAN_API_KEY": "stable-secret""#,
        ),
    )
    .unwrap();
    let ManagedLaunchState::Bound(cn_settings) =
        QwenAdapter.resolve_managed_launch(&work, &base_env, Some("qwen3-coder-plus"), &argv)
    else {
        panic!("expected Bound for cn settings");
    };
    let cn_key = cn_settings.account_key().to_owned();

    fs::write(
        &settings_path,
        settings_json(
            intl,
            "CUSTOM_CODING_KEY",
            r#""CUSTOM_CODING_KEY": "stable-secret""#,
        ),
    )
    .unwrap();
    let ManagedLaunchState::Bound(custom_settings) =
        QwenAdapter.resolve_managed_launch(&work, &base_env, Some("qwen3-coder-plus"), &argv)
    else {
        panic!("expected Bound for custom key settings");
    };
    let custom_key = custom_settings.account_key().to_owned();

    assert_eq!(
        (intl_key.as_str(), cn_key.as_str(), custom_key.as_str()),
        (
            "0adca2bce533daca547e66bc5ac80929da30c6f8ca5fb1c4f6bac4b182bcc781",
            "2f110cafdcc411ff0c7c7f1c62bae4dc34937d7c79749e8e83420feaa345f6a3",
            "e4a325189c5d116bf85ebe207c8b1d7feb32addc4816974db0b7f371bae72d2e",
        )
    );

    fs::write(
        &settings_path,
        settings_json(
            intl,
            "BAILIAN_CODING_PLAN_API_KEY",
            r#""BAILIAN_CODING_PLAN_API_KEY": "stable-secret""#,
        ),
    )
    .unwrap();

    for key in [
        "QWEN_CODE_SYSTEM_DEFAULTS_PATH",
        "QWEN_CODE_SYSTEM_SETTINGS_PATH",
        "OPENAI_BASE_URL",
        "ANTHROPIC_BASE_URL",
    ] {
        let mut override_env = base_env.clone();
        override_env.insert(key.to_owned(), "https://override.example".to_owned());
        assert_eq!(
            QwenAdapter.resolve_managed_launch(
                &work,
                &override_env,
                Some("qwen3-coder-plus"),
                &argv
            ),
            ManagedLaunchState::Unresolved,
            "env {key} must force Unresolved"
        );

        let mut blank_env = base_env.clone();
        blank_env.insert(key.to_owned(), "   ".to_owned());
        assert!(
            matches!(
                QwenAdapter.resolve_managed_launch(
                    &work,
                    &blank_env,
                    Some("qwen3-coder-plus"),
                    &argv
                ),
                ManagedLaunchState::Bound(_)
            ),
            "blank env {key} must not force Unresolved"
        );
    }

    fs::write(&dotenv_path, "ANTHROPIC_BASE_URL=https://proxy.example\n").unwrap();
    assert_eq!(
        QwenAdapter.resolve_managed_launch(&work, &base_env, Some("qwen3-coder-plus"), &argv),
        ManagedLaunchState::Unresolved
    );
    fs::remove_file(&dotenv_path).unwrap();

    for key in ["OPENAI_BASE_URL", "ANTHROPIC_BASE_URL"] {
        fs::write(
            &settings_path,
            settings_json(
                intl,
                "BAILIAN_CODING_PLAN_API_KEY",
                &format!(
                    r#""BAILIAN_CODING_PLAN_API_KEY": "stable-secret", "{key}": "https://proxy.example""#
                ),
            ),
        )
        .unwrap();
        assert_eq!(
            QwenAdapter.resolve_managed_launch(&work, &base_env, Some("qwen3-coder-plus"), &argv),
            ManagedLaunchState::Unresolved,
            "settings.env {key} must force Unresolved"
        );
    }

    fs::write(
        &settings_path,
        settings_json(
            intl,
            "BAILIAN_CODING_PLAN_API_KEY",
            r#""BAILIAN_CODING_PLAN_API_KEY": "stable-secret""#,
        ),
    )
    .unwrap();
    let mut conflicting_model = base_env.clone();
    conflicting_model.insert("OPENAI_MODEL".to_owned(), "other-model".to_owned());
    assert_eq!(
        QwenAdapter.resolve_managed_launch(
            &work,
            &conflicting_model,
            Some("qwen3-coder-plus"),
            &argv
        ),
        ManagedLaunchState::Unresolved
    );
    let mut matching_model = base_env.clone();
    matching_model.insert("OPENAI_MODEL".to_owned(), "qwen3-coder-plus".to_owned());
    assert!(matches!(
        QwenAdapter.resolve_managed_launch(&work, &matching_model, Some("qwen3-coder-plus"), &argv),
        ManagedLaunchState::Bound(_)
    ));

    fs::write(
        &settings_path,
        settings_json(
            intl,
            "BAILIAN_CODING_PLAN_API_KEY",
            r#""BAILIAN_CODING_PLAN_API_KEY": "$SECRET_REF""#,
        ),
    )
    .unwrap();
    assert_eq!(
        QwenAdapter.resolve_managed_launch(&work, &base_env, Some("qwen3-coder-plus"), &argv),
        ManagedLaunchState::Unresolved
    );
    assert!(matches!(
        QwenAdapter.probe_account(&base_env),
        AccountProbe::Unavailable(AccountProbeError::SourceUnavailable)
    ));

    fs::write(
        &settings_path,
        r#"{"security":{"auth":{"selectedType":"openai"}},"env":{"OPENAI_API_KEY":"sk-direct"}}"#,
    )
    .unwrap();
    assert!(matches!(
        QwenAdapter.probe_account(&base_env),
        AccountProbe::Found(_)
    ));
    assert_eq!(
        QwenAdapter.resolve_managed_launch(&work, &base_env, None, &["qwen".to_owned()]),
        ManagedLaunchState::Unresolved
    );
}

#[test]
fn decode_hook_skips_empty_context_observation_on_permission_mode_only_payloads() {
    let empty_ctx = hook_output(
        &QwenAdapter,
        "PreToolUse",
        &json!({
            "session_id": "s1",
            "permission_mode": "default",
            "tool_name": "read_file",
        }),
    );
    assert!(empty_ctx.observed_context().is_none());

    let session_start_with_string_model = hook_output(
        &QwenAdapter,
        "SessionStart",
        &json!({
            "session_id": "s1",
            "model": "qwen3-coder-plus",
            "permission_mode": "default",
        }),
    );
    assert!(session_start_with_string_model.observed_context().is_none());

    let with_statusline_window = hook_output(
        &QwenAdapter,
        "PreToolUse",
        &json!({
            "session_id": "s1",
            "permission_mode": "default",
            "context_window": {"current_usage": 1200},
        }),
    );
    assert!(with_statusline_window.observed_context().is_some());
}

#[test]
fn blank_subagent_model_and_agent_type_fall_back_to_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("projects/project-a");
    let transcript = project.join("chats/parent.jsonl");
    let meta = project.join("subagents/parent/agent-child.meta.json");
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    fs::create_dir_all(meta.parent().unwrap()).unwrap();
    fs::write(&transcript, "").unwrap();
    fs::write(
        &meta,
        r#"{
            "agentId":"child",
            "agentType":"explorer",
            "description":"Inspect code",
            "persistedCliFlags":{"model":"deepseek-v4-pro"}
        }"#,
    )
    .unwrap();

    for (blank_model, blank_type) in [("   ", "   "), ("", "")] {
        let observation = hook_lifecycle(
            &QwenAdapter,
            "SubagentStart",
            &json!({
                "session_id": "parent",
                "agent_id": "child",
                "model": blank_model,
                "agent_type": blank_type,
                "transcript_path": transcript,
            }),
        );
        assert_eq!(observation.launch.model.as_deref(), Some("deepseek-v4-pro"));
        assert_eq!(observation.task.as_deref(), Some("explorer"));
    }
}

#[test]
fn statusline_deserializes_null_and_coerced_context_window_fields_lossily() {
    let null_window = QwenAdapter
        .observe_context(
            "qwen",
            &json!({
                "session_id": "s1",
                "model": {"display_name": "[alibaba] qwen3-coder-plus"},
                "context_window": null,
            }),
        )
        .expect("null context_window must not discard payload")
        .context;
    assert_eq!(
        null_window.model_display_name.as_deref(),
        Some("qwen3-coder-plus")
    );
    assert!(null_window.tokens.is_none());

    let coerced = QwenAdapter
        .observe_context(
            "qwen",
            &json!({
                "session_id": "s1",
                "context_window": {
                    "context_window_size": "200000",
                    "used_percentage": "12.5",
                }
            }),
        )
        .expect("string window and percentage must parse")
        .context;
    let tokens = coerced.tokens.expect("tokens present");
    assert_eq!(tokens.context_window_size, Some(200_000));
    assert_eq!(
        tokens
            .reading()
            .and_then(|reading| reading.occupancy_percent()),
        Some(12.5)
    );

    for bad_size in [json!(1.5), json!(-1), json!("bad")] {
        let survived = QwenAdapter
            .observe_context(
                "qwen",
                &json!({
                    "session_id": "s1",
                    "model": {"display_name": "qwen3-coder-plus"},
                    "context_window": {
                        "context_window_size": bad_size,
                        "current_usage": 5000,
                    }
                }),
            )
            .expect("malformed context_window_size must not discard payload")
            .context;
        assert_eq!(
            survived.model_display_name.as_deref(),
            Some("qwen3-coder-plus")
        );
        let tokens = survived.tokens.expect("current_usage preserved");
        assert_eq!(tokens.context_window_size, None);
        assert_eq!(tokens.reading_tokens(), Some(5000));
    }
}
