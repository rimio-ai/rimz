use serde_json::json;

use super::*;

#[test]
fn outdated_files_compare_only_owned_json() {
    crate::agents::testkit::outdated_json_source(
        &install::MANAGED_SOURCE,
        GROK_HOOKS,
        crate::agents::managed_json_hooks::SyncEncoding::None,
        None,
    );
}

use crate::agents::testkit::{hook_lifecycle, hook_observation, hook_output, hook_signal};
use crate::agents::{AgentHookClass, ClassificationSample, ClassifiedHook};

#[test]
fn named_login_scopes_spending_and_session_transcripts() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let named = temp.path().join("work");
    let native_usage = home.join(".grok/agent-host/sessions/shared-session/usage.json");
    let named_usage = named.join("agent-host/sessions/shared-session/usage.json");
    let native_transcript = home.join(
        ".grok/agent-host/projects/proj/agent-transcripts/shared-session/shared-session.jsonl",
    );
    let named_transcript = named
        .join("agent-host/projects/proj/agent-transcripts/shared-session/shared-session.jsonl");
    let subagent_transcript = named.join(
        "agent-host/projects/proj/agent-transcripts/shared-session/subagents/child-1/child-1.jsonl",
    );
    for path in [
        &native_usage,
        &named_usage,
        &native_transcript,
        &named_transcript,
        &subagent_transcript,
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    let ambient = BTreeMap::from([("HOME".to_owned(), home.to_string_lossy().into_owned())]);
    let login_env = crate::agents::ProviderLogin::named(
        crate::ids::AgentKind::new_unchecked("grok"),
        "work".parse().unwrap(),
        named.clone(),
    )
    .unwrap()
    .env(&ambient);
    let spend_files = GrokAdapter
        .spending_sources(&login_env)
        .into_iter()
        .flat_map(|source| source.complete_files())
        .collect::<Vec<_>>();
    assert_eq!(spend_files, vec![named_usage.clone()]);
    let canonical_named = named_transcript.canonicalize().unwrap();
    assert_eq!(
        GrokAdapter.session_transcript("shared-session", Some(&native_transcript), &login_env),
        Some(canonical_named.clone()),
    );
    assert_eq!(
        GrokAdapter.session_spend_transcripts(
            "shared-session",
            Some(&named_transcript),
            &login_env
        ),
        vec![named_usage.clone()],
    );
    assert_eq!(
        GrokAdapter.session_spend_transcripts("missing-usage", Some(&named_transcript), &login_env),
        Vec::<PathBuf>::new(),
    );
    let fallback_transcript = named
        .join("agent-host/projects/proj/agent-transcripts/transcript-only/transcript-only.jsonl");
    std::fs::create_dir_all(fallback_transcript.parent().unwrap()).unwrap();
    std::fs::write(&fallback_transcript, "").unwrap();
    assert_eq!(
        GrokAdapter.session_spend_transcripts(
            "transcript-only",
            Some(&fallback_transcript),
            &login_env
        ),
        vec![fallback_transcript.canonicalize().unwrap()],
    );
    let pricing = temp.path().join("pricing.v1.sqlite");
    for (current, prior) in [
        (Some(&named_transcript), None),
        (None, Some(&named_transcript)),
    ] {
        let ctx = LocalContextRefreshCtx {
            open_permission_since: None,
            prior_permission_settle: None,
            login_env: &login_env,
            agent_id: "shared-session",
            model_hint: None,
            prior_session_name: None,
            prior_model_display_name: None,
            current_transcript_path: current.and_then(|path| path.to_str()),
            prior_transcript_path: prior.and_then(|path| path.to_str()),
            prior_transcript_stat: None,
            prior_spend_fold: None,
            prior_model_context_limits_key: None,
            shared_pricing_cache_path: &pricing,
        };
        assert_eq!(
            GrokAdapter
                .local_context_refresh(RefreshTrigger::Tick, &ctx)
                .unwrap()
                .transcript_path,
            Some(canonical_named.to_string_lossy().into_owned()),
        );
    }
}

#[test]
fn login_home_auth_file_decides_account() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("auth.json"),
        r#"{"work":{"auth_mode":"oidc","key":"token","user_id":"work-user"}}"#,
    )
    .unwrap();
    let env = BTreeMap::from([(
        "GROK_HOME".to_owned(),
        temp.path().to_string_lossy().into_owned(),
    )]);
    let crate::agents::account::AccountProbe::Found(account) = GrokAdapter.probe_account(&env)
    else {
        panic!("login's auth file must be used");
    };
    assert_eq!(account.account_id.as_deref(), Some("work-user"));
}

#[test]
fn login_auth_path_overrides_home_auth_file() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("auth.json"), "malformed").unwrap();
    let path = temp.path().join("override.json");
    std::fs::write(
        &path,
        r#"{"work":{"auth_mode":"external","key":"token","user_id":"override-user"}}"#,
    )
    .unwrap();
    let env = BTreeMap::from([
        (
            "GROK_HOME".to_owned(),
            temp.path().to_string_lossy().into_owned(),
        ),
        (
            "GROK_AUTH_PATH".to_owned(),
            path.to_string_lossy().into_owned(),
        ),
    ]);
    let crate::agents::account::AccountProbe::Found(account) = GrokAdapter.probe_account(&env)
    else {
        panic!("login's auth path must win");
    };
    assert_eq!(account.account_id.as_deref(), Some("override-user"));
}

#[test]
fn login_api_keys_count_without_an_auth_file() {
    for key in ["XAI_API_KEY", "GROK_CODE_XAI_API_KEY"] {
        let env = BTreeMap::from([(key.to_owned(), "login-key".to_owned())]);
        let crate::agents::account::AccountProbe::Found(account) = GrokAdapter.probe_account(&env)
        else {
            panic!("{key} in the login env must count");
        };
        assert_eq!(account.plan.as_deref(), Some("API key"));
    }
}

#[test]
fn login_flag_disables_stored_and_environment_api_keys() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("auth.json"),
        r#"{"work":{"auth_mode":"api_key","key":"token"}}"#,
    )
    .unwrap();
    let mut env = BTreeMap::from([
        (
            "GROK_HOME".to_owned(),
            temp.path().to_string_lossy().into_owned(),
        ),
        ("XAI_API_KEY".to_owned(), "login-key".to_owned()),
    ]);
    assert!(matches!(
        GrokAdapter.probe_account(&env),
        crate::agents::account::AccountProbe::Found(_)
    ));
    env.insert("GROK_DISABLE_API_KEY_AUTH".to_owned(), " true ".to_owned());
    assert!(matches!(
        GrokAdapter.probe_account(&env),
        crate::agents::account::AccountProbe::LoggedOut
    ));
}

#[test]
fn native_hook_envelope_recognition_is_owned_by_grok() {
    let dual_key_2_0_6 = json!({
        "hookEventName": "post_tool_use",
        "hook_event_name": "PostToolUse",
        "sessionId": "cbbb9a59-92f4-4e85-9565-14744f7c009d",
        "session_id": "cbbb9a59-92f4-4e85-9565-14744f7c009d",
        "cwd": "/workspace/project",
        "workspaceRoot": "/workspace/project",
        "timestamp": "2026-12-01T23:25:42.137939725+00:00",
        "permissionMode": "auto",
        "permission_mode": "auto",
        "toolName": "read_file",
        "tool_name": "read_file",
        "toolUseId": "call-1\nline-2",
        "tool_use_id": "call-1\nline-2"
    });
    for definition in crate::agents::registry::all_definitions() {
        let is_grok = definition.spec().kind == "grok";
        assert_eq!(definition.recognizes_hook_payload(&dual_key_2_0_6), is_grok);
        assert_eq!(
            definition.is_foreign_hook_payload(&dual_key_2_0_6),
            !is_grok
        );
        for payload in [
            json!({"hookEventName":"session_start"}),
            json!({"workspaceRoot":"/project"}),
            json!({"hook_event_name":"SessionStart", "cwd":"/project"}),
        ] {
            assert!(!definition.recognizes_hook_payload(&payload));
            assert!(!definition.is_foreign_hook_payload(&payload));
        }
    }

    let decoded = GrokAdapter
        .decode_hook("PostToolUse", &dual_key_2_0_6, &BTreeMap::new())
        .unwrap();
    let obs = decoded.lifecycle().expect("dual-key PostToolUse decodes");
    assert_eq!(
        obs.agent_id.as_deref(),
        Some("cbbb9a59-92f4-4e85-9565-14744f7c009d")
    );
    assert_eq!(
        obs.signal,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: Some("read_file".to_owned()),
            native_key: Some("call-1\nline-2".to_owned()),
            turn_id: None,
        }
    );

    let dual_stop = json!({
        "hookEventName": "stop",
        "hook_event_name": "Stop",
        "sessionId": "cbbb9a59-92f4-4e85-9565-14744f7c009d",
        "session_id": "cbbb9a59-92f4-4e85-9565-14744f7c009d",
        "cwd": "/workspace/project",
        "workspaceRoot": "/workspace/project",
        "timestamp": "2026-12-01T23:25:17.422011059+00:00",
        "promptId": "7ac3d6cf-58f0-4206-9b4f-12915a8c35a0",
        "permissionMode": "auto",
        "permission_mode": "auto",
        "reason": "end_turn",
        "stopHookActive": false,
        "stop_hook_active": false,
        "lastAssistantMessage": "ok",
        "last_assistant_message": "ok"
    });
    let stop_decoded = GrokAdapter
        .decode_hook("Stop", &dual_stop, &BTreeMap::new())
        .unwrap();
    assert_eq!(stop_decoded.final_message(), Some("ok"));
    assert_eq!(
        stop_decoded.lifecycle().map(|obs| &obs.signal),
        Some(&LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: Some("7ac3d6cf-58f0-4206-9b4f-12915a8c35a0".to_owned()),
        })
    );
}

#[test]
fn deadline_context_reply_matches_native_post_tool_contract() {
    let (post, other) = crate::agents::testkit::deadline_context_replies("grok", "PostToolUse");
    insta::assert_json_snapshot!(post, @r#"
    {
      "hookSpecificOutput": {
        "additionalContext": "deadline context"
      }
    }
    "#);
    insta::assert_json_snapshot!(other, @"null");
}

pub(super) fn classification_corpus() -> Vec<ClassificationSample> {
    let mut samples = crate::agents::hook_types::catalog_classification_corpus(GROK_HOOKS);
    samples.extend([
        sample(
            "Notification",
            json!({"sessionId":"s1", "notificationType":"idle_prompt", "timestamp":"2026-01-01T00:00:00Z"}),
            AgentHookClass::Lifecycle,
            None,
            "Notification",
        ),
        sample(
            "notification",
            json!({"notificationType":"permission_prompt","message":"Plan approval requested"}),
            AgentHookClass::AwaitingUser,
            Some(AskKind::PlanApproval),
            "Notification",
        ),
        sample(
            "notification",
            json!({"notificationType":"permission_prompt","message":"Diff review requested"}),
            AgentHookClass::AwaitingUser,
            Some(AskKind::DiffReview),
            "Notification",
        ),
        sample(
            "notification",
            json!({"notificationType":"elicitation_dialog","message":"User question requested"}),
            AgentHookClass::AwaitingUser,
            Some(AskKind::Question),
            "Notification",
        ),
        sample(
            "notification",
            json!({"notificationType":"permission_prompt","message":"Tool Permission Requested"}),
            AgentHookClass::Lifecycle,
            None,
            "Notification",
        ),
        sample(
            "Notification",
            json!({"notificationType":"permission_prompt","message":"","title":"Tool permission requested"}),
            AgentHookClass::AwaitingUser,
            Some(AskKind::Permission),
            "Notification",
        ),
        sample(
            "notification",
            json!({"notificationType":"permission_prompt","message":"   ","title":"Plan approval requested"}),
            AgentHookClass::AwaitingUser,
            Some(AskKind::PlanApproval),
            "Notification",
        ),
        sample(
            "postToolUse",
            json!({"toolName":"run_terminal_command"}),
            AgentHookClass::Lifecycle,
            None,
            "PostToolUse",
        ),
        sample(
            "session_start",
            json!({"sessionId":"s1"}),
            AgentHookClass::Lifecycle,
            None,
            "SessionStart",
        ),
        sample(
            "Stop",
            json!({
                "sessionId": "s1",
                "reason": "end_turn",
                "backgroundTasks": [
                    {"id": "850345", "type": "shell", "status": "running", "description": "probe sleep"}
                ],
                "sessionCrons": []
            }),
            AgentHookClass::Lifecycle,
            None,
            "Stop",
        ),
        sample(
            "Notification",
            json!({
                "sessionId": "s1",
                "notificationType": "task_complete",
                "message": "Background task completed: 850345"
            }),
            AgentHookClass::Lifecycle,
            None,
            "Notification",
        ),
        sample(
            "Stop",
            json!({
                "sessionId": "s1",
                "reason": "end_turn",
                "backgroundTasks": [],
                "sessionCrons": []
            }),
            AgentHookClass::Lifecycle,
            None,
            "Stop",
        ),
    ]);
    samples
}

fn sample(
    event_name: &'static str,
    payload: Value,
    class: AgentHookClass,
    ask_kind: Option<AskKind>,
    canonical: &str,
) -> ClassificationSample {
    ClassificationSample {
        event_name,
        payload,
        expected: ClassifiedHook {
            class,
            ask_kind,
            event_name: canonical.to_owned(),
        },
    }
}

#[test]
fn launch_passes_prompts_positionally_after_double_dash() {
    let adapter = GrokAdapter;
    assert_eq!(
        adapter.launch_command(&[], None),
        Some(vec!["grok".to_owned()])
    );
    assert_eq!(
        adapter.launch_command(&[], Some("")),
        Some(vec!["grok".to_owned()])
    );
    assert_eq!(
        adapter.launch_command(&["--model".to_owned(), "grok-4.7".to_owned()], Some("ping")),
        Some(vec![
            "grok".to_owned(),
            "--model".to_owned(),
            "grok-4.7".to_owned(),
            "--".to_owned(),
            "ping".to_owned(),
        ])
    );
    assert_eq!(
        adapter.launch_command(&[], Some("-inspect probe")),
        Some(vec![
            "grok".to_owned(),
            "--".to_owned(),
            "-inspect probe".to_owned(),
        ])
    );
    assert_eq!(
        adapter.launch_command(&[], Some("version")),
        Some(vec![
            "grok".to_owned(),
            "--".to_owned(),
            "version".to_owned(),
        ])
    );
    assert_eq!(
        adapter.resume_command("session-1", Path::new("/tmp")),
        Some(vec![
            "grok".to_owned(),
            "--resume".to_owned(),
            "session-1".to_owned(),
        ])
    );
    let id = "3b129972-4ff9-46dc-9539-aef06169231b";
    for flags in [
        format!("-r {id}"),
        format!("--resume {id}"),
        format!("--resume={id}"),
    ] {
        assert_eq!(
            resumed_session_id(&format!("/usr/local/bin/grok {flags}")).as_deref(),
            Some(id)
        );
    }
    for flags in [
        "--resume",
        "--resume --yolo",
        "--resume \"my title\"",
        "--resume=my-title",
    ] {
        assert!(resumed_session_id(&format!("grok {flags}")).is_none());
    }
    for command in [
        format!("grok --resume {id} --fork-session"),
        format!("grok --fork-session --resume={id}"),
        format!("other --resume {id}"),
    ] {
        assert!(resumed_session_id(&command).is_none());
    }
}

#[test]
fn lifecycle_maps_exact_asks_and_ignores_shutdown() {
    let adapter = GrokAdapter;
    let ask = hook_lifecycle(
        &adapter,
        "Notification",
        &json!({
            "sessionId":"s1",
            "notificationType":"permission_prompt",
            "message":"Plan approval requested"
        }),
    );
    assert!(matches!(
        ask.signal,
        LifecycleSignal::AwaitingInput {
            kind: AskKind::PlanApproval,
            ..
        }
    ));
    assert!(
        hook_observation(
            &adapter,
            "Stop",
            &json!({"sessionId":"s1","reason":"shutdown"})
        )
        .is_none()
    );
    assert!(hook_observation(&adapter, "SubagentStart", &json!({"sessionId":"s1"})).is_none());
    let decoded = hook_output(&adapter, "permission_denied", &json!({}));
    assert_eq!(decoded.class(), AgentHookClass::Unknown);
    assert_eq!(decoded.ask_kind(), None);
    assert_eq!(decoded.event_name(), "PermissionDenied");
    assert_eq!(
        hook_output(&adapter, "future_event", &json!({})).event_name(),
        "FutureEvent"
    );
}

#[test]
fn permission_prompt_decodes_verbatim_2_0_15_granted_mode_and_keeps_prompt_id_key() {
    use crate::agents::PermissionMode;

    let adapter = GrokAdapter;

    let auto_payload = json!({
        "hookEventName": "notification",
        "sessionId": "467a33ff-2616-4c7e-a2e0-d69df1408811",
        "cwd": "/tmp/gkp/work",
        "workspaceRoot": "/tmp/gkp/work",
        "timestamp": "2026-12-10T07:13:51.139617984+00:00",
        "transcriptPath": "/tmp/gkp/home/.grok/agent-host/projects/tmp-gkp-work/agent-transcripts/467a33ff-2616-4c7e-a2e0-d69df1408811/467a33ff-2616-4c7e-a2e0-d69df1408811.jsonl",
        "promptId": "f5ece7fc-e4a8-4911-974c-fcac9c71e156",
        "permissionMode": "auto",
        "notificationType": "permission_prompt",
        "message": "Tool permission requested",
        "level": "info",
        "hook_event_name": "Notification",
        "session_id": "467a33ff-2616-4c7e-a2e0-d69df1408811",
        "transcript_path": "/tmp/gkp/home/.grok/agent-host/projects/tmp-gkp-work/agent-transcripts/467a33ff-2616-4c7e-a2e0-d69df1408811/467a33ff-2616-4c7e-a2e0-d69df1408811.jsonl",
        "permission_mode": "auto",
        "notification_type": "permission_prompt"
    });
    assert_eq!(
        hook_signal(&adapter, "Notification", &auto_payload),
        LifecycleSignal::AwaitingInput {
            kind: AskKind::Permission,
            ask_id: None,
            detail: Some("Tool permission requested".to_owned()),
            extra_questions: 0,
            native_key: Some("f5ece7fc-e4a8-4911-974c-fcac9c71e156".to_owned()),
            granted_mode: Some(PermissionMode::Auto),
            permission_tool: None,
            plan_excerpt: None,
        }
    );

    let ask_payload = json!({
        "hookEventName": "notification",
        "sessionId": "8ebc6eee-e6fc-49f2-b086-7bf0772d63a0",
        "cwd": "/tmp/gkp/work",
        "workspaceRoot": "/tmp/gkp/work",
        "timestamp": "2026-12-10T07:17:37.890365534+00:00",
        "transcriptPath": "/tmp/gkp/home/.grok/agent-host/projects/tmp-gkp-work/agent-transcripts/8ebc6eee-e6fc-49f2-b086-7bf0772d63a0/8ebc6eee-e6fc-49f2-b086-7bf0772d63a0.jsonl",
        "promptId": "1036696c-2e7b-4e21-a9a0-ca0df46047bd",
        "permissionMode": "default",
        "notificationType": "permission_prompt",
        "message": "Tool permission requested",
        "level": "info",
        "hook_event_name": "Notification",
        "session_id": "8ebc6eee-e6fc-49f2-b086-7bf0772d63a0",
        "transcript_path": "/tmp/gkp/home/.grok/agent-host/projects/tmp-gkp-work/agent-transcripts/8ebc6eee-e6fc-49f2-b086-7bf0772d63a0/8ebc6eee-e6fc-49f2-b086-7bf0772d63a0.jsonl",
        "permission_mode": "default",
        "notification_type": "permission_prompt"
    });
    assert_eq!(
        hook_signal(&adapter, "Notification", &ask_payload),
        LifecycleSignal::AwaitingInput {
            kind: AskKind::Permission,
            ask_id: None,
            detail: Some("Tool permission requested".to_owned()),
            extra_questions: 0,
            native_key: Some("1036696c-2e7b-4e21-a9a0-ca0df46047bd".to_owned()),
            granted_mode: Some(PermissionMode::Ask),
            permission_tool: None,
            plan_excerpt: None,
        }
    );

    for (raw, expected) in [
        (json!("auto"), Some(PermissionMode::Auto)),
        (json!("  auto  "), Some(PermissionMode::Auto)),
        (json!("default"), Some(PermissionMode::Ask)),
        (json!("plan"), Some(PermissionMode::Plan)),
        (json!("bypassPermissions"), Some(PermissionMode::Yolo)),
        (json!("acceptEdits"), None),
        (json!("dontAsk"), None),
        (json!(""), None),
        (json!("unknown"), None),
        (json!(null), None),
        (json!(42), None),
    ] {
        let payload = json!({
            "sessionId": "s1",
            "promptId": "p1",
            "permissionMode": raw,
            "permission_mode": raw,
            "notificationType": "permission_prompt",
            "message": "Tool permission requested"
        });
        assert_eq!(
            hook_signal(&adapter, "Notification", &payload),
            LifecycleSignal::AwaitingInput {
                kind: AskKind::Permission,
                ask_id: None,
                detail: Some("Tool permission requested".to_owned()),
                extra_questions: 0,
                native_key: Some("p1".to_owned()),
                granted_mode: expected,
                permission_tool: None,
                plan_excerpt: None,
            },
            "permissionMode={raw}"
        );
    }

    assert_eq!(
        hook_signal(
            &adapter,
            "Notification",
            &json!({
                "sessionId": "s1",
                "promptId": "p1",
                "notificationType": "permission_prompt",
                "message": "Tool permission requested"
            })
        ),
        LifecycleSignal::AwaitingInput {
            kind: AskKind::Permission,
            ask_id: None,
            detail: Some("Tool permission requested".to_owned()),
            extra_questions: 0,
            native_key: Some("p1".to_owned()),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        }
    );

    assert_eq!(
        hook_signal(
            &adapter,
            "Notification",
            &json!({
                "sessionId": "s1",
                "permissionMode": "auto",
                "notificationType": "permission_prompt",
                "message": "Tool permission requested"
            })
        ),
        LifecycleSignal::AwaitingInput {
            kind: AskKind::Permission,
            ask_id: None,
            detail: Some("Tool permission requested".to_owned()),
            extra_questions: 0,
            native_key: None,
            granted_mode: Some(PermissionMode::Auto),
            permission_tool: None,
            plan_excerpt: None,
        }
    );

    for (notif_type, message, expected_kind) in [
        (
            "permission_prompt",
            "Diff review requested",
            AskKind::DiffReview,
        ),
        (
            "permission_prompt",
            "Plan approval requested",
            AskKind::PlanApproval,
        ),
        (
            "elicitation_dialog",
            "User question requested",
            AskKind::Question,
        ),
    ] {
        let payload = json!({
            "sessionId": "s1",
            "promptId": "p-other",
            "permissionMode": "auto",
            "permission_mode": "auto",
            "notificationType": notif_type,
            "message": message
        });
        let output = hook_output(&adapter, "Notification", &payload);
        assert_eq!(output.class(), AgentHookClass::AwaitingUser, "{message}");
        assert_eq!(output.ask_kind(), Some(expected_kind), "{message}");
        assert_eq!(
            hook_signal(&adapter, "Notification", &payload),
            LifecycleSignal::AwaitingInput {
                kind: expected_kind,
                ask_id: None,
                detail: Some(message.to_owned()),
                extra_questions: 0,
                native_key: Some("p-other".to_owned()),
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            },
            "{message}"
        );
    }
}

#[test]
fn keyed_permission_ask_ignores_sibling_tools_and_closes_at_turn_boundary() {
    use crate::agents::AgentStatus;
    use crate::agents::lifecycle::{LifecycleState, PriorTurnIds, TurnPhase, step};

    let adapter = GrokAdapter;
    let prompt_id = "f5ece7fc-e4a8-4911-974c-fcac9c71e156";
    let blocked_call =
        "call-f61d1ad6-7879-4403-8162-d4fec383f099-0\nfc_1035e20e-e03b-974d-8179-7e0e631c45bf_0";
    let sibling_call =
        "call-204fb139-5c25-4e44-9a2d-ca73b0efc4f2-1\nfc_e9f7675b-13d0-4b9d-95bf-9d4589ea3556_0";

    let start = hook_signal(
        &adapter,
        "UserPromptSubmit",
        &json!({
            "sessionId": "s1",
            "promptId": prompt_id,
            "permissionMode": "auto",
            "permission_mode": "auto",
            "prompt": "echo probe >> ~/.zshrc"
        }),
    );
    let t1 = step(None, None, PriorTurnIds::default(), &start);
    assert_eq!(t1.next.status, AgentStatus::Running);

    let blocked = hook_signal(
        &adapter,
        "PostToolUseFailure",
        &json!({
            "sessionId": "s1",
            "permissionMode": "auto",
            "permission_mode": "auto",
            "toolName": "run_terminal_command",
            "toolUseId": blocked_call,
            "error": "Auto-review blocked this autonomous tool call."
        }),
    );
    let ids = PriorTurnIds {
        started: Some(prompt_id),
        superseded: None,
        closed: None,
    };
    let t2 = step(Some(&t1.next), None, ids, &blocked);
    assert_eq!(t2.next.status, AgentStatus::Running);
    assert!(!t2.waiting_cleared);

    let prompt = hook_signal(
        &adapter,
        "Notification",
        &json!({
            "sessionId": "s1",
            "promptId": prompt_id,
            "permissionMode": "auto",
            "permission_mode": "auto",
            "notificationType": "permission_prompt",
            "message": "Tool permission requested"
        }),
    );
    let open_key = match &prompt {
        LifecycleSignal::AwaitingInput { native_key, .. } => native_key.as_deref(),
        other => panic!("expected AwaitingInput, got {other:?}"),
    };
    assert_eq!(open_key, Some(prompt_id));
    let t3 = step(Some(&t2.next), None, ids, &prompt);
    assert_eq!(t3.next.status, AgentStatus::Waiting);

    let sibling_post = hook_signal(
        &adapter,
        "PostToolUse",
        &json!({
            "sessionId": "s1",
            "permissionMode": "auto",
            "permission_mode": "auto",
            "toolName": "run_terminal_command",
            "toolUseId": sibling_call
        }),
    );
    for (label, sig) in [
        ("PostToolUse with toolUseId", sibling_post.clone()),
        (
            "PostToolUseFailure with toolUseId",
            hook_signal(
                &adapter,
                "PostToolUseFailure",
                &json!({
                    "sessionId": "s1",
                    "toolName": "run_terminal_command",
                    "toolUseId": sibling_call,
                    "error": "command failed"
                }),
            ),
        ),
        (
            "PostToolUse without toolUseId",
            hook_signal(
                &adapter,
                "PostToolUse",
                &json!({
                    "sessionId": "s1",
                    "toolName": "read_file"
                }),
            ),
        ),
        (
            "Stop parked on background work",
            hook_signal(
                &adapter,
                "Stop",
                &json!({
                    "sessionId": "s1",
                    "promptId": prompt_id,
                    "reason": "end_turn",
                    "backgroundTasks": [{"id": "bg-1", "type": "shell", "status": "running"}]
                }),
            ),
        ),
    ] {
        let tr = step(Some(&t3.next), open_key, ids, &sig);
        assert_eq!(tr.next.status, AgentStatus::Waiting, "{label}");
        assert!(!tr.waiting_cleared, "{label} must leave keyed ask open");
    }

    let waiting = LifecycleState {
        status: AgentStatus::Waiting,
        phase: TurnPhase::Idle,
        compacting: false,
    };
    for (event, payload, expected_status) in [
        (
            "Stop",
            json!({
                "sessionId": "s1",
                "promptId": prompt_id,
                "reason": "end_turn"
            }),
            AgentStatus::Success,
        ),
        (
            "StopCancelled",
            json!({
                "sessionId": "s1",
                "promptId": prompt_id,
                "reason": "permission_rejected",
                "cancelledBy": "user"
            }),
            AgentStatus::Idle,
        ),
        (
            "StopFailure",
            json!({
                "sessionId": "s1",
                "promptId": prompt_id,
                "error": "server_error"
            }),
            AgentStatus::Failed,
        ),
    ] {
        let sig = hook_signal(&adapter, event, &payload);
        let tr = step(Some(&waiting), open_key, ids, &sig);
        assert_eq!(tr.next.status, expected_status, "{event}");
        assert!(tr.waiting_cleared, "{event} must clear waiting");
    }

    for (notif_type, message) in [
        ("permission_prompt", "Diff review requested"),
        ("permission_prompt", "Plan approval requested"),
        ("elicitation_dialog", "User question requested"),
    ] {
        let ask = hook_signal(
            &adapter,
            "Notification",
            &json!({
                "sessionId": "s1",
                "promptId": prompt_id,
                "notificationType": notif_type,
                "message": message
            }),
        );
        let keyed = match &ask {
            LifecycleSignal::AwaitingInput { native_key, .. } => native_key.as_deref(),
            other => panic!("expected AwaitingInput, got {other:?}"),
        };
        assert_eq!(keyed, Some(prompt_id), "{message}");
        let tr = step(Some(&waiting), keyed, ids, &sibling_post);
        assert_eq!(tr.next.status, AgentStatus::Waiting, "{message}");
        assert!(!tr.waiting_cleared, "{message}");
    }
}

#[test]
fn turn_end_reports_settle_the_turn_through_the_state_machine() {
    use crate::agents::AgentStatus;
    use crate::agents::lifecycle::{LifecycleState, PriorTurnIds, TurnPhase, step};

    let adapter = GrokAdapter;
    let running = LifecycleState {
        status: AgentStatus::Running,
        phase: TurnPhase::Reasoning,
        compacting: false,
    };
    for (event, payload, status) in [
        (
            "stop",
            json!({"sessionId":"s1","reason":"end_turn","lastAssistantMessage":"done"}),
            AgentStatus::Success,
        ),
        (
            "stop_failure",
            json!({"sessionId":"s1","error":"invalid_request","errorDetails":"HTTP 400"}),
            AgentStatus::Failed,
        ),
        (
            "stop_cancelled",
            json!({"sessionId":"s1","reason":"user_interrupt","cancelledBy":"user"}),
            AgentStatus::Idle,
        ),
        (
            "stop_cancelled",
            json!({"sessionId":"s1","reason":"max_turns","cancelledBy":"runtime"}),
            AgentStatus::Idle,
        ),
    ] {
        let signal = hook_signal(&adapter, event, &payload);
        assert_eq!(
            step(Some(&running), None, PriorTurnIds::default(), &signal)
                .next
                .status,
            status,
            "{event} {payload}"
        );
    }

    let prompt = |event, payload: Value| hook_signal(&adapter, event, &payload);
    assert_eq!(
        prompt(
            "UserPromptSubmit",
            json!({"sessionId":"s1","promptId":"p2","prompt":"next"})
        ),
        LifecycleSignal::TurnStarted {
            turn_id: Some("p2".to_owned())
        }
    );
    for (event, payload) in [
        (
            "Stop",
            json!({"sessionId":"s1","promptId":"p1","reason":"end_turn"}),
        ),
        (
            "StopFailure",
            json!({"sessionId":"s1","promptId":"p1","error":"unknown"}),
        ),
        (
            "StopCancelled",
            json!({"sessionId":"s1","promptId":"p1","reason":"user_interrupt"}),
        ),
    ] {
        let late = prompt(event, payload);
        let ids = PriorTurnIds {
            started: Some("p2"),
            superseded: Some("p1"),
            closed: None,
        };
        assert_eq!(
            step(Some(&running), None, ids, &late).next,
            running,
            "{event} for p1 after p2 started: {late:?}"
        );
    }

    let failure = hook_output(
        &adapter,
        "StopFailure",
        &json!({"sessionId":"s1","error":"rate_limit","errorDetails":"HTTP 429","lastAssistantMessage":"partial"}),
    );
    let error = failure.turn_error().cloned().unwrap();
    assert_eq!(error.class, TurnErrorClass::PausedRateLimit);
    assert_eq!(error.label.as_deref(), Some("HTTP 429"));
    assert_eq!(failure.final_message(), Some("partial"));
    assert_eq!(
        hook_output(
            &adapter,
            "StopFailure",
            &json!({"sessionId":"s1","error":"server_error"})
        )
        .turn_error()
        .map(|error| error.class),
        Some(TurnErrorClass::PausedOverloaded)
    );
    assert_eq!(
        hook_output(
            &adapter,
            "Stop",
            &json!({"sessionId":"s1","reason":"end_turn","lastAssistantMessage":"  done  "})
        )
        .final_message(),
        Some("done")
    );
    assert!(
        hook_observation(
            &adapter,
            "Stop",
            &json!({"sessionId":"s1","reason":"channel_closed","stopHookActive":false})
        )
        .is_none()
    );
}

#[test]
fn stop_failure_blank_error_details_falls_back_to_error_and_trims_verdict() {
    let adapter = GrokAdapter;

    let rate_limit = hook_output(
        &adapter,
        "StopFailure",
        &json!({"sessionId":"s1","error":"rate_limit","errorDetails":"   "}),
    );
    let err = rate_limit.turn_error().cloned().unwrap();
    assert_eq!(err.label.as_deref(), Some("rate_limit"));
    assert_eq!(err.class, TurnErrorClass::PausedRateLimit);

    let overloaded = hook_output(
        &adapter,
        "StopFailure",
        &json!({"sessionId":"s1","error":"Overloaded","errorDetails":""}),
    );
    let err = overloaded.turn_error().cloned().unwrap();
    assert_eq!(err.label.as_deref(), Some("Overloaded"));
    assert_eq!(err.class, TurnErrorClass::PausedOverloaded);

    let padded = hook_output(
        &adapter,
        "StopFailure",
        &json!({"sessionId":"s1","error":"  rate_limit  ","errorDetails":"   "}),
    );
    let err = padded.turn_error().cloned().unwrap();
    assert_eq!(err.label.as_deref(), Some("rate_limit"));
    assert_eq!(err.class, TurnErrorClass::PausedRateLimit);

    let both_blank = hook_output(
        &adapter,
        "StopFailure",
        &json!({"sessionId":"s1","error":"   ","errorDetails":"   "}),
    );
    assert!(both_blank.turn_error().is_none());
}

#[test]
fn child_session_hooks_resolve_the_child_without_claiming_a_parent() {
    let adapter = GrokAdapter;
    let gate = hook_lifecycle(
        &adapter,
        "SubagentStop",
        &json!({"sessionId":"child-1","subagentId":"child-1","subagentType":"explore","phase":"gate","lastAssistantMessage":"found it"}),
    );
    assert_eq!(gate.agent_id.as_deref(), Some("child-1"));
    assert_eq!(gate.parent_agent_id, None);
    assert_eq!(gate.signal, TURN_COMPLETED);

    let failure = hook_output(
        &adapter,
        "StopFailure",
        &json!({"sessionId":"child-1","subagentType":"explore","error":"server_error","lastAssistantMessage":"partial"}),
    );
    assert!(matches!(
        failure.lifecycle().map(|observation| &observation.signal),
        Some(LifecycleSignal::TurnEnded { errored: true, .. })
    ));
    assert_eq!(failure.final_message(), None);

    for (cancelled_by, errored) in [("user", false), ("runtime", true)] {
        assert_eq!(
            hook_signal(
                &adapter,
                "StopCancelled",
                &json!({"sessionId":"child-1","subagentType":"explore","promptId":"child-prompt","reason":"no_progress","cancelledBy":cancelled_by})
            ),
            LifecycleSignal::TurnEnded {
                errored,
                parked_on_background: false,
                turn_id: None,
            }
        );
    }
    assert!(
        hook_observation(
            &adapter,
            "SessionEnd",
            &json!({"sessionId":"child-1","subagentType":"explore","reason":"shutdown"})
        )
        .is_none()
    );
    assert_eq!(
        hook_signal(
            &adapter,
            "SessionEnd",
            &json!({"sessionId":"s1","reason":"shutdown"})
        ),
        LifecycleSignal::Ended
    );
}

#[test]
fn launch_appends_reminders_through_rules_and_compacts_with_guidance() {
    let adapter = GrokAdapter;
    assert_eq!(
        adapter.append_system_text_channel(),
        Some(SystemTextChannel::TextFlag {
            flags: vec!["--rules".to_owned(), "--append-system-prompt".to_owned()],
        })
    );
    assert_eq!(
        crate::agents::AgentDefinition::new(&GrokAdapter)
            .plan_compact(crate::agents::CompactRequest::Plain)
            .recipe()
            .map(|recipe| recipe.guidance),
        Some(crate::agents::CompactGuidance::Trailing)
    );
}

#[test]
fn lifecycle_classifies_tool_effects_names_and_compaction_source() {
    let adapter = GrokAdapter;
    for (tool, effect) in [
        ("search_replace", ToolEffect::Editing),
        ("StrReplace", ToolEffect::Editing),
        ("Delete", ToolEffect::Editing),
        ("run_terminal_command", ToolEffect::Mutating),
        ("Shell", ToolEffect::Mutating),
        ("Execute", ToolEffect::Mutating),
        ("read_file", ToolEffect::Observed),
        ("GetDynamicTools", ToolEffect::Observed),
    ] {
        let observation = hook_lifecycle(
            &adapter,
            "PostToolUse",
            &json!({"sessionId":"s1","toolName":tool}),
        );
        assert_eq!(
            observation.signal,
            LifecycleSignal::ToolUsed {
                effect,
                name: Some(tool.to_owned()),
                native_key: None,
                turn_id: None,
            }
        );
    }
    assert_eq!(
        hook_signal(
            &adapter,
            "PostToolUseFailure",
            &json!({"sessionId":"s1","toolName":"search_replace","error":"denied"})
        ),
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: Some("search_replace".to_owned()),
            native_key: None,
            turn_id: None,
        }
    );
    assert_eq!(
        hook_signal(
            &adapter,
            "PostCompact",
            &json!({"sessionId":"s1","source":"manual"})
        ),
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            echo: false,
        }
    );
}

#[test]
fn managed_catalog_is_passive_and_excludes_pre_tool_use() {
    assert_eq!(install::catalog().len(), 13);
    assert!(install::catalog().iter().all(|hook| !hook.synchronous));
    assert!(
        !install::catalog()
            .iter()
            .any(|hook| hook.event == "PreToolUse")
    );
    assert!(
        hook_output(&GrokAdapter, "Notification", &Value::Null)
            .json_reply()
            .cloned()
            .is_none()
    );

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rimz.json");
    let preview = install::MANAGED_SOURCE.preview_at(&path).unwrap();
    let candidate: Value = serde_json::from_str(&preview.files[0].candidate).unwrap();
    assert_eq!(RIMZ_HOOK_COMMAND, "rimz hooks feed --source grok");
    for hook in install::catalog() {
        let entries = candidate["hooks"][hook.event].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        let handler = &entries[0]["hooks"][0];
        assert_eq!(handler["command"], RIMZ_HOOK_COMMAND);
        assert!(!handler["command"].as_str().unwrap().contains('$'));
    }
}

#[test]
fn local_context_refresh_reads_agent_host_files_wal_window_and_respects_unchanged_stat() {
    let dir = tempfile::tempdir().unwrap();
    let grok_home = dir.path().join(".grok");
    let session_dir = grok_home.join("agent-host/sessions/session-1");
    let transcript =
        grok_home.join("agent-host/projects/work/agent-transcripts/session-1/session-1.jsonl");
    let pricing = dir.path().join("pricing.v1.sqlite");
    std::fs::create_dir_all(&session_dir).unwrap();
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();

    std::fs::write(
        &transcript,
        r#"{"role":"user","message":{"content":[{"type":"text","text":"<timestamp>2026-12-01T15:10:00Z</timestamp>\n<user_query>\nping\n</user_query>"}]}}"#,
    )
    .unwrap();
    std::fs::write(
        session_dir.join("meta.json"),
        r#"{"schemaVersion":1,"sessionId":"session-1","title":"Ping check","workspacePaths":["/work"]}"#,
    )
    .unwrap();
    std::fs::write(session_dir.join("grok-session-model"), "grok-4.7\n").unwrap();
    std::fs::write(session_dir.join("grok-session-effort"), "grok-4.7\n").unwrap();
    std::fs::write(
        session_dir.join("usage.json"),
        json!({
            "sessionId": "session-1",
            "updatedAt": "2026-12-01T23:25:17Z",
            "session": {
                "inputTokens": 28268,
                "outputTokens": 91,
                "cachedReadTokens": 7168,
                "cacheCreationTokens": 0,
                "reasoningTokens": 54,
                "totalTokens": 28359,
                "modelCalls": 2,
                "turnCount": 1,
                "primaryModelId": "grok-4.7"
            },
            "turns": [{
                "turnNumber": 1,
                "endedAt": "2026-12-01T23:25:17Z",
                "turnId": "t1",
                "inputTokens": 28268,
                "outputTokens": 91,
                "cachedReadTokens": 7168,
                "cacheCreationTokens": 0,
                "reasoningTokens": 54,
                "totalTokens": 28359,
                "modelCalls": 2,
                "turnCount": 1,
                "primaryModelId": "grok-4.7",
                "modelUsage": {
                    "grok-4.7": {
                        "inputTokens": 28268,
                        "outputTokens": 91,
                        "cachedReadTokens": 7168,
                        "cacheCreationTokens": 0,
                        "reasoningTokens": 54,
                        "totalTokens": 28359,
                        "modelCalls": 2
                    }
                }
            }]
        })
        .to_string(),
    )
    .unwrap();

    let writer = rusqlite::Connection::open(session_dir.join("session.sqlite")).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    writer
        .execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT);")
        .unwrap();
    writer
        .execute(
            "INSERT INTO ItemTable (key, value) VALUES ('agentHost:turnModel', ?1)",
            [r#"{"modelId":"grok-4.7","parameters":[{"id":"context","value":"256k"}]}"#],
        )
        .unwrap();

    crate::agents::PriceBook::write_fixture_cache(&pricing);
    let login_env = BTreeMap::from([(
        "GROK_HOME".to_owned(),
        grok_home.to_string_lossy().into_owned(),
    )]);
    let transcript_str = transcript.to_string_lossy().into_owned();
    let ctx = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &login_env,
        agent_id: "session-1",
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: Some(&transcript_str),
        prior_transcript_path: Some(&transcript_str),
        prior_transcript_stat: None,
        prior_spend_fold: None,
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: &pricing,
    };

    let first = GrokAdapter
        .local_context_refresh(RefreshTrigger::Tick, &ctx)
        .expect("initial refresh");
    assert_eq!(first.context.settle, FieldPatch::Keep);
    assert_eq!(
        first.context.model_id,
        FieldPatch::Set("grok-4.7".to_owned())
    );
    assert_eq!(first.context.effort, FieldPatch::Clear);
    assert_eq!(
        first.context.session_preview,
        FieldPatch::Set("Ping check".to_owned())
    );
    let tokens = first.context.tokens.clone().into_value().unwrap();
    assert_eq!(tokens.context_window_size, Some(256_000));
    assert_eq!(tokens.reading(), None);
    let su = tokens.session_usage.expect("session_usage populated");
    assert_eq!(su.input_tokens, Some(21_100));
    assert_eq!(su.cache_read_input_tokens, Some(7_168));
    assert_eq!(su.displayed_output_tokens(), 91);
    assert!(
        first
            .context
            .cost
            .as_set()
            .and_then(|cost| cost.total_cost_usd)
            .is_some_and(|cost| cost > 0.0)
    );

    let prior_stat = first.transcript_stat.expect("stat returned");
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "grok",
        "s1",
        crate::agents::AgentContext::default(),
    );
    let t1 = "2026-12-01T23:25:20Z".parse::<Timestamp>().unwrap();
    record.apply_local_refresh(GrokAdapter.spec(), first, t1);
    let second_ctx = LocalContextRefreshCtx {
        prior_transcript_stat: Some(&prior_stat),
        ..ctx
    };
    assert!(
        GrokAdapter
            .local_context_refresh(RefreshTrigger::Tick, &second_ctx)
            .is_none()
    );
    assert_eq!(record.context.observed_at, t1);

    writer
        .execute(
            "UPDATE ItemTable SET value = ?1 WHERE key = 'agentHost:turnModel'",
            [r#"{"modelId":"grok-4.7","parameters":[{"id":"context","value":"512k"}]}"#],
        )
        .unwrap();
    let refreshed = GrokAdapter
        .local_context_refresh(RefreshTrigger::Tick, &second_ctx)
        .expect("WAL update must invalidate composite stat");
    assert_eq!(
        refreshed
            .context
            .tokens
            .into_value()
            .and_then(|t| t.context_window_size),
        Some(512_000)
    );
}

#[test]
fn local_context_refresh_excludes_inherited_fork_tokens_and_subagent_usage() {
    let dir = tempfile::tempdir().unwrap();
    let grok_home = dir.path().join(".grok");
    let parent_dir = grok_home.join("agent-host/sessions/parent-1");
    let fork_dir = grok_home.join("agent-host/sessions/fork-1");
    let child_dir = grok_home.join("agent-host/sessions/child-1");
    let depths_dir = grok_home.join("agent-host/grok-task-depths");
    let pricing = dir.path().join("pricing.v1.sqlite");
    for d in [&parent_dir, &fork_dir, &child_dir, &depths_dir] {
        std::fs::create_dir_all(d).unwrap();
    }
    crate::agents::PriceBook::write_fixture_cache(&pricing);

    let ancestor_turn = json!({
        "turnNumber": 1,
        "endedAt": "2026-12-01T23:25:17Z",
        "turnId": "t-ancestor",
        "inputTokens": 50_000,
        "outputTokens": 100,
        "cachedReadTokens": 10_000,
        "cacheCreationTokens": 0,
        "reasoningTokens": 40,
        "totalTokens": 50_100,
        "modelCalls": 1,
        "turnCount": 1,
        "primaryModelId": "grok-4.7",
        "costUsdTicks": 5_000_000_000_i64,
        "modelUsage": {
            "grok-4.7": {
                "inputTokens": 50_000,
                "outputTokens": 100,
                "cachedReadTokens": 10_000,
                "cacheCreationTokens": 0,
                "reasoningTokens": 40,
                "totalTokens": 50_100,
                "modelCalls": 1,
                "costUsdTicks": 5_000_000_000_i64
            }
        }
    });
    let fork_own_turn = json!({
        "turnNumber": 2,
        "endedAt": "2026-12-01T23:30:34Z",
        "turnId": "t-fork-own",
        "inputTokens": 14_000,
        "outputTokens": 60,
        "cachedReadTokens": 4_000,
        "cacheCreationTokens": 1_000,
        "reasoningTokens": 20,
        "totalTokens": 14_060,
        "modelCalls": 1,
        "turnCount": 1,
        "primaryModelId": "grok-4.7",
        "costUsdTicks": 2_000_000_000_i64,
        "modelUsage": {
            "grok-4.7": {
                "inputTokens": 14_000,
                "outputTokens": 60,
                "cachedReadTokens": 4_000,
                "cacheCreationTokens": 1_000,
                "reasoningTokens": 20,
                "totalTokens": 14_060,
                "modelCalls": 1,
                "costUsdTicks": 2_000_000_000_i64
            }
        }
    });
    std::fs::write(
        parent_dir.join("usage.json"),
        json!({
            "sessionId": "parent-1",
            "updatedAt": "2026-12-01T23:25:17Z",
            "session": {
                "inputTokens": 50_000,
                "outputTokens": 100,
                "cachedReadTokens": 10_000,
                "cacheCreationTokens": 0,
                "reasoningTokens": 40,
                "totalTokens": 50_100,
                "modelCalls": 1,
                "turnCount": 1,
                "primaryModelId": "grok-4.7"
            },
            "turns": [ancestor_turn.clone()]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        fork_dir.join("usage.json"),
        json!({
            "sessionId": "fork-1",
            "updatedAt": "2026-12-01T23:30:34Z",
            "session": {
                "inputTokens": 64_000,
                "outputTokens": 160,
                "cachedReadTokens": 14_000,
                "cacheCreationTokens": 1_000,
                "reasoningTokens": 60,
                "totalTokens": 64_160,
                "modelCalls": 2,
                "turnCount": 2,
                "primaryModelId": "grok-4.7"
            },
            "turns": [ancestor_turn, fork_own_turn.clone()]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(fork_dir.join("grok-fork"), "parent-1\n").unwrap();

    std::fs::write(
        child_dir.join("usage.json"),
        json!({
            "sessionId": "child-1",
            "updatedAt": "2026-12-01T23:26:00Z",
            "session": {
                "inputTokens": 8_000,
                "outputTokens": 40,
                "cachedReadTokens": 0,
                "cacheCreationTokens": 0,
                "reasoningTokens": 0,
                "totalTokens": 8_040,
                "modelCalls": 1,
                "turnCount": 1,
                "primaryModelId": "grok-4.7"
            },
            "turns": [fork_own_turn]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(depths_dir.join("child-1"), "1").unwrap();

    let login_env = BTreeMap::from([(
        "GROK_HOME".to_owned(),
        grok_home.to_string_lossy().into_owned(),
    )]);
    let ctx_for = |agent_id| LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &login_env,
        agent_id,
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

    let fork_refresh = GrokAdapter
        .local_context_refresh(RefreshTrigger::Tick, &ctx_for("fork-1"))
        .expect("fork refresh");
    let fork_usage = fork_refresh
        .context
        .tokens
        .into_value()
        .and_then(|t| t.session_usage)
        .expect("fork session_usage");
    assert_eq!(fork_usage.input_tokens, Some(9_000));
    assert_eq!(fork_usage.cache_read_input_tokens, Some(4_000));
    assert_eq!(fork_usage.cache_creation_input_tokens, Some(1_000));
    assert_eq!(fork_usage.output_tokens, Some(40));
    assert_eq!(fork_usage.thinking_tokens, Some(20));
    assert_eq!(
        fork_refresh
            .context
            .cost
            .as_set()
            .and_then(|c| c.total_cost_usd),
        Some(0.2)
    );

    let child_refresh = GrokAdapter
        .local_context_refresh(RefreshTrigger::Tick, &ctx_for("child-1"))
        .expect("child refresh");
    assert!(
        child_refresh
            .context
            .tokens
            .into_value()
            .and_then(|t| t.session_usage)
            .is_none()
    );
    assert_eq!(child_refresh.context.cost, FieldPatch::Keep);
}

#[test]
fn local_context_refresh_without_session_aggregate_folds_all_six_counters() {
    let dir = tempfile::tempdir().unwrap();
    let grok_home = dir.path().join(".grok");
    let full_dir = grok_home.join("agent-host/sessions/no-agg-full");
    let total_only_dir = grok_home.join("agent-host/sessions/no-agg-total-only");
    let zero_dir = grok_home.join("agent-host/sessions/no-agg-zero");
    let pricing = dir.path().join("pricing.v1.sqlite");
    for d in [&full_dir, &total_only_dir, &zero_dir] {
        std::fs::create_dir_all(d).unwrap();
    }
    crate::agents::PriceBook::write_fixture_cache(&pricing);

    std::fs::write(
        full_dir.join("usage.json"),
        json!({
            "sessionId": "no-agg-full",
            "updatedAt": "2026-12-01T23:30:34Z",
            "turns": [
                {
                    "turnNumber": 1,
                    "endedAt": "2026-12-01T23:25:17Z",
                    "turnId": "t1",
                    "inputTokens": 10_000,
                    "outputTokens": 50,
                    "cachedReadTokens": 3_000,
                    "cacheCreationTokens": 500,
                    "reasoningTokens": 15,
                    "totalTokens": 10_050,
                    "primaryModelId": "grok-4.7"
                },
                {
                    "turnNumber": 2,
                    "endedAt": "2026-12-01T23:30:34Z",
                    "turnId": "t2",
                    "inputTokens": 4_000,
                    "outputTokens": 40,
                    "cachedReadTokens": 1_000,
                    "cacheCreationTokens": 500,
                    "reasoningTokens": 25,
                    "totalTokens": 4_040,
                    "primaryModelId": "grok-4.7"
                },
                {
                    "turnNumber": 3,
                    "turnId": "t-incomplete",
                    "inputTokens": 99_999,
                    "outputTokens": 999,
                    "reasoningTokens": 500,
                    "totalTokens": 100_998,
                    "usageIsIncomplete": true
                },
                {
                    "turnNumber": 4,
                    "turnId": "t-zero",
                    "inputTokens": 0,
                    "outputTokens": 0,
                    "cachedReadTokens": 0,
                    "cacheCreationTokens": 0,
                    "reasoningTokens": 0,
                    "totalTokens": 0
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    std::fs::write(
        total_only_dir.join("usage.json"),
        json!({
            "sessionId": "no-agg-total-only",
            "turns": [
                {
                    "turnNumber": 1,
                    "turnId": "t-total",
                    "inputTokens": 0,
                    "outputTokens": 0,
                    "cachedReadTokens": 0,
                    "cacheCreationTokens": 0,
                    "reasoningTokens": 0,
                    "totalTokens": 50
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    std::fs::write(
        zero_dir.join("usage.json"),
        json!({
            "sessionId": "no-agg-zero",
            "turns": [
                {
                    "turnNumber": 1,
                    "turnId": "t-zero",
                    "inputTokens": 0,
                    "outputTokens": 0,
                    "cachedReadTokens": 0,
                    "cacheCreationTokens": 0,
                    "reasoningTokens": 0,
                    "totalTokens": 0
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let login_env = BTreeMap::from([(
        "GROK_HOME".to_owned(),
        grok_home.to_string_lossy().into_owned(),
    )]);
    let ctx_for = |agent_id| LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &login_env,
        agent_id,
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

    let full_usage = GrokAdapter
        .local_context_refresh(RefreshTrigger::Tick, &ctx_for("no-agg-full"))
        .expect("no-agg-full refresh")
        .context
        .tokens
        .into_value()
        .and_then(|t| t.session_usage)
        .expect("no-agg-full session_usage");
    assert_eq!(full_usage.input_tokens, Some(9_000));
    assert_eq!(full_usage.cache_read_input_tokens, Some(4_000));
    assert_eq!(full_usage.cache_creation_input_tokens, Some(1_000));
    assert_eq!(full_usage.output_tokens, Some(50));
    assert_eq!(full_usage.thinking_tokens, Some(40));

    let total_only_usage = GrokAdapter
        .local_context_refresh(RefreshTrigger::Tick, &ctx_for("no-agg-total-only"))
        .expect("no-agg-total-only refresh")
        .context
        .tokens
        .into_value()
        .and_then(|t| t.session_usage)
        .expect("total-only session_usage");
    assert_eq!(total_only_usage.input_tokens, Some(0));
    assert_eq!(total_only_usage.output_tokens, Some(0));
    assert_eq!(total_only_usage.thinking_tokens, None);

    let zero_usage = GrokAdapter
        .local_context_refresh(RefreshTrigger::Tick, &ctx_for("no-agg-zero"))
        .expect("no-agg-zero refresh")
        .context
        .tokens
        .into_value()
        .and_then(|t| t.session_usage);
    assert_eq!(zero_usage, None);
}

#[test]
fn session_only_local_refresh_preserves_window_and_monotonic_session_totals() {
    let dir = tempfile::tempdir().unwrap();
    let grok_home = dir.path().join(".grok");
    let session_dir = grok_home.join("agent-host/sessions/session-1");
    let pricing = dir.path().join("pricing.v1.sqlite");
    std::fs::create_dir_all(&session_dir).unwrap();
    crate::agents::PriceBook::write_fixture_cache(&pricing);

    let writer = rusqlite::Connection::open(session_dir.join("session.sqlite")).unwrap();
    writer
        .execute_batch(
            "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT);
             INSERT INTO ItemTable (key, value) VALUES (
                 'agentHost:turnModel',
                 '{\"modelId\":\"grok-4.7\",\"parameters\":[{\"id\":\"context\",\"value\":\"256k\"}]}'
             );",
        )
        .unwrap();

    std::fs::write(
        session_dir.join("usage.json"),
        json!({
            "sessionId": "session-1",
            "updatedAt": "2026-12-01T23:25:17Z",
            "session": {
                "inputTokens": 28_000,
                "outputTokens": 90,
                "cachedReadTokens": 7_000,
                "cacheCreationTokens": 1_000,
                "reasoningTokens": 50,
                "totalTokens": 28_090,
                "modelCalls": 1,
                "turnCount": 1,
                "primaryModelId": "grok-4.7"
            },
            "turns": []
        })
        .to_string(),
    )
    .unwrap();

    let login_env = BTreeMap::from([(
        "GROK_HOME".to_owned(),
        grok_home.to_string_lossy().into_owned(),
    )]);
    let ctx = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &login_env,
        agent_id: "session-1",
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

    let first = GrokAdapter
        .local_context_refresh(RefreshTrigger::Tick, &ctx)
        .expect("initial full refresh");
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "grok",
        "session-1",
        crate::agents::AgentContext::default(),
    );
    let t1 = "2026-12-01T23:25:20Z".parse::<Timestamp>().unwrap();
    record.apply_local_refresh(GrokAdapter.spec(), first, t1);
    let after_first = record.context.tokens.as_ref().expect("tokens after first");
    assert_eq!(after_first.context_window_size, Some(256_000));
    assert_eq!(
        after_first.session_usage,
        Some(crate::agents::AgentSessionUsage {
            input_tokens: Some(20_000),
            output_tokens: Some(40),
            cache_creation_input_tokens: Some(1_000),
            cache_read_input_tokens: Some(7_000),
            thinking_tokens: Some(50),
        })
    );

    writer.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    std::fs::write(
        session_dir.join("usage.json"),
        json!({
            "sessionId": "session-1",
            "updatedAt": "2026-12-01T23:26:00Z",
            "session": {
                "inputTokens": 35_000,
                "outputTokens": 120,
                "cachedReadTokens": 5_000,
                "cacheCreationTokens": 0,
                "reasoningTokens": 30,
                "totalTokens": 35_120,
                "modelCalls": 2,
                "turnCount": 2,
                "primaryModelId": "grok-4.7"
            },
            "turns": [{
                "turnNumber": 2,
                "endedAt": "2026-12-01T23:26:00Z",
                "turnId": "t2",
                "inputTokens": 7_000,
                "outputTokens": 30,
                "cachedReadTokens": 0,
                "cacheCreationTokens": 0,
                "reasoningTokens": 0,
                "totalTokens": 7_030,
                "modelCalls": 1,
                "turnCount": 1,
                "primaryModelId": "grok-4.7"
            }]
        })
        .to_string(),
    )
    .unwrap();

    let second_ctx = LocalContextRefreshCtx {
        prior_transcript_stat: record.transcript_stat.as_ref(),
        ..ctx
    };
    let second = GrokAdapter
        .local_context_refresh(RefreshTrigger::Tick, &second_ctx)
        .expect("session-only refresh");
    let second_tokens = second
        .context
        .tokens
        .as_value()
        .expect("session-only patch tokens");
    assert_eq!(second_tokens.context_window_size, None);
    assert!(second_tokens.session_usage.is_some());

    let t2 = "2026-12-01T23:26:05Z".parse::<Timestamp>().unwrap();
    record.apply_local_refresh(GrokAdapter.spec(), second, t2);
    let after_second = record.context.tokens.as_ref().expect("tokens after second");
    assert_eq!(after_second.context_window_size, Some(256_000));
    assert_eq!(
        after_second.session_usage,
        Some(crate::agents::AgentSessionUsage {
            input_tokens: Some(30_000),
            output_tokens: Some(90),
            cache_creation_input_tokens: Some(1_000),
            cache_read_input_tokens: Some(7_000),
            thinking_tokens: Some(50),
        })
    );
}

#[test]
fn idle_notification_settles_only_activity_older_than_its_timestamp() {
    use crate::agents::AgentStatus;
    let activity = Timestamp::from_second(1_000).unwrap();
    let mut state = crate::testkit::agent_state("grok", "s1", activity);
    state.status = AgentStatus::Running;
    for (at, status, open) in [
        (990, AgentStatus::Running, true),
        (1_010, AgentStatus::Idle, false),
    ] {
        let mut decoded = hook_output(
            &GrokAdapter,
            "Notification",
            &json!({
                "sessionId":"s1", "notificationType":"idle_prompt",
                "timestamp": Timestamp::from_second(at).unwrap().to_string()
            }),
        );
        assert!(decoded.lifecycle().is_none());
        let context = decoded.take_observed_context().expect("idle marker");
        assert_eq!(context.agent_id.as_str(), "s1");
        state.context = Some(context.context);
        assert_eq!(state.effective_status(activity), status);
        assert_eq!(state.holds_open_turn(), open);
    }
    for payload in [
        json!({"sessionId":"s1", "notificationType":"idle_prompt"}),
        json!({"sessionId":"s1", "notificationType":"idle_prompt", "timestamp":"bad"}),
        json!({"sessionId":"s1", "notificationType":"idle_prompt", "timestamp":"2026-01-01T00:00:00Z", "subagentType":"explore"}),
    ] {
        assert!(
            hook_output(&GrokAdapter, "Notification", &payload)
                .take_observed_context()
                .is_none()
        );
    }
}

#[test]
fn only_failure_hooks_contribute_turn_errors() {
    let adapter = GrokAdapter;
    assert!(
        hook_output(&adapter, "Stop", &json!({"reason":"end_turn"}))
            .turn_error()
            .cloned()
            .is_none()
    );
    assert!(
        hook_output(
            &adapter,
            "Notification",
            &json!({"notificationType":"permission_prompt"})
        )
        .turn_error()
        .cloned()
        .is_none()
    );
    let failure = hook_output(
        &adapter,
        "StopFailure",
        &json!({"error":"invalid_request","errorDetails":"provider failed"}),
    );
    let error = failure.turn_error().unwrap();
    assert_eq!(error.class, TurnErrorClass::Failed);
    assert_eq!(error.label.as_deref(), Some("provider failed"));
    for payload in [
        json!({"notificationType":"agent_error","error":"provider failed"}),
        json!({"notificationType":"agent_error","message":"provider failed"}),
    ] {
        assert!(
            hook_output(&adapter, "Notification", &payload)
                .turn_error()
                .is_none(),
            "{payload}"
        );
    }
}

#[test]
fn tool_failures_do_not_contribute_turn_errors() {
    assert!(
        hook_output(
            &GrokAdapter,
            "PostToolUseFailure",
            &json!({"sessionId":"s1","toolName":"search_replace","error":"denied"})
        )
        .turn_error()
        .is_none()
    );
}

#[test]
fn decode_hook_reads_transcript_paths_and_session_metadata_from_passed_login_env() {
    let homes = crate::agents::testkit::AccountHomes::new("GROK_HOME");
    let named_file = homes.write_pair(
        "agent-host/projects/project/agent-transcripts/sess-1/sess-1.jsonl",
        "",
        "",
    );
    let expected = named_file.canonicalize().unwrap();
    let named_session_dir =
        PathBuf::from(homes.named_env.get("GROK_HOME").unwrap()).join("agent-host/sessions/sess-1");
    std::fs::create_dir_all(&named_session_dir).unwrap();
    std::fs::write(
        named_session_dir.join("meta.json"),
        r#"{"schemaVersion":1,"sessionId":"sess-1","title":"Named title","workspacePaths":["/work"]}"#,
    )
    .unwrap();
    std::fs::write(named_session_dir.join("grok-session-model"), "grok-4.6\n").unwrap();
    std::fs::write(
        named_session_dir.join("grok-session-effort"),
        "grok-4.6\nhigh\n",
    )
    .unwrap();

    for payload in [
        json!({ "sessionId": "sess-1", "source": "new", "transcriptPath": named_file }),
        json!({ "sessionId": "sess-1", "source": "new" }),
    ] {
        let decoded = GrokAdapter
            .decode_hook("SessionStart", &payload, &homes.named_env)
            .unwrap();
        let obs = decoded.lifecycle().unwrap();
        assert_eq!(
            obs.transcript_path.as_deref(),
            Some(expected.to_string_lossy().as_ref())
        );
        assert_eq!(obs.launch.model.as_deref(), Some("grok-4.6"));
        assert_eq!(obs.launch.effort.as_deref(), Some("high"));
        assert_eq!(obs.description.as_deref(), Some("Named title"));
        assert_eq!(obs.origin, Some(SessionOrigin::Fresh));
    }
}

#[test]
fn named_grok_login_ignores_ambient_grok_auth_path_while_default_honors_it() {
    use crate::agents::LoginCatalog;
    use crate::agents::account::AccountProbe;
    use crate::config::AccountsConfig;
    use crate::ids::AgentKind;

    let dir = tempfile::tempdir().unwrap();
    let default_home = dir.path().join("user");
    let named_home = dir.path().join("grok-work");
    let exported_auth = dir.path().join("exported-auth.json");
    std::fs::create_dir_all(default_home.join(".grok")).unwrap();
    std::fs::create_dir_all(&named_home).unwrap();
    std::fs::write(
        &exported_auth,
        r#"{"https://auth.x.ai::ambient":{"key":"ambient-tok","refresh_token":"ambient-ref","auth_mode":"oidc","create_time":"2026-07-01T00:00:00Z","expires_at":"2099-07-01T00:00:00Z","user_id":"ambient-user","email":"ambient@example.com"}}"#,
    )
    .unwrap();
    std::fs::write(
        named_home.join("auth.json"),
        r#"{"https://auth.x.ai::work":{"key":"work-tok","refresh_token":"work-ref","auth_mode":"oidc","create_time":"2026-07-01T00:00:00Z","expires_at":"2099-07-01T00:00:00Z","user_id":"work-user","email":"work@example.com"}}"#,
    )
    .unwrap();

    let accounts: AccountsConfig =
        toml::from_str(&format!("[grok.work]\nhome = {named_home:?}\n")).unwrap();
    let catalog = LoginCatalog::from_config(&accounts).unwrap();
    let kind = AgentKind::new_unchecked("grok");
    let named_login = catalog.select(&kind, &"work".parse().unwrap()).unwrap();
    let default_login = catalog.select(&kind, &"default".parse().unwrap()).unwrap();

    let ambient = BTreeMap::from([
        ("HOME".to_owned(), default_home.display().to_string()),
        (
            "GROK_AUTH_PATH".to_owned(),
            exported_auth.display().to_string(),
        ),
    ]);
    let named_env = named_login.env(&ambient);
    let default_env = default_login.env(&ambient);

    assert_eq!(
        paths::auth_path(&named_env),
        Some(named_home.join("auth.json"))
    );
    assert_eq!(paths::auth_path(&default_env), Some(exported_auth.clone()));

    let AccountProbe::Found(work_account) = GrokAdapter.probe_account(&named_env) else {
        panic!("named grok account expected");
    };
    assert_eq!(work_account.account_id.as_deref(), Some("work-user"));
    assert_eq!(
        work_account.sub_provider.as_deref(),
        Some("work@example.com")
    );

    let AccountProbe::Found(default_account) = GrokAdapter.probe_account(&default_env) else {
        panic!("default grok account expected");
    };
    assert_eq!(default_account.account_id.as_deref(), Some("ambient-user"));

    let clean_ambient = BTreeMap::from([("HOME".to_owned(), default_home.display().to_string())]);
    assert_eq!(
        GrokAdapter.account_inputs_stamp(&named_env),
        GrokAdapter.account_inputs_stamp(&named_login.env(&clean_ambient)),
        "exported GROK_AUTH_PATH must not move a named grok account's inputs stamp"
    );
    assert_ne!(
        GrokAdapter.account_inputs_stamp(&default_env),
        GrokAdapter.account_inputs_stamp(&default_login.env(&clean_ambient)),
        "exported GROK_AUTH_PATH must still enter the default grok account's inputs stamp"
    );
}

fn grok_2_0_6_statusline_capture() -> Value {
    json!({
        "schema_version": 1,
        "cwd": "/workspace/project",
        "session_id": "019d0000-0000-7000-8000-000000000001",
        "session_name": "Simple ping connectivity check",
        "prompt_id": "prompt-1",
        "model": { "id": "grok-4.7", "display_name": "Grok 4.7" },
        "workspace": {
            "current_dir": "/workspace/project",
            "repo_root": "/workspace/project",
            "branch": "main",
            "repo": { "host": "github.com", "owner": "org", "name": "project" }
        },
        "version": "2.0.6",
        "cost": { "total_duration_ms": 12450, "total_api_duration_ms": 4200, "total_cost_usd": 0.012 },
        "context_window": {
            "context_window_size": 256000,
            "context_tokens": 20345,
            "session_input_tokens": 20345,
            "session_output_tokens": 30,
            "session_usage": {
                "input_tokens": 17785,
                "output_tokens": 30,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 2560
            },
            "used_percentage": 8,
            "remaining_percentage": 92,
            "auto_compact_threshold_percent": 85
        },
        "turn": { "started_at_ms": 1796137800000_i64 },
        "trigger": "state"
    })
}

#[test]
fn statusline_parses_full_2_0_6_capture_gauge_and_skips_session_usage() {
    let observation = GrokAdapter
        .observe_context("grok", &grok_2_0_6_statusline_capture())
        .expect("full 2.0.6 statusline capture must observe context");
    assert_eq!(
        observation.agent_id.as_str(),
        "019d0000-0000-7000-8000-000000000001"
    );
    assert!(!observation.provider_at_rest);
    assert!(!observation.turn_error_observed);
    let ctx = observation.context;
    assert_eq!(ctx.source, "grok");
    assert_eq!(ctx.agent_version.as_deref(), Some("2.0.6"));
    assert_eq!(
        ctx.session_preview.as_deref(),
        Some("Simple ping connectivity check")
    );
    assert_eq!(ctx.session_name, None);
    assert_eq!(ctx.model_id.as_deref(), Some("grok-4.7"));
    assert_eq!(ctx.model_display_name.as_deref(), Some("Grok 4.7"));
    assert_eq!(ctx.effort, None);
    assert_eq!(ctx.cost, None);
    let tokens = ctx.tokens.expect("tokens");
    let fill = crate::agents::context::reading::ContextFill::from_reading(
        tokens.reading().unwrap(),
        tokens.context_window_size,
    );
    assert_eq!(tokens.context_window_size, Some(256_000));
    assert_eq!(tokens.reading_tokens(), Some(20_345));
    assert_eq!(fill.display_percent(), Some(7));
    assert_eq!(tokens.reading_call(), None);
    assert_eq!(
        tokens.session_usage, None,
        "statusline push must not map session_usage (usage.json owns session totals)"
    );

    let session_only = json!({
        "session_id": "sess-session-only",
        "context_window": {
            "session_usage": {
                "input_tokens": 1000,
                "output_tokens": 200
            }
        },
        "trigger": "state"
    });
    let obs = GrokAdapter
        .observe_context("grok", &session_only)
        .expect("session_only payload");
    assert_eq!(obs.context.tokens, None);
}

#[test]
fn statusline_parses_grok_4_7_shape_effort_and_clamped_percentages() {
    let grok_4_7 = json!({
        "schema_version": 1,
        "session_id": "sess-4-7",
        "model": { "id": "grok-4.7", "display_name": "Grok 4.7" },
        "version": "2.0.7",
        "cost": { "total_duration_ms": 9100, "total_api_duration_ms": 3100 },
        "context_window": {
            "context_window_size": 256000,
            "context_tokens": 256000,
            "used_percentage": 101.6,
            "remaining_percentage": -2.4,
            "auto_compact_threshold_percent": 85
        },
        "trigger": "state"
    });
    let obs = GrokAdapter
        .observe_context("grok", &grok_4_7)
        .expect("grok-4.7 payload");
    assert_eq!(obs.context.model_id.as_deref(), Some("grok-4.7"));
    assert_eq!(obs.context.effort, None);
    assert_eq!(obs.context.cost, None);
    let tokens = obs.context.tokens.expect("tokens");
    let fill = crate::agents::context::reading::ContextFill::from_reading(
        tokens.reading().unwrap(),
        tokens.context_window_size,
    );
    assert_eq!(fill.display_percent(), Some(100));

    let clamped_pct_only = GrokAdapter
        .observe_context(
            "grok",
            &json!({
                "session_id": "sess-4-7-pct",
                "context_window": { "used_percentage": 101.6 },
                "trigger": "state"
            }),
        )
        .expect("clamped pct payload")
        .context
        .tokens
        .expect("tokens");
    assert_eq!(clamped_pct_only.reading_percent(), Some(100));

    let with_effort = json!({
        "session_id": "sess-4-6",
        "model": { "id": "grok-4.6", "display_name": "Grok 4.6" },
        "effort": { "level": "high" },
        "trigger": "state"
    });
    let obs = GrokAdapter
        .observe_context("grok", &with_effort)
        .expect("effort payload");
    assert_eq!(obs.context.model_id.as_deref(), Some("grok-4.6"));
    assert_eq!(obs.context.model_display_name.as_deref(), Some("Grok 4.6"));
    assert_eq!(obs.context.effort.as_deref(), Some("high"));
}

#[test]
fn statusline_rejects_missing_or_blank_session_id_and_refresh_interval_trigger() {
    let state_payload = grok_2_0_6_statusline_capture();
    assert!(
        GrokAdapter
            .observe_context("grok", &state_payload)
            .is_some(),
        "state trigger must be accepted as the positive control"
    );
    let mut refresh_interval = state_payload;
    refresh_interval["trigger"] = json!("refresh_interval");
    for payload in [
        json!("not-an-object"),
        json!({}),
        json!({"session_id": ""}),
        json!({"session_id": "   \t "}),
        json!({"session_id": 42}),
        refresh_interval,
    ] {
        assert!(
            GrokAdapter.observe_context("grok", &payload).is_none(),
            "expected None for {payload}"
        );
    }
}

#[test]
fn statusline_drops_malformed_optional_fields_tolerantly() {
    let payload = json!({
        "session_id": "  sess-tolerant  ",
        "version": 206,
        "session_name": false,
        "model": { "id": 123, "display_name": "Grok 4.7" },
        "effort": { "level": ["high"] },
        "context_window": {
            "context_window_size": "256000",
            "context_tokens": 12345,
            "used_percentage": "eight",
            "remaining_percentage": 95.4,
            "session_usage": {
                "input_tokens": -5,
                "output_tokens": 42,
                "cache_creation_input_tokens": null,
                "cache_read_input_tokens": "bad"
            }
        },
        "trigger": 99
    });
    let obs = GrokAdapter
        .observe_context("grok", &payload)
        .expect("valid session_id survives malformed optional fields");
    assert_eq!(obs.agent_id.as_str(), "sess-tolerant");
    assert_eq!(obs.context.agent_version, None);
    assert_eq!(obs.context.session_preview, None);
    assert_eq!(obs.context.model_id, None);
    assert_eq!(obs.context.model_display_name.as_deref(), Some("Grok 4.7"));
    assert_eq!(obs.context.effort, None);
    let tokens = obs.context.tokens.expect("partial tokens preserved");
    assert_eq!(tokens.context_window_size, None);
    assert_eq!(tokens.reading_tokens(), Some(12_345));
    assert_eq!(tokens.reading_percent(), None);
    assert_eq!(tokens.session_usage, None);
}

#[test]
fn statusline_payloads_carry_no_cost_and_keep_the_turn_end_total() {
    let prices = crate::agents::PriceBook::fixture();
    let session_id = "019d0000-0000-7000-8000-000000000001";
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "grok",
        session_id,
        crate::agents::AgentContext::new("grok", Timestamp::now()),
    );
    record.context.cost = Some(crate::agents::AgentCost {
        total_cost_usd: Some(0.42),
        ..crate::agents::AgentCost::default()
    });
    let grok_4_7 = json!({
        "session_id": session_id,
        "model": { "id": "grok-4.7", "display_name": "Grok 4.7" },
        "cost": { "total_duration_ms": 12450, "total_api_duration_ms": 4200 },
        "context_window": { "context_window_size": 256000, "context_tokens": 20345, "used_percentage": 8 },
        "trigger": "state"
    });
    for (label, payload) in [
        (
            "full 2.0.6 capture with cost usd",
            grok_2_0_6_statusline_capture(),
        ),
        ("grok-4.7 duration-only cost", grok_4_7),
    ] {
        assert!(
            GrokAdapter
                .context_cost(&payload, &|| std::sync::Arc::new(prices.clone()))
                .is_none(),
            "{label}: statusline prices nothing"
        );
        let context = GrokAdapter
            .observe_context("grok", &payload)
            .expect(label)
            .context;
        assert!(
            context.cost.is_none(),
            "{label}: observe_context sets no cost"
        );
        record.apply_context_refresh("grok", session_id, context, None, false);
        assert_eq!(
            record
                .context
                .cost
                .as_ref()
                .and_then(|cost| cost.total_cost_usd),
            Some(0.42),
            "{label}: statusline push keeps the turn-end session total"
        );
    }
}

#[test]
fn statusline_live_gauge_and_metadata_survive_changed_stat_local_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let grok_home = dir.path().join(".grok");
    let session_id = "019d0000-0000-7000-8000-000000000001";
    let session_dir = grok_home.join("agent-host/sessions").join(session_id);
    let pricing = dir.path().join("pricing.v1.sqlite");
    std::fs::create_dir_all(&session_dir).unwrap();
    crate::agents::PriceBook::write_fixture_cache(&pricing);

    let mut capture = grok_2_0_6_statusline_capture();
    capture["context_window"]["session_usage"]["output_tokens"] = json!(95);
    let push = GrokAdapter
        .observe_context("grok", &capture)
        .expect("statusline push");
    let mut record =
        crate::agents::context::record::AgentContextRecord::new("grok", session_id, push.context);

    std::fs::write(
        session_dir.join("meta.json"),
        json!({
            "schemaVersion": 1,
            "sessionId": session_id,
            "title": "Simple ping connectivity check",
            "workspacePaths": ["/workspace/project"]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        session_dir.join("usage.json"),
        json!({
            "sessionId": session_id,
            "updatedAt": "2026-12-01T23:25:17Z",
            "session": {
                "inputTokens": 30000,
                "outputTokens": 95,
                "cachedReadTokens": 5000,
                "cacheCreationTokens": 1000,
                "reasoningTokens": 25,
                "totalTokens": 30095,
                "modelCalls": 2,
                "turnCount": 1,
                "primaryModelId": "grok-4.7"
            },
            "turns": [{
                "turnNumber": 1,
                "endedAt": "2026-12-01T23:25:17Z",
                "turnId": "t1",
                "inputTokens": 30000,
                "outputTokens": 95,
                "cachedReadTokens": 5000,
                "cacheCreationTokens": 1000,
                "reasoningTokens": 25,
                "totalTokens": 30095,
                "modelCalls": 2,
                "turnCount": 1,
                "primaryModelId": "grok-4.7",
                "costUsdTicks": 3_500_000_000_i64,
                "modelUsage": {
                    "grok-4.7": {
                        "inputTokens": 30000,
                        "outputTokens": 95,
                        "cachedReadTokens": 5000,
                        "cacheCreationTokens": 1000,
                        "reasoningTokens": 25,
                        "totalTokens": 30095,
                        "modelCalls": 2,
                        "costUsdTicks": 3_500_000_000_i64
                    }
                }
            }]
        })
        .to_string(),
    )
    .unwrap();
    let sqlite = rusqlite::Connection::open(session_dir.join("session.sqlite")).unwrap();
    sqlite
        .execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT);")
        .unwrap();
    sqlite
        .execute(
            "INSERT INTO ItemTable (key, value) VALUES ('agentHost:turnModel', ?1)",
            [r#"{"modelId":"grok-4.7","parameters":[{"id":"context","value":"200k"}]}"#],
        )
        .unwrap();

    let login_env = BTreeMap::from([(
        "GROK_HOME".to_owned(),
        grok_home.to_string_lossy().into_owned(),
    )]);
    let refresh = GrokAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &LocalContextRefreshCtx {
                open_permission_since: None,
                prior_permission_settle: None,
                login_env: &login_env,
                agent_id: session_id,
                model_hint: None,
                prior_session_name: None,
                prior_model_display_name: None,
                current_transcript_path: None,
                prior_transcript_path: None,
                prior_transcript_stat: None,
                prior_spend_fold: None,
                prior_model_context_limits_key: None,
                shared_pricing_cache_path: &pricing,
            },
        )
        .expect("changed-stat local refresh");
    record.apply_local_refresh(&GROK_DESCRIPTOR, refresh, Timestamp::now());

    let tokens = record.context.tokens.as_ref().expect("tokens");
    let fill = crate::agents::context::reading::ContextFill::from_reading(
        tokens.reading().unwrap(),
        tokens.context_window_size,
    );
    assert_eq!(tokens.context_window_size, Some(256_000));
    assert_eq!(tokens.reading_tokens(), Some(20_345));
    assert_eq!(fill.display_percent(), Some(7));
    assert_eq!(
        record.context.model_display_name.as_deref(),
        Some("Grok 4.7")
    );
    assert_eq!(record.context.agent_version.as_deref(), Some("2.0.6"));
    assert_eq!(
        record.context.cost.as_ref().and_then(|c| c.total_cost_usd),
        Some(0.35)
    );
    let session = tokens.session_usage.as_ref().expect("merged session_usage");
    assert_eq!(session.input_tokens, Some(24_000));
    assert_eq!(session.output_tokens, Some(70));
    assert_eq!(session.cache_read_input_tokens, Some(5_000));
    assert_eq!(session.cache_creation_input_tokens, Some(1_000));
    assert_eq!(session.thinking_tokens, Some(25));
}

#[test]
fn statusline_push_model_and_effort_survive_changed_stat_local_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let grok_home = dir.path().join(".grok");
    let session_id = "019d0000-0000-7000-8000-000000000002";
    let session_dir = grok_home.join("agent-host/sessions").join(session_id);
    let pricing = dir.path().join("pricing.v1.sqlite");
    std::fs::create_dir_all(&session_dir).unwrap();
    crate::agents::PriceBook::write_fixture_cache(&pricing);

    std::fs::write(session_dir.join("grok-session-model"), "grok-4.7\n").unwrap();
    std::fs::write(session_dir.join("grok-session-effort"), "grok-4.7\nlow\n").unwrap();
    std::fs::write(
        session_dir.join("usage.json"),
        json!({
            "sessionId": session_id,
            "updatedAt": "2026-12-01T23:25:17Z",
            "session": {
                "inputTokens": 12000,
                "outputTokens": 60,
                "cachedReadTokens": 2000,
                "cacheCreationTokens": 0,
                "reasoningTokens": 10,
                "totalTokens": 12060,
                "modelCalls": 1,
                "turnCount": 1,
                "primaryModelId": "grok-4.7"
            },
            "turns": [{
                "turnNumber": 1,
                "endedAt": "2026-12-01T23:25:17Z",
                "turnId": "t1",
                "inputTokens": 12000,
                "outputTokens": 60,
                "cachedReadTokens": 2000,
                "cacheCreationTokens": 0,
                "reasoningTokens": 10,
                "totalTokens": 12060,
                "modelCalls": 1,
                "turnCount": 1,
                "primaryModelId": "grok-4.7",
                "costUsdTicks": 1_500_000_000_i64,
                "modelUsage": {
                    "grok-4.7": {
                        "inputTokens": 12000,
                        "outputTokens": 60,
                        "cachedReadTokens": 2000,
                        "cacheCreationTokens": 0,
                        "reasoningTokens": 10,
                        "totalTokens": 12060,
                        "modelCalls": 1,
                        "costUsdTicks": 1_500_000_000_i64
                    }
                }
            }]
        })
        .to_string(),
    )
    .unwrap();
    let sqlite = rusqlite::Connection::open(session_dir.join("session.sqlite")).unwrap();
    sqlite
        .execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT);")
        .unwrap();
    sqlite
        .execute(
            "INSERT INTO ItemTable (key, value) VALUES ('agentHost:turnModel', ?1)",
            [r#"{"modelId":"grok-4.7","parameters":[{"id":"context","value":"200k"}]}"#],
        )
        .unwrap();

    let login_env = BTreeMap::from([(
        "GROK_HOME".to_owned(),
        grok_home.to_string_lossy().into_owned(),
    )]);

    let push_payload = json!({
        "schema_version": 1,
        "session_id": session_id,
        "model": { "id": "grok-4.6", "display_name": "Grok 4.6" },
        "effort": { "level": "high" },
        "version": "2.0.7",
        "context_window": {
            "context_window_size": 256000,
            "context_tokens": 18000,
            "used_percentage": 7,
            "remaining_percentage": 93
        },
        "trigger": "state"
    });
    let push = GrokAdapter
        .observe_context("grok", &push_payload)
        .expect("push observation");
    let mut record =
        crate::agents::context::record::AgentContextRecord::new("grok", session_id, push.context);

    let refresh = GrokAdapter
        .local_context_refresh(
            RefreshTrigger::Hook("UserPromptSubmit"),
            &LocalContextRefreshCtx {
                open_permission_since: None,
                prior_permission_settle: None,
                login_env: &login_env,
                agent_id: session_id,
                model_hint: record.context.model_id.as_deref(),
                prior_session_name: record.context.session_name.as_deref(),
                prior_model_display_name: record.context.model_display_name.as_deref(),
                current_transcript_path: None,
                prior_transcript_path: None,
                prior_transcript_stat: None,
                prior_spend_fold: None,
                prior_model_context_limits_key: None,
                shared_pricing_cache_path: &pricing,
            },
        )
        .expect("changed-stat local refresh");
    record.apply_local_refresh(&GROK_DESCRIPTOR, refresh, Timestamp::now());

    assert_eq!(record.context.model_id.as_deref(), Some("grok-4.6"));
    assert_eq!(
        record.context.model_display_name.as_deref(),
        Some("Grok 4.6")
    );
    assert_eq!(record.context.effort.as_deref(), Some("high"));
    let tokens = record.context.tokens.as_ref().expect("tokens");
    let fill = crate::agents::context::reading::ContextFill::from_reading(
        tokens.reading().unwrap(),
        tokens.context_window_size,
    );
    assert_eq!(tokens.context_window_size, Some(256_000));
    assert_eq!(tokens.reading_tokens(), Some(18_000));
    assert_eq!(fill.display_percent(), Some(7));
    assert_eq!(
        record.context.cost.as_ref().and_then(|c| c.total_cost_usd),
        Some(0.15)
    );
    let session = tokens.session_usage.as_ref().expect("local session_usage");
    assert_eq!(session.output_tokens, Some(50));
    assert_eq!(session.thinking_tokens, Some(10));

    let mut no_push_record = crate::agents::context::record::AgentContextRecord::new(
        "grok",
        session_id,
        crate::agents::AgentContext::new("grok", Timestamp::now()),
    );
    let no_push_refresh = GrokAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &LocalContextRefreshCtx {
                open_permission_since: None,
                prior_permission_settle: None,
                login_env: &login_env,
                agent_id: session_id,
                model_hint: None,
                prior_session_name: None,
                prior_model_display_name: None,
                current_transcript_path: None,
                prior_transcript_path: None,
                prior_transcript_stat: None,
                prior_spend_fold: None,
                prior_model_context_limits_key: None,
                shared_pricing_cache_path: &pricing,
            },
        )
        .expect("no-push local refresh");
    no_push_record.apply_local_refresh(&GROK_DESCRIPTOR, no_push_refresh, Timestamp::now());
    assert_eq!(no_push_record.context.model_id.as_deref(), Some("grok-4.7"));
    assert_eq!(no_push_record.context.effort.as_deref(), Some("low"));
}

#[test]
fn stop_background_tasks_and_session_crons_park_and_report_shell_snapshots() {
    use crate::agents::BackgroundShellReport;

    let adapter = GrokAdapter;

    let absent = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({"sessionId": "s1", "promptId": "p1", "reason": "end_turn"}),
    );
    assert_eq!(
        absent.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: Some("p1".to_owned()),
        }
    );
    assert_eq!(absent.background_shells, None);

    let empty = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({
            "sessionId": "s1",
            "promptId": "p1",
            "reason": "end_turn",
            "backgroundTasks": [],
            "sessionCrons": []
        }),
    );
    assert_eq!(
        empty.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: Some("p1".to_owned()),
        }
    );
    assert_eq!(
        empty.background_shells,
        Some(BackgroundShellReport::Snapshot { shells: Vec::new() })
    );

    let running_shell = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({
            "hookEventName": "stop",
            "hook_event_name": "Stop",
            "sessionId": "s1",
            "session_id": "s1",
            "promptId": "p2",
            "reason": "end_turn",
            "backgroundTasks": [
                {"id": "850345", "type": "shell", "status": "running", "description": "probe sleep"}
            ],
            "background_tasks": [
                {"id": "850345", "type": "shell", "status": "running", "description": "probe sleep"}
            ],
            "sessionCrons": [],
            "session_crons": []
        }),
    );
    assert_eq!(
        running_shell.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: Some("p2".to_owned()),
        }
    );
    let Some(BackgroundShellReport::Snapshot { shells }) = &running_shell.background_shells else {
        panic!("expected background shell snapshot");
    };
    assert_eq!(shells.len(), 1);
    assert_eq!(shells[0].id, "850345");
    assert_eq!(shells[0].command, None);
    assert_eq!(shells[0].description.as_deref(), Some("probe sleep"));

    let mixed = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({
            "sessionId": "s1",
            "reason": "end_turn",
            "backgroundTasks": [
                {"id": "sh-1", "type": "shell", "status": "running", "command": "cargo test", "description": "tests"},
                {"id": "sh-done", "type": "shell", "status": "completed", "description": "finished"},
                {"id": "sh-fail", "type": "shell", "status": "failed", "description": "crashed"},
                {"id": "mon-1", "type": "monitor", "status": "running", "description": "watch logs"},
                {"id": "sub-1", "type": "subagent", "status": "running", "agentType": "explore"}
            ]
        }),
    );
    assert!(matches!(
        mixed.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            ..
        }
    ));
    let Some(BackgroundShellReport::Snapshot { shells }) = &mixed.background_shells else {
        panic!("expected shell snapshot");
    };
    assert_eq!(shells.len(), 1);
    assert_eq!(shells[0].id, "sh-1");
    assert_eq!(shells[0].command.as_deref(), Some("cargo test"));
    assert_eq!(shells[0].description.as_deref(), Some("tests"));

    let non_shell = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({
            "sessionId": "s1",
            "reason": "end_turn",
            "backgroundTasks": [
                {"id": "mon-1", "type": "monitor", "status": "running", "description": "watch"}
            ]
        }),
    );
    assert!(matches!(
        non_shell.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            ..
        }
    ));
    assert_eq!(
        non_shell.background_shells,
        Some(BackgroundShellReport::Snapshot { shells: Vec::new() })
    );

    let finished = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({
            "sessionId": "s1",
            "reason": "end_turn",
            "backgroundTasks": [
                {"id": "sh-1", "type": "shell", "status": "completed", "description": "done"},
                {"id": "sh-2", "type": "shell", "status": "failed", "description": "err"}
            ]
        }),
    );
    assert!(matches!(
        finished.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            ..
        }
    ));
    assert_eq!(
        finished.background_shells,
        Some(BackgroundShellReport::Snapshot { shells: Vec::new() })
    );

    let cron_only = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({
            "sessionId": "s1",
            "reason": "end_turn",
            "sessionCrons": [
                {"id": "cron-1", "schedule": "0 9 * * 1-5", "recurring": true, "prompt": "check build"}
            ]
        }),
    );
    assert!(matches!(
        cron_only.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            ..
        }
    ));
    assert_eq!(cron_only.background_shells, None);

    let drift = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({
            "sessionId": "s1",
            "promptId": "p-drift",
            "reason": "end_turn",
            "backgroundTasks": [
                {"id": "t1", "type": "shell", "status": "running", "description": 42},
                "not-an-object",
                {"id": "t2", "type": "shell", "status": 99, "command": true}
            ],
            "sessionCrons": [123]
        }),
    );
    assert_eq!(
        drift.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: Some("p-drift".to_owned()),
        }
    );
    let Some(BackgroundShellReport::Snapshot { shells }) = &drift.background_shells else {
        panic!("expected shell snapshot despite entry field drift");
    };
    assert_eq!(
        shells.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        ["t1", "t2"]
    );
    assert_eq!(shells[0].description, None);

    let bad_arrays = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({
            "sessionId": "s1",
            "promptId": "p-bad",
            "reason": "end_turn",
            "backgroundTasks": "unexpected",
            "sessionCrons": 42
        }),
    );
    assert_eq!(
        bad_arrays.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: Some("p-bad".to_owned()),
        }
    );
    assert_eq!(bad_arrays.background_shells, None);

    let child_stop = hook_lifecycle(
        &adapter,
        "Stop",
        &json!({
            "sessionId": "child-1",
            "subagentType": "explore",
            "reason": "end_turn",
            "backgroundTasks": [
                {"id": "850345", "type": "shell", "status": "running", "description": "probe sleep"}
            ],
            "sessionCrons": [{"id": "c1"}]
        }),
    );
    assert_eq!(
        child_stop.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        }
    );
    assert_eq!(child_stop.background_shells, None);

    let shutdown_stop = hook_output(
        &adapter,
        "Stop",
        &json!({
            "sessionId": "s1",
            "reason": "shutdown",
            "backgroundTasks": [
                {"id": "850345", "type": "shell", "status": "running", "description": "probe sleep"}
            ]
        }),
    );
    assert!(shutdown_stop.lifecycle().is_none());
}

#[test]
fn live_background_shell_sequence_settles_unparked_with_empty_shells_and_no_ask() {
    use crate::agents::lifecycle::{LifecycleState, PriorTurnIds, TurnPhase, step, turn_ids_after};
    use crate::agents::{AgentStatus, BackgroundShellReport, ParkDemotion};

    let adapter = GrokAdapter;
    let t0 = Timestamp::from_second(1_000).unwrap();
    let t1 = Timestamp::from_second(1_010).unwrap();
    let t2 = Timestamp::from_second(1_020).unwrap();
    let t3 = Timestamp::from_second(1_080).unwrap();
    let t4 = Timestamp::from_second(1_110).unwrap();
    let t5 = Timestamp::from_second(1_115).unwrap();

    let mut state = crate::testkit::agent_state("grok", "s1", t0);
    let mut started_turn: Option<String> = None;
    let mut superseded_turn: Option<String> = None;
    let mut closed_turn: Option<String> = None;

    let apply_lifecycle = |state: &mut crate::agents::AgentState,
                           started_turn: &mut Option<String>,
                           superseded_turn: &mut Option<String>,
                           closed_turn: &mut Option<String>,
                           at: Timestamp,
                           event: &str,
                           payload: &Value| {
        let obs = hook_lifecycle(&adapter, event, payload);
        let prev = LifecycleState {
            status: state.status,
            phase: state.phase,
            compacting: state.compacting_since.is_some(),
        };
        let ids = PriorTurnIds {
            started: started_turn.as_deref(),
            superseded: superseded_turn.as_deref(),
            closed: closed_turn.as_deref(),
        };
        let transition = step(Some(&prev), None, ids, &obs.signal);
        let (next_started, next_superseded, next_closed) =
            turn_ids_after(ids, &obs.signal, transition.opened_turn);
        *started_turn = next_started;
        *superseded_turn = next_superseded;
        *closed_turn = next_closed;
        state.status = transition.next.status;
        state.phase = transition.next.phase;
        state.last_activity = at;
        if let Some(report) = &obs.background_shells {
            report.apply(&mut state.background_shells);
        }
        obs
    };

    apply_lifecycle(
        &mut state,
        &mut started_turn,
        &mut superseded_turn,
        &mut closed_turn,
        t1,
        "UserPromptSubmit",
        &json!({"sessionId": "s1", "promptId": "p1", "prompt": "run probe sleep in bg"}),
    );
    assert_eq!(state.status, AgentStatus::Running);
    assert_eq!(state.phase, TurnPhase::Reasoning);

    apply_lifecycle(
        &mut state,
        &mut started_turn,
        &mut superseded_turn,
        &mut closed_turn,
        t2,
        "Stop",
        &json!({
            "sessionId": "s1",
            "promptId": "p1",
            "reason": "end_turn",
            "backgroundTasks": [
                {"id": "850345", "type": "shell", "status": "running", "description": "probe sleep"}
            ],
            "sessionCrons": []
        }),
    );
    assert_eq!(state.status, AgentStatus::Running);
    assert_eq!(state.phase, TurnPhase::Parked);
    assert_eq!(state.background_shells.len(), 1);
    assert_eq!(state.background_shells[0].id, "850345");
    assert_eq!(
        state.background_shells[0].description.as_deref(),
        Some("probe sleep")
    );
    assert_eq!(state.background_shells[0].command, None);

    let mut idle_out = hook_output(
        &adapter,
        "Notification",
        &json!({
            "sessionId": "s1",
            "notificationType": "idle_prompt",
            "timestamp": t3.to_string()
        }),
    );
    assert_eq!(idle_out.class(), AgentHookClass::Lifecycle);
    assert_eq!(idle_out.ask_kind(), None);
    assert!(idle_out.lifecycle().is_none());
    state.context = Some(
        idle_out
            .take_observed_context()
            .expect("idle settle")
            .context,
    );
    let (card_status, card_phase, _) = state.rowless_card(&ParkDemotion::default(), t3);
    assert_eq!(card_status, AgentStatus::Running);
    assert_eq!(card_phase, TurnPhase::Parked);

    let mut complete_out = hook_output(
        &adapter,
        "Notification",
        &json!({
            "sessionId": "s1",
            "notificationType": "task_complete",
            "message": "Background task completed: 850345",
            "timestamp": t4.to_string()
        }),
    );
    assert_eq!(complete_out.class(), AgentHookClass::Lifecycle);
    assert_eq!(complete_out.ask_kind(), None);
    assert!(complete_out.lifecycle().is_none());
    assert!(complete_out.take_observed_context().is_none());

    let final_stop = apply_lifecycle(
        &mut state,
        &mut started_turn,
        &mut superseded_turn,
        &mut closed_turn,
        t5,
        "Stop",
        &json!({
            "sessionId": "s1",
            "promptId": "p-wake",
            "reason": "end_turn",
            "backgroundTasks": [],
            "sessionCrons": []
        }),
    );
    assert_eq!(
        final_stop.background_shells,
        Some(BackgroundShellReport::Snapshot { shells: Vec::new() })
    );
    assert_eq!(state.status, AgentStatus::Success);
    assert_eq!(state.phase, TurnPhase::Idle);
    assert!(state.background_shells.is_empty());
    assert!(!state.holds_open_turn());
    let (final_status, final_phase, _) = state.rowless_card(&ParkDemotion::default(), t5);
    assert_eq!(final_status, AgentStatus::Success);
    assert_eq!(final_phase, TurnPhase::Idle);
}

#[test]
fn launch_plan_permission_system_prompt_and_max_turns_match_grok_2_0_7() {
    use crate::agents::{PermissionMode, PresetField};

    let launch = GROK_DESCRIPTOR.launch;
    assert_eq!(
        launch.permission_args(PermissionMode::Ask),
        ["--permission-mode", "default"]
    );
    assert_eq!(
        launch.permission_args(PermissionMode::Auto),
        ["--permission-mode", "auto"]
    );
    assert_eq!(
        launch.permission_args(PermissionMode::Plan),
        ["--permission-mode", "plan"]
    );
    assert_eq!(launch.permission_args(PermissionMode::Yolo), ["--yolo"]);

    for raw in [
        vec!["--permission-mode".to_owned(), "acceptEdits".to_owned()],
        vec!["--permission-mode=dontAsk".to_owned()],
        vec!["--always-approve".to_owned()],
        vec!["--yolo".to_owned()],
        vec!["--dangerously-skip-permissions".to_owned()],
    ] {
        let mut args = raw.clone();
        assert_eq!(
            launch.settle_permission_mode(&mut args, None, Some(PermissionMode::Auto)),
            None,
            "raw flag {raw:?} should yield default"
        );
        assert_eq!(args, raw);
    }

    assert!(launch.takes_system_prompt());
    let matcher = launch
        .preset_arg_matcher(PresetField::SystemPromptFile)
        .expect("system prompt file matcher");
    assert_eq!(
        matcher,
        crate::agents::PresetArgMatcher::Flag(vec![
            "--system-prompt-file".to_owned(),
            "--system-prompt".to_owned(),
            "--system-prompt-override".to_owned(),
        ])
    );
    let mut args: Vec<String> = [
        "--system-prompt-file",
        "a.md",
        "--system-prompt",
        "override",
        "--system-prompt-override=literal",
        "--model",
        "grok-4.7",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    matcher.remove_occurrences(&mut args);
    assert_eq!(args, ["--model", "grok-4.7"]);

    assert_eq!(launch.max_turns_args(3), None);
}

#[test]
fn definition_tools_render_only_verified_names_and_drop_unknowns() {
    use crate::agents::tools::{ToolNotice, ToolSet, applied_tools, render_launch_tool_args};

    let parse = |items: &[&str]| {
        ToolSet::parse(
            &items
                .iter()
                .map(|item| (*item).to_owned())
                .collect::<Vec<_>>(),
        )
        .unwrap()
    };

    let verified = parse(&[
        "Bash",
        "Read",
        "Edit",
        "MultiEdit",
        "NotebookEdit",
        "Write",
        "Grep",
        "Glob",
        "LS",
        "Task",
        "Agent",
        "AskUserQuestion",
        "TodoWrite",
        "Skill",
        "WebFetch",
        "WebSearch",
        "Shell",
        "Await",
        "StrReplace",
        "EditNotebook",
        "Delete",
        "AskQuestion",
        "Execute",
        "SwitchMode",
        "CreateGoal",
    ]);
    let (argv, notices) = render_launch_tool_args("grok", Some(&verified), None).unwrap();
    assert_eq!(
        argv,
        [
            "--tools",
            "Bash,Read,Edit,MultiEdit,NotebookEdit,Write,Grep,Glob,LS,Task,Agent,AskUserQuestion,TodoWrite,Skill,WebFetch,WebSearch,Shell,Await,StrReplace,EditNotebook,Delete,AskQuestion,Execute,SwitchMode,CreateGoal",
        ]
    );
    assert!(notices.is_empty(), "{notices:?}");

    let mixed = parse(&["Read(src/**)", "Nope(x)", "Bash(git *)", "UpdateGoal"]);
    let (argv, notices) = render_launch_tool_args("grok", Some(&mixed), None).unwrap();
    assert_eq!(argv, ["--tools", "Read,Bash"]);
    assert_eq!(
        notices,
        [
            ToolNotice::Dropped(vec!["Nope".to_owned(), "UpdateGoal".to_owned()]),
            ToolNotice::Restrictions(vec!["Read".to_owned(), "Bash".to_owned()]),
        ]
    );
    assert_eq!(
        applied_tools(
            "grok",
            &[
                "Read(src/**)".to_owned(),
                "Nope(x)".to_owned(),
                "Bash(git *)".to_owned(),
            ]
        ),
        Some(vec!["Read(src/**)".to_owned(), "Bash(git *)".to_owned()])
    );

    let all_unknown = parse(&["Nope", "UnknownTool"]);
    let (argv, notices) = render_launch_tool_args("grok", Some(&all_unknown), None).unwrap();
    assert!(argv.is_empty(), "{argv:?}");
    assert_eq!(
        notices,
        [
            ToolNotice::Dropped(vec!["Nope".to_owned(), "UnknownTool".to_owned()]),
            ToolNotice::NotApplied,
        ]
    );
    assert_eq!(applied_tools("grok", &["Nope".to_owned()]), None);

    let empty = parse(&[]);
    let (argv, notices) = render_launch_tool_args("grok", Some(&empty), None).unwrap();
    assert!(argv.is_empty(), "{argv:?}");
    assert_eq!(notices, [ToolNotice::NotApplied]);
}

#[test]
fn allowed_tools_and_routine_grants_render_safe_allow_flags_only() {
    use crate::agents::capabilities::LaunchSettingsRequest;
    use crate::agents::skills::ToolRules;
    use crate::config::ToolRule;

    assert!(matches!(
        GROK_DESCRIPTOR.tool_rules,
        ToolRules::Settings { .. }
    ));

    let parse_rules = |items: &[&str]| -> Vec<ToolRule> {
        items.iter().map(|item| item.parse().unwrap()).collect()
    };

    let accepted = parse_rules(&[
        "Read",
        "Bash",
        "Task",
        "Skill",
        "Bash(git status:*)",
        "Shell(rimz message:*)",
        "Read(~/notes)",
        "Edit(src/**)",
        "Write(src/**)",
        "Grep(foo)",
        "Glob(*.rs)",
        "WebFetch(domain:example.com)",
        "WebSearch(rust)",
        "MCPTool(rimz__*)",
        "mcp__github",
        "mcp__rimz__ping",
        "mcp__rimz__*",
    ]);
    assert!(
        GROK_DESCRIPTOR
            .tool_rules
            .untranslated(&accepted)
            .is_empty(),
        "every safe rule must translate"
    );

    let rejected = parse_rules(&[
        "Task(explore)",
        "MultiEdit(src/**)",
        "NotebookEdit(nb.ipynb)",
        "Agent(Explore)",
        "TodoWrite(x)",
        "AskUserQuestion(x)",
        "Skill(rimz-reflect)",
        "Execute(ls)",
        "bash(git *)",
        "read",
        "mcp__",
        "mcp__rimz__",
        "mcp__github(foo)",
    ]);
    assert_eq!(
        GROK_DESCRIPTOR.tool_rules.untranslated(&rejected).len(),
        rejected.len(),
        "every unsafe specifier or lowercase rule must be left out"
    );

    let mut mixed = accepted.clone();
    mixed.extend(rejected.clone());
    mixed.push("Read(~/notes)".parse().unwrap());

    let dir = tempfile::tempdir().unwrap();
    let routine_dirs = [dir.path().join("tmp"), dir.path().join("shared")];
    let env = BTreeMap::new();
    let request = LaunchSettingsRequest {
        login_env: &env,
        allowed_skills: &[],
        allowed_tools: &mixed,
        routine_rimz_dirs: Some(&routine_dirs),
        skill_home: None,
        skill_chain: None,
        notes_dirs: &[],
        added_dirs: &[],
        permission_roots: None,
        isolation: crate::config::Isolation::Host,
        disable_native_idle_compaction: false,
        enable_native_auto_continue: false,
        fast: None,
    };
    let mut extra_args = Vec::new();
    let mut artifact = None;
    GrokAdapter
        .configure_launch_settings(
            &request,
            (dir.path(), dir.path()),
            &mut extra_args,
            &mut artifact,
        )
        .unwrap();
    assert!(
        artifact.is_none(),
        "grok uses --allow flags, no settings artifact"
    );

    let mut expected = Vec::new();
    for rule in &accepted {
        expected.extend(["--allow".to_owned(), rule.to_string()]);
    }
    for prefix in crate::agents::ROUTINE_RIMZ_PREFIXES {
        let formatted = format!("Bash({prefix}:*)");
        if !accepted.iter().any(|rule| rule.to_string() == formatted) {
            expected.extend(["--allow".to_owned(), formatted]);
        }
    }
    assert_eq!(extra_args, expected);
    assert!(
        !extra_args.iter().any(|arg| arg.starts_with("Skill(")),
        "routine grants must emit no Skill(...) rules on Grok"
    );
}

#[test]
fn configure_launch_args_disables_native_subagents_and_ask_and_merges_disallowed_tools() {
    use crate::agents::capabilities::{LaunchArgsRequest, LaunchCapability};

    let env = BTreeMap::new();
    let cwd = Path::new("/workspace");
    let make_request = |disable_native_subagents, disable_native_ask| LaunchArgsRequest {
        disable_native_lsp: false,
        disable_native_subagents,
        disable_native_ask,
        disable_native_sandbox: false,
        login_env: &env,
        cwd,
        main_root: None,
        permission_roots: None,
        added_dirs: &[],
        isolation: crate::config::Isolation::Host,
    };

    let mut args = vec!["--model".to_owned(), "grok-4".to_owned()];
    GrokAdapter.configure_launch_args(&make_request(false, false), &mut args);
    assert_eq!(args, ["--model", "grok-4"]);

    let mut args = vec!["--model".to_owned(), "grok-4".to_owned()];
    GrokAdapter.configure_launch_args(&make_request(true, false), &mut args);
    assert_eq!(args, ["--model", "grok-4", "--no-subagents"]);
    GrokAdapter.configure_launch_args(&make_request(true, false), &mut args);
    assert_eq!(args, ["--model", "grok-4", "--no-subagents"]);

    let mut args = Vec::new();
    GrokAdapter.configure_launch_args(&make_request(false, true), &mut args);
    assert_eq!(args, ["--disallowed-tools", "AskQuestion"]);

    let mut args = vec!["--tools".to_owned(), "Read,AskUserQuestion".to_owned()];
    GrokAdapter.configure_launch_args(&make_request(true, true), &mut args);
    assert_eq!(
        args,
        [
            "--tools",
            "Read,AskUserQuestion",
            "--no-subagents",
            "--disallowed-tools",
            "AskQuestion",
        ]
    );

    let mut args = vec![
        "--disallowed-tools".to_owned(),
        "Shell".to_owned(),
        "--model".to_owned(),
        "grok-4".to_owned(),
        "--disallowed-tools=Delete,Shell".to_owned(),
    ];
    GrokAdapter.configure_launch_args(&make_request(false, true), &mut args);
    assert_eq!(
        args,
        [
            "--model",
            "grok-4",
            "--disallowed-tools",
            "Shell,Delete,AskQuestion",
        ]
    );

    let mut args = vec![
        "--disallowed-tools".to_owned(),
        "Shell,AskQuestion".to_owned(),
    ];
    GrokAdapter.configure_launch_args(&make_request(false, true), &mut args);
    assert_eq!(args, ["--disallowed-tools", "Shell,AskQuestion"]);
}

#[test]
fn mcp_tool_load_reports_default_regardless_of_launch_env_marks() {
    use crate::agents::capabilities::LaunchCapability;

    let env = BTreeMap::from([("RIMZ_MCP_SERVE".to_owned(), "rimz-lsp:always".to_owned())]);
    assert_eq!(GrokAdapter.mcp_tool_load(&env, "lsp"), Some("default"));
    assert_eq!(GrokAdapter.mcp_tool_load(&env, "guide"), Some("default"));
}

#[test]
fn child_stops_report_native_child_outcome() {
    use crate::agents::SubagentOutcome;

    let adapter = GrokAdapter;
    assert_eq!(
        hook_lifecycle(
            &adapter,
            "SubagentStop",
            &json!({"sessionId":"child-1","subagentId":"child-1","subagentType":"explore","phase":"gate"}),
        )
        .subagent_outcome,
        Some(SubagentOutcome::Succeeded)
    );
    assert_eq!(
        hook_lifecycle(
            &adapter,
            "Stop",
            &json!({"sessionId":"child-1","subagentType":"explore","reason":"end_turn"}),
        )
        .subagent_outcome,
        Some(SubagentOutcome::Succeeded)
    );
    assert_eq!(
        hook_lifecycle(
            &adapter,
            "StopFailure",
            &json!({"sessionId":"child-1","subagentType":"explore","error":"server_error"}),
        )
        .subagent_outcome,
        Some(SubagentOutcome::Failed)
    );
    for (cancelled_by, errored) in [("user", false), ("runtime", true)] {
        let obs = hook_lifecycle(
            &adapter,
            "StopCancelled",
            &json!({"sessionId":"child-1","subagentType":"explore","reason":"no_progress","cancelledBy":cancelled_by}),
        );
        assert_eq!(
            obs.signal,
            LifecycleSignal::TurnEnded {
                errored,
                parked_on_background: false,
                turn_id: None,
            },
            "cancelledBy={cancelled_by}"
        );
        assert_eq!(
            obs.subagent_outcome,
            Some(SubagentOutcome::Cancelled),
            "cancelledBy={cancelled_by}"
        );
    }
    for (event, payload) in [
        ("Stop", json!({"sessionId":"root-1","reason":"end_turn"})),
        (
            "StopFailure",
            json!({"sessionId":"root-1","error":"server_error"}),
        ),
        (
            "StopCancelled",
            json!({"sessionId":"root-1","reason":"user_interrupt","cancelledBy":"user"}),
        ),
    ] {
        assert_eq!(
            hook_lifecycle(&adapter, event, &payload).subagent_outcome,
            None,
            "root {event}"
        );
    }
}

#[test]
fn subagent_id_without_subagent_type_isolates_child_session_end_and_stops() {
    use crate::agents::SubagentOutcome;

    let adapter = GrokAdapter;

    assert!(
        hook_observation(
            &adapter,
            "SessionEnd",
            &json!({"sessionId":"s1","subagentId":"c1","reason":"shutdown"}),
        )
        .is_none(),
        "child SessionEnd with subagentId alone must not end the session"
    );

    let cancelled = hook_lifecycle(
        &adapter,
        "StopCancelled",
        &json!({"sessionId":"s1","subagentId":"c1","cancelledBy":"user"}),
    );
    assert_eq!(
        cancelled.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        }
    );
    assert_eq!(cancelled.subagent_outcome, Some(SubagentOutcome::Cancelled));

    let stopped = hook_output(
        &adapter,
        "Stop",
        &json!({
            "sessionId": "s1",
            "subagentId": "c1",
            "reason": "end_turn",
            "lastAssistantMessage": "child answer",
            "backgroundTasks": [],
        }),
    );
    let stopped_obs = stopped.lifecycle().unwrap();
    assert_eq!(
        stopped_obs.subagent_outcome,
        Some(SubagentOutcome::Succeeded)
    );
    assert!(stopped_obs.background_shells.is_none());
    assert_eq!(stopped.final_message(), None);

    let failed = hook_output(
        &adapter,
        "StopFailure",
        &json!({
            "sessionId": "s1",
            "subagentId": "c1",
            "error": "server_error",
            "lastAssistantMessage": "child partial",
        }),
    );
    assert_eq!(
        failed.lifecycle().unwrap().subagent_outcome,
        Some(SubagentOutcome::Failed)
    );
    assert_eq!(failed.final_message(), None);
}

#[test]
fn live_permission_mode_decodes_root_hooks_isolates_children_and_preserves_granted_mode() {
    use crate::agents::{LivePermissionMode, PermissionMode};

    let adapter = GrokAdapter;
    for (raw, expected_live, expected_granted) in [
        (
            "plan",
            Some(LivePermissionMode::Plan),
            Some(PermissionMode::Plan),
        ),
        (
            "default",
            Some(LivePermissionMode::Ask),
            Some(PermissionMode::Ask),
        ),
        ("acceptEdits", Some(LivePermissionMode::AcceptEdits), None),
        (
            "auto",
            Some(LivePermissionMode::Auto),
            Some(PermissionMode::Auto),
        ),
        (
            "bypassPermissions",
            Some(LivePermissionMode::Yolo),
            Some(PermissionMode::Yolo),
        ),
        ("dontAsk", None, None),
        ("unknown-future", None, None),
    ] {
        let mode_only = hook_output(
            &adapter,
            "SessionStart",
            &json!({
                "sessionId": "grok-root",
                "permissionMode": raw,
            }),
        );
        assert_eq!(
            mode_only
                .observed_context()
                .and_then(|obs| obs.context.permission_mode),
            expected_live,
            "SessionStart raw={raw}"
        );

        let perm = hook_output(
            &adapter,
            "Notification",
            &json!({
                "sessionId": "grok-root",
                "notificationType": "permission_prompt",
                "message": "Tool permission requested",
                "permissionMode": raw,
            }),
        );
        assert_eq!(
            perm.observed_context()
                .and_then(|obs| obs.context.permission_mode),
            expected_live,
            "Notification live raw={raw}"
        );
        let LifecycleSignal::AwaitingInput { granted_mode, .. } = perm.lifecycle().unwrap().signal
        else {
            panic!("permission_prompt must emit AwaitingInput");
        };
        assert_eq!(granted_mode, expected_granted, "granted_mode raw={raw}");
    }

    let snake_only = hook_output(
        &adapter,
        "UnknownFutureHook",
        &json!({
            "sessionId": "grok-root",
            "permission_mode": "plan",
        }),
    );
    assert_eq!(
        snake_only
            .observed_context()
            .and_then(|obs| obs.context.permission_mode),
        Some(LivePermissionMode::Plan)
    );

    let blank_camel = hook_output(
        &adapter,
        "UnknownFutureHook",
        &json!({
            "sessionId": "grok-root",
            "permissionMode": "  ",
            "permission_mode": "plan",
        }),
    );
    assert_eq!(
        blank_camel
            .observed_context()
            .and_then(|obs| obs.context.permission_mode),
        Some(LivePermissionMode::Plan)
    );

    let snake_perm = hook_output(
        &adapter,
        "Notification",
        &json!({
            "sessionId": "grok-root",
            "notificationType": "permission_prompt",
            "message": "Tool permission requested",
            "permission_mode": "auto",
        }),
    );
    assert_eq!(
        snake_perm
            .observed_context()
            .and_then(|obs| obs.context.permission_mode),
        Some(LivePermissionMode::Auto)
    );
    let LifecycleSignal::AwaitingInput { granted_mode, .. } =
        snake_perm.lifecycle().unwrap().signal
    else {
        panic!("snake_case permission_prompt must emit AwaitingInput");
    };
    assert_eq!(granted_mode, Some(PermissionMode::Auto));

    let idle_with_mode = hook_output(
        &adapter,
        "Notification",
        &json!({
            "sessionId": "grok-root",
            "notificationType": "idle_prompt",
            "timestamp": "2026-12-12T00:00:05Z",
            "permissionMode": "auto",
        }),
    );
    let obs = idle_with_mode.observed_context().unwrap();
    assert_eq!(obs.context.permission_mode, Some(LivePermissionMode::Auto));
    assert!(obs.context.settle.is_some());

    let idle_with_subagent_id = hook_output(
        &adapter,
        "Notification",
        &json!({
            "sessionId": "grok-root",
            "subagentId": "child-1",
            "notificationType": "idle_prompt",
            "timestamp": "2026-12-12T00:00:06Z",
            "permissionMode": "default",
        }),
    );
    let idle_subagent_obs = idle_with_subagent_id
        .observed_context()
        .expect("idle_prompt without subagentType still settles");
    assert!(idle_subagent_obs.context.settle.is_some());
    assert_eq!(
        idle_subagent_obs.context.permission_mode, None,
        "child subagentId still isolates live permission mode"
    );

    let missing = hook_output(&adapter, "SessionStart", &json!({"sessionId": "grok-root"}));
    assert_eq!(
        missing
            .observed_context()
            .and_then(|obs| obs.context.permission_mode),
        None
    );

    for (event, payload) in [
        (
            "SubagentStart",
            json!({
                "sessionId": "grok-root",
                "subagentId": "child-1",
                "subagentType": "explore",
                "permissionMode": "default",
            }),
        ),
        (
            "Stop",
            json!({
                "sessionId": "grok-root",
                "subagentId": "child-1",
                "subagentType": "explore",
                "permissionMode": "default",
            }),
        ),
    ] {
        let child = hook_output(&adapter, event, &payload);
        assert_eq!(
            child.observed_context(),
            None,
            "child hook {event} must not clobber root live mode"
        );
    }
}

#[test]
fn unmapped_live_permission_mode_clears_stored_mode_while_children_stay_isolated() {
    use crate::agents::context::record::AgentContextRecord;
    use crate::agents::{AgentContext, LivePermissionMode};

    let adapter = GrokAdapter;
    let at = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    let mut record = AgentContextRecord::new("grok", "grok-root", AgentContext::new("grok", at));

    let yolo = hook_output(
        &adapter,
        "SessionStart",
        &json!({
            "sessionId": "grok-root",
            "permissionMode": "bypassPermissions",
        }),
    )
    .take_observed_context()
    .expect("bypassPermissions emits observed context");
    assert!(record.merge_context_observation("grok", yolo, at));
    assert_eq!(
        record.context.permission_mode,
        Some(LivePermissionMode::Yolo)
    );

    let child_idle = hook_output(
        &adapter,
        "Notification",
        &json!({
            "sessionId": "grok-root",
            "subagentId": "child-1",
            "notificationType": "idle_prompt",
            "timestamp": "2026-12-12T00:00:06Z",
            "permissionMode": "dontAsk",
        }),
    )
    .take_observed_context()
    .expect("idle_prompt without subagentType still settles");
    record.merge_context_observation("grok", child_idle, at);
    assert_eq!(
        record.context.permission_mode,
        Some(LivePermissionMode::Yolo),
        "child hook must not clear root live permission mode"
    );

    let unmapped = hook_output(
        &adapter,
        "PreToolUse",
        &json!({
            "sessionId": "grok-root",
            "permissionMode": "dontAsk",
        }),
    )
    .take_observed_context()
    .expect("unmapped permissionMode emits a clearing context observation");
    assert!(record.merge_context_observation("grok", unmapped, at));
    assert_eq!(
        record.context.permission_mode, None,
        "unmapped permissionMode must clear stored live mode"
    );
}

#[test]
fn root_session_end_decodes_shutdown_and_child_end_is_ignored() {
    use crate::agents::SessionEndReason;

    let adapter = GrokAdapter;
    for (raw, expected) in [
        (Some("shutdown"), Some(SessionEndReason::Shutdown)),
        (Some("unknown"), None),
        (None, None),
    ] {
        let mut payload = json!({
            "sessionId": "grok-root",
            "cwd": "/workspace/sample",
            "hookEventName": "SessionEnd",
        });
        if let Some(reason) = raw {
            payload["reason"] = json!(reason);
        }
        let obs = hook_lifecycle(&adapter, "SessionEnd", &payload);
        assert_eq!(obs.signal, LifecycleSignal::Ended, "{payload}");
        assert_eq!(obs.end_reason, expected, "{payload}");
    }

    let child = hook_output(
        &adapter,
        "SessionEnd",
        &json!({
            "sessionId": "grok-root",
            "subagentId": "child-1",
            "subagentType": "explore",
            "reason": "shutdown",
        }),
    );
    assert!(child.lifecycle().is_none());
}

#[test]
fn blank_hook_fields_fall_back_or_read_as_absent() {
    let adapter = GrokAdapter;

    let worktree_fallback = hook_output(
        &adapter,
        "SessionStart",
        &json!({
            "sessionId": "s1",
            "workspaceRoot": "   ",
            "cwd": "/repo",
        }),
    );
    assert_eq!(worktree_fallback.worktree_path(), Some("/repo"));
    assert_eq!(
        worktree_fallback
            .lifecycle()
            .unwrap()
            .worktree_path
            .as_deref(),
        Some("/repo")
    );

    let blank_worktree = hook_output(
        &adapter,
        "SessionStart",
        &json!({
            "sessionId": "s1",
            "workspaceRoot": "",
            "cwd": "   ",
        }),
    );
    assert_eq!(blank_worktree.worktree_path(), None);
    assert_eq!(blank_worktree.lifecycle().unwrap().worktree_path, None);

    let subagent_type_fallback = hook_lifecycle(
        &adapter,
        "SubagentStart",
        &json!({
            "sessionId": "s1",
            "subagentId": "c1",
            "description": "   ",
            "subagentType": "explore",
        }),
    );
    assert_eq!(subagent_type_fallback.task.as_deref(), Some("explore"));

    let agent_type_fallback = hook_lifecycle(
        &adapter,
        "SubagentStart",
        &json!({
            "sessionId": "s1",
            "subagentId": "c1",
            "description": "",
            "subagentType": "   ",
            "agentType": "coder",
        }),
    );
    assert_eq!(agent_type_fallback.task.as_deref(), Some("coder"));

    let blank_task = hook_lifecycle(
        &adapter,
        "SubagentStart",
        &json!({
            "sessionId": "s1",
            "subagentId": "c1",
            "description": "",
            "subagentType": " ",
            "agentType": "  ",
        }),
    );
    assert_eq!(blank_task.task, None);

    let blank_session = hook_output(
        &adapter,
        "UserPromptSubmit",
        &json!({
            "sessionId": "   ",
            "prompt": "hello",
        }),
    );
    assert_eq!(blank_session.event_agent_id(), None);
    assert_eq!(blank_session.context_agent_id(), None);
    assert_eq!(blank_session.lifecycle().unwrap().agent_id, None);

    let tmp = tempfile::TempDir::new().unwrap();
    let mut env = BTreeMap::new();
    env.insert(
        "GROK_HOME".to_owned(),
        tmp.path().to_string_lossy().into_owned(),
    );
    let blank_model = adapter
        .decode_hook(
            "SessionStart",
            &json!({
                "sessionId": "s-blank-model",
                "modelId": "   ",
            }),
            &env,
        )
        .unwrap();
    assert_eq!(blank_model.lifecycle().unwrap().launch.model, None);
}
