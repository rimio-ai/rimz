use std::path::Path;

use serde_json::json;

use super::*;
use crate::agents::lifecycle::{PriorTurnIds, TransitionKind, step};
use crate::agents::testkit::{hook_lifecycle, hook_observation, hook_output, hook_signal};
use crate::agents::{AgentHookClass, AgentStatus, TurnErrorClass};

#[test]
fn child_wires_join_fleet_and_seat_spending_sources() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("sessions/bucket/s1/agents/main/wire.jsonl");
    let child = dir
        .path()
        .join("sessions/bucket/s1/agents/child/wire.jsonl");
    for path in [&main, &child] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    let mut expected = vec![main.clone(), child];
    expected.sort();
    let mut fleet = spending_sources_at(dir.path())
        .iter()
        .flat_map(|source| source.complete_files())
        .collect::<Vec<_>>();
    fleet.sort();
    assert_eq!(fleet, expected);
    let mut seat = KimiAdapter.session_spend_transcripts("s1", Some(&main), &BTreeMap::new());
    seat.sort();
    assert_eq!(seat, expected);
}

#[test]
fn child_spend_growth_refreshes_parent_cost_without_double_counting_completion() {
    use std::io::Write as _;
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("s1/agents/main/wire.jsonl");
    let child = dir.path().join("s1/agents/child/wire.jsonl");
    std::fs::create_dir_all(main.parent().unwrap()).unwrap();
    std::fs::create_dir_all(child.parent().unwrap()).unwrap();
    let usage = json!({"type":"usage.record","time":1770000000000_u64,"model":"moonshot/kimi-k2.5","usageScope":"turn","usage":{"inputOther":100,"output":50}});
    std::fs::write(&main, format!("{usage}\n")).unwrap();
    let physical_main = TranscriptStat::from_path(&main).unwrap();
    let main_text = main.to_string_lossy().into_owned();
    let cache = dir.path().join("prices.json");
    crate::agents::PriceBook::write_fixture_cache(&cache);
    let ctx = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &BTreeMap::new(),
        agent_id: "s1",
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: Some(&main_text),
        prior_transcript_stat: None,
        prior_spend_fold: None,
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: &cache,
    };
    let first = KimiAdapter
        .local_context_refresh(RefreshTrigger::Hook("PostToolUse"), &ctx)
        .unwrap();
    let base = first.context.cost.as_set().unwrap().total_cost_usd.unwrap();
    assert!(base > 0.0);
    let stat = first.transcript_stat.unwrap();
    let unchanged = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        prior_transcript_stat: Some(&stat),
        ..ctx
    };
    assert!(
        KimiAdapter
            .local_context_refresh(RefreshTrigger::Hook("PostToolUse"), &unchanged)
            .is_none()
    );
    std::fs::write(&child, format!("{usage}\n{}\n", json!({"type":"subagent.completed","subagentId":"grandchild","usage":{"inputOther":99999999,"output":99999999}}))).unwrap();
    let second = KimiAdapter
        .local_context_refresh(RefreshTrigger::Hook("PostToolUse"), &unchanged)
        .expect("new child spend must invalidate the gate");
    assert!(
        (second
            .context
            .cost
            .as_set()
            .unwrap()
            .total_cost_usd
            .unwrap()
            - 2.0 * base)
            .abs()
            < 1e-10
    );
    let stat = second.transcript_stat.unwrap();
    assert!(stat.companion.is_some());
    assert_eq!(Some(physical_main), KimiAdapter.transcript_stat(&main));
    let unchanged = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        prior_transcript_stat: Some(&stat),
        ..ctx
    };
    let mut next_usage = usage;
    next_usage["time"] = json!(1770000001000_u64);
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&child)
            .unwrap(),
        "{next_usage}"
    )
    .unwrap();
    let third = KimiAdapter
        .local_context_refresh(RefreshTrigger::Hook("PostToolUse"), &unchanged)
        .expect("child-only growth must invalidate the gate");
    assert_eq!(TranscriptStat::from_path(&main), Some(physical_main));
    assert!(
        (third.context.cost.as_set().unwrap().total_cost_usd.unwrap() - 3.0 * base).abs() < 1e-10
    );
    assert_ne!(third.transcript_stat, Some(stat));
    assert_eq!(Some(physical_main), KimiAdapter.transcript_stat(&main));
    let unchanged = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        prior_transcript_stat: third.transcript_stat.as_ref(),
        ..ctx
    };
    assert!(
        KimiAdapter
            .local_context_refresh(RefreshTrigger::Hook("PostToolUse"), &unchanged)
            .is_none()
    );
}

fn main_wire_observation(event: &str, records: &[Value]) -> Option<AgentLifecycleObservation> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("agents/main")).unwrap();
    std::fs::write(
        dir.path().join("agents/main/wire.jsonl"),
        records
            .iter()
            .map(|record| format!("{record}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let payload = json!({"session_id":"sid","origin_kind":"task"});
    let parsed = decode_or_default(&payload);
    kimi_observation(
        event,
        &payload,
        &parsed,
        Some(dir.path()),
        kimi_ask_kind(event, &parsed),
        None,
        &BTreeMap::new(),
    )
}

#[test]
fn child_turn_hooks_follow_main_step_boundaries() {
    let spawn = json!({"type":"subagent.spawned","subagentId":"child","subagentName":"coder"});
    let begin =
        json!({"type":"context.append_loop_event","event":{"type":"step.begin","uuid":"step"}});
    let end = json!({"type":"context.append_loop_event","event":{"type":"step.end","uuid":"step"}});
    for (event, signal) in [
        ("PreCompact", LifecycleSignal::Compacting),
        (
            "PostCompact",
            LifecycleSignal::CompactionEnded {
                auto: None,
                failed: false,
                echo: false,
            },
        ),
    ] {
        assert_eq!(
            main_wire_observation(event, &[spawn.clone(), begin.clone()]).map(|o| o.signal),
            Some(signal)
        );
    }
    for event in ["Stop", "StopFailure", "Interrupt", "TurnStarted"] {
        assert!(
            main_wire_observation(event, &[spawn.clone(), begin.clone()]).is_none(),
            "{event} while main step open"
        );
        assert!(
            main_wire_observation(event, &[spawn.clone(), begin.clone(), end.clone()]).is_some(),
            "{event} after main step closes"
        );
        assert!(
            main_wire_observation(event, std::slice::from_ref(&begin)).is_some(),
            "{event} without a child spawn"
        );
    }
    assert!(
        main_wire_observation(
            "Stop",
            &[
                spawn,
                json!({"type":"turn.prompt","input":[]}),
                begin,
                end,
                json!({"type":"llm.request","kind":"compaction"}),
            ]
        )
        .is_some()
    );
}

#[test]
fn main_turn_boundaries_clear_an_unclosed_step() {
    let spawn = json!({"type":"subagent.spawned","subagentId":"child","subagentName":"coder"});
    let prompt = json!({"type":"turn.prompt","input":[]});
    let begin =
        json!({"type":"context.append_loop_event","event":{"type":"step.begin","uuid":"step"}});
    for (event, reason) in [("Interrupt", "cancelled"), ("StopFailure", "failed")] {
        let mut records = vec![
            spawn.clone(),
            prompt.clone(),
            begin.clone(),
            json!({"type":"turn.ended","reason":reason}),
        ];
        assert!(
            main_wire_observation(event, &records).is_some(),
            "{reason} closes the step"
        );
        records.push(prompt.clone());
        assert!(
            main_wire_observation("Stop", &records).is_some(),
            "new turn Stop after {reason}"
        );
    }
    assert!(main_wire_observation("Stop", &[spawn, begin, prompt]).is_some());
}

#[test]
fn child_turn_ends_respect_the_latest_main_terminal_reason() {
    let spawn = json!({"type":"subagent.spawned","subagentId":"child","subagentName":"coder"});
    let prompt = json!({"type":"turn.prompt","input":[]});
    for (event, allowed) in [("StopFailure", "failed"), ("Interrupt", "cancelled")] {
        for reason in ["completed", "failed", "cancelled"] {
            let ended = json!({"type":"turn.ended","reason":reason});
            assert_eq!(
                main_wire_observation(event, &[spawn.clone(), prompt.clone(), ended.clone()])
                    .is_some(),
                reason == allowed,
                "{event}: {reason}"
            );
            assert!(
                main_wire_observation(event, &[spawn.clone(), ended, prompt.clone()]).is_some()
            );
        }
    }
    for reason in ["completed", "failed", "cancelled"] {
        assert!(
            main_wire_observation(
                "Stop",
                &[
                    spawn.clone(),
                    prompt.clone(),
                    json!({"type":"turn.ended","reason":reason})
                ]
            )
            .is_none()
        );
    }
}

#[test]
fn turn_started_only_opens_non_user_main_turns() {
    let task = json!({"session_id":"sid","origin_kind":"task","turn_id":4});
    assert!(matches!(
        hook_observation(&KimiAdapter, "TurnStarted", &task).map(|o| o.signal),
        Some(LifecycleSignal::TurnStarted { turn_id: None })
    ));
    assert!(KIMI_HOOKS.iter().any(|hook| hook.event == "TurnStarted"));
    for (kind, name) in [("user", ""), ("retry", ""), ("system_trigger", "subagent")] {
        assert!(
            hook_observation(
                &KimiAdapter,
                "TurnStarted",
                &json!({"session_id":"sid","origin_kind":kind,"origin_name":name})
            )
            .is_none()
        );
    }
}

#[test]
fn native_questions_and_permissions_use_distinct_hooks() {
    let question = json!({
        "session_id": "s1",
        "tool_call_id": "t1",
        "tool_name": "AskUserQuestion",
        "tool_input": {"questions":[{"question":"Ship it?","options":[],"multi_select":false}]}
    });
    let classified = hook_output(&KimiAdapter, "PreToolUse", &question);
    assert_eq!(classified.class(), AgentHookClass::AwaitingUser);
    assert_eq!(classified.ask_kind(), Some(super::super::AskKind::Question));

    let plan_pre_tool = json!({"session_id":"s1","tool_name":"ExitPlanMode"});
    assert_eq!(
        hook_output(&KimiAdapter, "PreToolUse", &plan_pre_tool).class(),
        AgentHookClass::Lifecycle
    );
    assert!(hook_observation(&KimiAdapter, "PreToolUse", &plan_pre_tool).is_none());

    let plan_permission = json!({
        "session_id":"s1",
        "tool_call_id":"t1",
        "tool_name":"ExitPlanMode",
        "tool_input":{"command":"ignored"},
        "action":"Exit plan mode"
    });
    let plan_decoded = hook_output(&KimiAdapter, "PermissionRequest", &plan_permission);
    assert!(matches!(
        plan_decoded.lifecycle().map(|obs| &obs.signal),
        Some(LifecycleSignal::AwaitingInput {
            kind: super::super::AskKind::PlanApproval,
            permission_tool: None,
            plan_excerpt: None,
            ..
        })
    ));

    let permission = json!({
        "session_id":"s1",
        "cwd":"/repo",
        "tool_call_id":"t1",
        "tool_name":"Bash",
        "tool_input":{"command":"cargo test"},
        "action":"Run tests"
    });
    let perm_decoded = hook_output(&KimiAdapter, "PermissionRequest", &permission);
    assert_eq!(
        perm_decoded.permission_tool(),
        Some(&crate::agent_activity::ToolUse {
            name: "Bash".to_owned(),
            target: Some("cargo test".to_owned()),
        })
    );
    assert!(matches!(
        perm_decoded.lifecycle().map(|obs| &obs.signal),
        Some(LifecycleSignal::AwaitingInput {
            kind: super::super::AskKind::Permission,
            ..
        })
    ));
    let keys = [
        hook_signal(&KimiAdapter, "PreToolUse", &question),
        hook_signal(&KimiAdapter, "PermissionRequest", &plan_permission),
        hook_signal(&KimiAdapter, "PermissionRequest", &permission),
    ]
    .map(|signal| match signal {
        LifecycleSignal::AwaitingInput { native_key, .. } => native_key,
        other => panic!("expected ask: {other:?}"),
    });
    assert_eq!(keys.to_vec(), vec![Some("t1".to_owned()); 3]);
    insta::assert_snapshot!(format!("{:?}", hook_output(&KimiAdapter, "PermissionRequest", &Value::Null).json_reply().cloned()), @"None");
}

#[test]
fn permission_result_and_interrupt_clear_waiting_state() {
    let result = hook_lifecycle(
        &KimiAdapter,
        "PermissionResult",
        &json!({"session_id":"s1","tool_call_id":"t1","tool_name":"Bash","decision":"approved"}),
    );
    assert_eq!(
        result.signal,
        LifecycleSignal::AskResolved {
            native_key: Some("t1".to_owned()),
        }
    );
    assert!(matches!(
        hook_signal(
            &KimiAdapter,
            "Interrupt",
            &json!({"session_id":"s1","turn_id":"t1","reason":"cancelled"})
        ),
        LifecycleSignal::TurnEnded { errored: false, .. }
    ));
}

#[test]
fn failed_tools_clear_waits_and_background_questions_do_not_open_them() {
    let failed = hook_lifecycle(
        &KimiAdapter,
        "PostToolUseFailure",
        &json!({"session_id":"s1","tool_call_id":"t1","tool_name":"AskUserQuestion"}),
    );
    assert_eq!(
        failed.signal,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: Some("t1".to_owned()),
            turn_id: None,
        }
    );

    let background = json!({
        "session_id":"s1",
        "tool_call_id":"t1",
        "tool_name":"AskUserQuestion",
        "tool_input":{"background":true,"questions":[{"question":"Ship it?"}]}
    });
    let background_output = hook_output(&KimiAdapter, "PreToolUse", &background);
    assert_eq!(background_output.class(), AgentHookClass::Lifecycle);
    assert!(background_output.questions().is_empty());
    assert_eq!(background_output.ask_detail(), None);
    assert!(hook_observation(&KimiAdapter, "PreToolUse", &background).is_none());
}

#[test]
fn permission_wait_survives_keyed_and_keyless_siblings_until_its_result() {
    let ask = hook_signal(
        &KimiAdapter,
        "PermissionRequest",
        &json!({"session_id":"s1","tool_call_id":"a","tool_name":"Bash"}),
    );
    let LifecycleSignal::AwaitingInput { native_key, .. } = &ask else {
        panic!("permission ask: {ask:?}");
    };
    let mut state = step(None, None, PriorTurnIds::default(), &ask).next;
    let actual = [
        (
            "PostToolUse",
            json!({"session_id":"s1","tool_call_id":"b","tool_name":"Bash"}),
        ),
        ("PostToolUse", json!({"session_id":"s1","tool_name":"Bash"})),
        (
            "PermissionResult",
            json!({"session_id":"s1","tool_call_id":"a","decision":"approved"}),
        ),
    ]
    .map(|(event, payload)| {
        let signal = hook_signal(&KimiAdapter, event, &payload);
        let transition = step(
            Some(&state),
            native_key.as_deref(),
            PriorTurnIds::default(),
            &signal,
        );
        state = transition.next;
        (
            state.status,
            transition.waiting_cleared,
            matches!(transition.kind, TransitionKind::Ignored { .. }),
        )
    });
    assert_eq!(
        actual,
        [
            (AgentStatus::Waiting, false, true),
            (AgentStatus::Waiting, false, true),
            (AgentStatus::Running, true, false),
        ]
    );
}

#[test]
fn prompt_parts_flags_tools_and_resume_match_kimi_code() {
    assert_eq!(
        KimiAdapter.spec().launch.picker,
        Some(["kimi", "--session"].as_slice())
    );
    let prompt = json!({
        "session_id":"s1",
        "cwd":"/tmp/project",
        "prompt":[{"type":"text","text":"fix"},{"type":"image","url":"x"},{"type":"text","text":"parser"}]
    });
    let observed = hook_lifecycle(&KimiAdapter, "UserPromptSubmit", &prompt);
    assert_eq!(observed.prompt.as_deref(), Some("fix\nparser"));
    assert_eq!(
        KimiAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Auto),
        ["--auto"]
    );
    assert_eq!(
        KimiAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Yolo),
        ["--yolo"]
    );
    assert_eq!(
        KimiAdapter.resume_command("s1", Path::new("/tmp")).unwrap(),
        ["kimi", "--session", "s1"]
    );
    assert_eq!(
        KimiAdapter
            .launch_command(&["--yolo".to_owned()], Some("review"))
            .unwrap(),
        [
            "kimi",
            "--prompt",
            "review",
            "--output-format",
            "stream-json"
        ]
    );
    assert_eq!(
        KimiAdapter.launch_command(&["--yolo".to_owned()], Some("")),
        Some(vec!["kimi".to_owned()])
    );
    assert_eq!(
        crate::agents::AgentDefinition::new(&KimiAdapter)
            .plan_compact(crate::agents::CompactRequest::Plain)
            .recipe()
            .map(|recipe| recipe.render("")),
        Some("/compact".to_owned())
    );

    let write = hook_lifecycle(
        &KimiAdapter,
        "PostToolUse",
        &json!({"session_id":"s1","tool_call_id":"t1","tool_name":"Write"}),
    );
    assert_eq!(
        write.signal,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Editing,
            name: None,
            native_key: Some("t1".to_owned()),
            turn_id: None,
        }
    );
    assert_eq!(KimiAdapter.spec().process_names, ["kimi", "kimi-code"]);
    assert_eq!(KimiAdapter.spec().extra_bin_dirs, [".kimi-code/bin"]);
}

#[test]
fn outdated_files_compare_only_owned_toml_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    assert!(install::outdated_files_at(&path).is_empty());
    install::install(&path, None).unwrap();
    assert!(install::outdated_files_at(&path).is_empty());
    let mut canonical: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    let user: toml::Value =
        toml::from_str("event = 'SessionStart'\ncommand = 'echo user'\n").unwrap();
    canonical["hooks"].as_array_mut().unwrap().push(user);
    std::fs::write(&path, toml::to_string(&canonical).unwrap()).unwrap();
    assert!(install::outdated_files_at(&path).is_empty());
    for retired in [false, true] {
        let mut drift = canonical.clone();
        if retired {
            let mut leftover = canonical["hooks"][0].clone();
            leftover["event"] = "SessionHeartbeat".into();
            drift["hooks"].as_array_mut().unwrap().push(leftover);
        } else {
            drift["hooks"][0]["timeout"] = 60.into();
        }
        std::fs::write(&path, toml::to_string(&drift).unwrap()).unwrap();
        assert_eq!(
            install::outdated_files_at(&path),
            std::slice::from_ref(&path)
        );
    }
    std::fs::write(
        &path,
        "[[hooks]]\nevent = 'SessionStart'\ncommand = 'echo user'\n",
    )
    .unwrap();
    assert!(install::outdated_files_at(&path).is_empty());
    std::fs::write(&path, "invalid = [").unwrap();
    assert!(install::outdated_files_at(&path).is_empty());
}

#[test]
fn install_merge_includes_native_permission_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "default_model = \"custom\"\n\n[[hooks]]\nevent = \"SessionStart\"\ncommand = \"my-hook\"\n",
    )
    .unwrap();
    install::install(&path, None).unwrap();
    assert!(install::installed(&path));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("PermissionRequest"));
    assert!(text.contains("PermissionResult"));
    assert!(text.contains("Interrupt"));
    assert!(text.contains("my-hook"));
}

#[test]
fn refresh_publishes_the_state_title_as_session_preview() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("s1");
    let path = session.join("agents/main/wire.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "{\"type\":\"metadata\"}\n").unwrap();
    std::fs::write(session.join("state.json"), r#"{"title":"  Stable task  "}"#).unwrap();
    let cache = dir.path().join("prices.json");
    let ctx = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &std::collections::BTreeMap::new(),
        agent_id: "s1",
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: None,
        prior_transcript_stat: None,
        prior_spend_fold: None,
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: &cache,
    };

    let refresh =
        refresh_wire_path(&path, &[], TranscriptStat::from_path(&path).unwrap(), &ctx).unwrap();
    assert_eq!(
        refresh.context.session_preview.as_set().map(String::as_str),
        Some("Stable task")
    );

    std::fs::write(session.join("state.json"), r#"{"title":"  "}"#).unwrap();
    assert_eq!(wire::session_title(&session), None);
    std::fs::remove_file(session.join("state.json")).unwrap();
    assert_eq!(wire::session_title(&session), None);
}

#[test]
fn session_title_drops_kimis_pre_prompt_placeholder() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("state.json"), r#"{"title":"New Session"}"#).unwrap();

    assert_eq!(wire::session_title(dir.path()), None);
}

#[test]
fn usage_records_drive_context_spend_and_additive_scopes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions/wd/s1/agents/main/wire.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        concat!(
            "{\"type\":\"metadata\",\"protocol_version\":\"1.4\"}\n",
            "{\"type\":\"llm.request\",\"time\":1769999999000,\"provider\":\"moonshot\",\"model\":\"kimi-k2.5\",\"modelAlias\":\"kimi-code/kimi-for-coding\",\"thinkingEffort\":\"high\"}\n",
            "{\"type\":\"usage.record\",\"time\":1770000000000,\"model\":\"moonshot/kimi-k2.5\",\"usageScope\":\"session\",\"usage\":{\"inputOther\":999}}\n",
            "{\"type\":\"usage.record\",\"time\":1770000001000,\"model\":\"moonshot/kimi-k2.5\",\"usageScope\":\"turn\",\"usage\":{\"inputOther\":40000,\"output\":20,\"inputCacheRead\":10000,\"inputCacheCreation\":30}}\n",
            "{\"type\":\"context.append_loop_event\",\"time\":1770000001001,\"event\":{\"type\":\"step.end\",\"uuid\":\"step-1\",\"usage\":{\"inputOther\":40000,\"output\":20,\"inputCacheRead\":10000,\"inputCacheCreation\":30}}}\n",
            "{\"type\":\"usage.record\",\"time\":1770000001002,\"model\":\"moonshot/kimi-k2.5\",\"usageScope\":\"session\",\"usage\":{\"inputOther\":5}}\n"
        ),
    )
    .unwrap();
    let records = wire::read_records(&path).unwrap();
    assert_eq!(wire::usage_records(&records).len(), 3);
    let stat = TranscriptStat::from_path(&path).unwrap();
    let cache = dir.path().join("prices.json");
    crate::agents::PriceBook::write_fixture_cache(&cache);
    let ctx = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &std::collections::BTreeMap::new(),
        agent_id: "s1",
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: None,
        prior_transcript_stat: None,
        prior_spend_fold: None,
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: &cache,
    };
    let refresh = refresh_wire_path(&path, &[], stat, &ctx).unwrap();
    let tokens = refresh.context.tokens.clone().into_value().unwrap();
    let reading = tokens.reading().expect("step reading");
    assert_eq!(reading.occupancy_tokens(), Some(50_030));
    assert_eq!(
        reading.call().and_then(|call| call.raw_cache_read()),
        Some(10_000)
    );
    assert_eq!(
        tokens.reading_shape(),
        Some(crate::agents::context::reading::ReadingShapeMarker::Call)
    );
    assert_eq!(
        refresh.context.model_id.as_set().map(String::as_str),
        Some("kimi-for-coding")
    );
    assert_eq!(
        refresh.context.effort.as_set().map(String::as_str),
        Some("high")
    );
    assert!(
        refresh
            .context
            .cost
            .into_set()
            .unwrap()
            .total_cost_usd
            .unwrap()
            > 0.0
    );
    assert_eq!(refresh.transcript_path.as_deref(), path.to_str());

    let compacted = dir.path().join("compacted.jsonl");
    let mut lines = std::fs::read_to_string(&path).unwrap();
    lines.push_str(
        "{\"type\":\"context.apply_compaction\",\"time\":1770000002000,\"tokensBefore\":50050,\"tokensAfter\":12000}\n",
    );
    std::fs::write(&compacted, lines).unwrap();
    let stat = TranscriptStat::from_path(&compacted).unwrap();
    let refresh = refresh_wire_path(&compacted, &[], stat, &ctx).unwrap();
    let tokens = refresh.context.tokens.into_value().unwrap();
    assert_eq!(tokens.reading_tokens(), Some(12_000));
    assert_eq!(
        tokens.reading().and_then(|r| r.occupancy_tokens()),
        Some(12_000)
    );
    assert_eq!(tokens.reading().and_then(|r| r.call()), None);

    let parsed = spend::parse(&path, None, &super::super::PriceBook::fixture());
    let snapshot = wire::WireSnapshot::read(&path).unwrap();
    let snapshot_parsed =
        spend::parse_snapshot(&path, &snapshot, &super::super::PriceBook::fixture());
    assert_eq!(snapshot_parsed.entries, parsed.entries);
    assert_eq!(
        snapshot.consumed_offset(),
        std::fs::metadata(&path).unwrap().len()
    );
    assert_eq!(parsed.entries.len(), 3);
    assert_eq!(
        parsed.entries[1].model.as_deref(),
        Some("moonshot/kimi-k2.5")
    );
    assert_eq!(parsed.entries[1].thread_id.as_deref(), Some("s1"));
    assert!(parsed.entries.iter().all(|entry| entry.cost_usd > 0.0));
}

#[test]
fn wire_snapshot_tail_is_record_aligned_oversized_and_torn_safe() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wire.jsonl");
    let usage = |time: u64, padding: usize| {
        serde_json::json!({
            "type": "usage.record",
            "time": time,
            "model": "moonshot/kimi-k2.5",
            "usageScope": "turn",
            "usage": { "inputOther": time },
            "padding": "x".repeat(padding),
        })
        .to_string()
    };
    let early = usage(1, 0);
    let oversized = usage(2, 70_000);
    let complete = format!("{early}\n{oversized}\n");
    std::fs::write(&path, format!("{complete}{{\"type\":\"usage.record\"")).unwrap();

    let snapshot = wire::WireSnapshot::read(&path).unwrap();
    let tail_usage = wire::usage_records(snapshot.tail_records());
    assert_eq!(tail_usage.len(), 1);
    assert_eq!(tail_usage[0].1.usage.input_other, Some(2));
    assert_eq!(snapshot.consumed_offset(), complete.len() as u64);
    assert_eq!(wire::usage_records(snapshot.records()).len(), 2);

    let latest = usage(3, 0);
    let complete = format!("{early}\n{oversized}\n{latest}\n");
    std::fs::write(&path, format!("{complete}{{\"type\":\"usage.record\"")).unwrap();
    let snapshot = wire::WireSnapshot::read(&path).unwrap();
    let tail_usage = wire::usage_records(snapshot.tail_records());
    assert_eq!(tail_usage.len(), 1);
    assert_eq!(tail_usage[0].1.usage.input_other, Some(3));
    assert_eq!(snapshot.consumed_offset(), complete.len() as u64);
    assert_eq!(wire::usage_records(snapshot.records()).len(), 3);
}

#[test]
fn compaction_and_effective_model_config_drive_context() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        concat!(
            "default_model = \"small\"\n",
            "[models.small]\nmax_context_size = 64000\n",
            "[models.large]\nmax_context_size = 128000\n",
            "[models.large.overrides]\nmax_context_size = 96000\n",
        ),
    )
    .unwrap();
    assert_eq!(
        configured_context_window_at(&config, Some("large")),
        Some(96_000)
    );

    let records = wire::records_from_str(concat!(
        "{\"type\":\"config.update\",\"time\":1,\"modelAlias\":\"large\",\"thinkingEffort\":\"high\"}\n",
        "{\"type\":\"config.update\",\"time\":1.5,\"thinkingEffort\":\"low\"}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":2,\"event\":{\"type\":\"step.end\",\"uuid\":\"a\",\"usage\":{\"inputOther\":50000,\"inputCacheRead\":30000,\"inputCacheCreation\":5000,\"output\":5000}}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":3,\"event\":{\"type\":\"step.end\",\"uuid\":\"b\",\"usage\":{}}}\n",
        "{\"type\":\"context.clear\",\"time\":4}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":5,\"event\":{\"type\":\"step.end\",\"uuid\":\"c\",\"usage\":{\"inputOther\":20000}}}\n",
        "{\"type\":\"context.apply_compaction\",\"time\":6,\"tokensBefore\":20000,\"tokensAfter\":12000}\n",
    ));
    let attribution = wire::effective_attribution(&records);
    assert_eq!(attribution.display_model().as_deref(), Some("large"));
    assert_eq!(attribution.thinking_effort.as_deref(), Some("low"));
    assert_eq!(
        wire::latest_context_state(&records),
        wire::WireContextState::Compacted {
            tokens_after: Some(12_000),
            observed_at: Timestamp::from_millisecond(6).ok(),
        }
    );
}

#[test]
fn wire_without_usage_emits_no_reading_or_fresh_sentinel() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wire.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"context.append_loop_event\",\"time\":1,\"event\":{\"type\":\"tool.result\"}}\n",
    )
    .unwrap();
    let stat = TranscriptStat::from_path(&path).unwrap();
    let cache = dir.path().join("prices.json");
    let ctx = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &std::collections::BTreeMap::new(),
        agent_id: "s1",
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: None,
        prior_transcript_stat: None,
        prior_spend_fold: None,
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: &cache,
    };
    let tokens = refresh_wire_path(&path, &[], stat, &ctx)
        .unwrap()
        .context
        .tokens
        .into_value()
        .unwrap();
    assert_eq!(tokens.context_window_size, Some(262_144));
    assert_eq!(tokens.reading(), None);
    assert_eq!(tokens.reading_call(), None);
}

#[test]
fn step_reading_excludes_output_and_boundaries_drop_stale_calls() {
    use crate::agents::context::reading::{
        CallSplit, ContextReading, Occupancy, OccupancyMeasure, ReadingShapeMarker,
    };

    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("prices.json");
    let ctx = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &std::collections::BTreeMap::new(),
        agent_id: "s1",
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: None,
        prior_transcript_stat: None,
        prior_spend_fold: None,
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: &cache,
    };
    let refresh = |name: &str, body: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, body).unwrap();
        let stat = TranscriptStat::from_path(&path).unwrap();
        refresh_wire_path(&path, &[], stat, &ctx)
            .unwrap()
            .context
            .tokens
            .into_value()
            .unwrap()
    };

    let step_body = concat!(
        "{\"type\":\"usage.record\",\"time\":1770000000500,\"model\":\"moonshot/kimi-k2.5\",\"usageScope\":\"turn\",\"usage\":{\"inputOther\":99999,\"output\":1}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":1770000001000,\"event\":{\"type\":\"step.end\",\"uuid\":\"step-1\",\"usage\":{\"inputOther\":40000,\"output\":5000,\"inputCacheRead\":10000,\"inputCacheCreation\":30}}}\n",
    );
    let step_tokens = refresh("step.jsonl", step_body);
    let expected_call = CallSplit::new(Some(40_000), Some(30), Some(10_000), Some(5_000)).unwrap();
    let step_ts = Timestamp::from_millisecond(1_770_000_001_000).unwrap();
    assert_eq!(step_tokens.reading_shape(), Some(ReadingShapeMarker::Call));
    assert_eq!(
        step_tokens.reading(),
        Some(ContextReading::from_call(expected_call, step_ts))
    );
    assert_eq!(
        step_tokens
            .reading()
            .and_then(ContextReading::occupancy_tokens),
        Some(50_030)
    );

    let compacted_body = format!(
        "{step_body}{{\"type\":\"context.apply_compaction\",\"time\":1770000002000,\"tokensBefore\":50030,\"tokensAfter\":12000}}\n"
    );
    let compacted_tokens = refresh("compacted.jsonl", &compacted_body);
    let cmp_ts = Timestamp::from_millisecond(1_770_000_002_000).unwrap();
    assert_eq!(
        compacted_tokens.reading_shape(),
        Some(ReadingShapeMarker::OccupancyProviderFigure)
    );
    assert_eq!(
        compacted_tokens.reading(),
        Some(ContextReading::occupancy_only(
            Occupancy::tokens(12_000),
            OccupancyMeasure::ProviderFigure,
            cmp_ts,
        ))
    );
    assert_eq!(compacted_tokens.reading_call(), None);

    let missing_after_body = format!(
        "{step_body}{{\"type\":\"context.apply_compaction\",\"time\":1770000003000,\"tokensBefore\":50030}}\n"
    );
    let missing_after_tokens = refresh("missing-after.jsonl", &missing_after_body);
    assert_eq!(missing_after_tokens.reading(), None);
    assert_eq!(missing_after_tokens.reading_call(), None);
    assert_eq!(
        missing_after_tokens.explicit_clear_at(),
        Some(Timestamp::from_millisecond(1_770_000_003_000).unwrap())
    );

    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "kimi",
        "s1",
        crate::agents::AgentContext::new("kimi", step_ts),
    );
    let step_path = dir.path().join("step.jsonl");
    let step_refresh = refresh_wire_path(
        &step_path,
        &[],
        TranscriptStat::from_path(&step_path).unwrap(),
        &ctx,
    )
    .unwrap();
    record.apply_local_refresh(&KIMI_DESCRIPTOR, step_refresh, step_ts);
    assert_eq!(
        record
            .context
            .tokens
            .as_ref()
            .and_then(|t| t.reading())
            .and_then(ContextReading::occupancy_tokens),
        Some(50_030)
    );
    let missing_path = dir.path().join("missing-after.jsonl");
    let missing_refresh = refresh_wire_path(
        &missing_path,
        &[],
        TranscriptStat::from_path(&missing_path).unwrap(),
        &ctx,
    )
    .unwrap();
    record.apply_local_refresh(
        &KIMI_DESCRIPTOR,
        missing_refresh,
        Timestamp::from_millisecond(1_770_000_003_000).unwrap(),
    );
    assert_eq!(
        record.context.tokens.as_ref().and_then(|t| t.reading()),
        None
    );

    let clear_body = format!("{step_body}{{\"type\":\"context.clear\",\"time\":1770000004000}}\n");
    let clear_tokens = refresh("clear.jsonl", &clear_body);
    let clear_ts = Timestamp::from_millisecond(1_770_000_004_000).unwrap();
    assert_eq!(
        clear_tokens.reading_shape(),
        Some(ReadingShapeMarker::OccupancyProviderFigure)
    );
    assert_eq!(
        clear_tokens.reading(),
        Some(ContextReading::occupancy_only(
            Occupancy::tokens(0),
            OccupancyMeasure::ProviderFigure,
            clear_ts,
        ))
    );
    assert_eq!(clear_tokens.reading_call(), None);

    let empty_tokens = refresh(
        "empty.jsonl",
        "{\"type\":\"context.append_loop_event\",\"time\":1,\"event\":{\"type\":\"tool.result\"}}\n",
    );
    assert_eq!(empty_tokens.reading(), None);
    assert_eq!(empty_tokens.reading_call(), None);
}

#[test]
fn current_wire_reconstructs_visible_conversation_without_duplicate_prompts() {
    let lines = concat!(
        "{\"type\":\"turn.prompt\",\"time\":1770000000000,\"input\":[{\"type\":\"text\",\"text\":\"hello\"}],\"origin\":{\"kind\":\"user\"}}\n",
        "{\"type\":\"context.append_message\",\"time\":1770000000001,\"message\":{\"role\":\"user\",\"content\":\"hello\"}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":1770000000100,\"event\":{\"type\":\"step.begin\",\"uuid\":\"s1\"}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":1770000000200,\"event\":{\"type\":\"content.part\",\"uuid\":\"p1\",\"stepUuid\":\"s1\",\"part\":{\"type\":\"think\",\"think\":\"secret\"}}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":1770000000300,\"event\":{\"type\":\"content.part\",\"uuid\":\"p2\",\"stepUuid\":\"s1\",\"part\":{\"type\":\"text\",\"text\":\"first\"}}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":1770000000400,\"event\":{\"type\":\"tool.call\",\"stepUuid\":\"s1\",\"name\":\"Bash\"}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":1770000000500,\"event\":{\"type\":\"step.end\",\"uuid\":\"s1\"}}\n",
        "{\"type\":\"context.append_message\",\"time\":1770000000600,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"injected\"}]}}\n",
        "{\"type\":\"turn.steer\",\"input\":[{\"type\":\"text\",\"text\":\"continue\"}],\"origin\":{\"kind\":\"user\"}}\n",
        "{\"type\":\"turn.prompt\",\"time\":1770000000700,\"input\":[{\"type\":\"text\",\"text\":\"<system-reminder>hidden\"}],\"origin\":{\"kind\":\"user\"}}\n",
        "{\"type\":\"turn.prompt\",\"time\":1770000000800,\"input\":[{\"type\":\"text\",\"text\":\"injected prompt\"}],\"origin\":{\"kind\":\"injection\",\"variant\":\"hook\"}}\n"
    );
    let messages = KimiAdapter.parse_transcript_messages(lines);
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0].text, "hello");
    assert_eq!(messages[1].text, "first");
    assert_eq!(messages[2].text, "injected");
    assert_eq!(messages[3].text, "continue");
    assert!(messages[3].at.is_none());
}

#[test]
fn unknown_and_malformed_wire_records_do_not_block_following_facts() {
    let lines = concat!(
        "{\"type\":\"future.record\",\"time\":1,\"payload\":{\"nested\":true}}\n",
        "{\"type\":\"turn.prompt\",\"time\":2,\"input\":\"malformed\",\"origin\":{\"kind\":\"user\"}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":3,\"event\":\"malformed\"}\n",
        "{\"type\":\"usage.record\",\"time\":4,\"usage\":\"malformed\"}\n",
        "{\"type\":\"turn.prompt\",\"time\":5,\"input\":[{\"type\":\"text\",\"text\":\"valid prompt\"}],\"origin\":{\"kind\":\"user\"}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":6,\"event\":{\"type\":\"content.part\",\"stepUuid\":\"s1\",\"part\":{\"type\":\"text\",\"text\":\"valid answer\"}}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":7,\"event\":{\"type\":\"step.end\",\"uuid\":\"s1\",\"usage\":{\"inputOther\":10}}}\n",
        "{\"type\":\"usage.record\",\"time\":8,\"model\":\"moonshot/kimi-k2.5\",\"usageScope\":\"turn\",\"usage\":{\"inputOther\":10}}\n",
    );

    let records = wire::records_from_str(lines);
    assert!(matches!(records[0].event, wire::WireEvent::Unknown));
    assert!(matches!(records[1].event, wire::WireEvent::Unknown));
    assert!(matches!(
        records[2].event,
        wire::WireEvent::AppendLoopEvent(wire::LoopEvent::Other)
    ));
    assert!(matches!(records[3].event, wire::WireEvent::Unknown));
    assert!(matches!(
        records[4].event,
        wire::WireEvent::Prompt {
            kind: wire::PromptKind::Prompt,
            ..
        }
    ));
    let messages = transcript::normalize(&records);
    assert_eq!(
        messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        ["valid prompt", "valid answer"]
    );
    assert_eq!(
        wire::latest_context_state(&records),
        wire::WireContextState::Step {
            call: crate::agents::context::reading::CallSplit::new(Some(10), None, None, None)
                .unwrap(),
            observed_at: Some(jiff::Timestamp::from_millisecond(7).unwrap()),
        }
    );
    assert_eq!(wire::usage_records(&records).len(), 1);
}

#[test]
fn interleaved_assistant_steps_keep_completion_and_flush_order() {
    let lines = concat!(
        "{\"type\":\"context.append_loop_event\",\"time\":1,\"event\":{\"type\":\"step.begin\",\"uuid\":\"pending\"}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":2,\"event\":{\"type\":\"content.part\",\"stepUuid\":\"pending\",\"part\":{\"type\":\"text\",\"text\":\"pending first\"}}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":3,\"event\":{\"type\":\"step.begin\",\"uuid\":\"completed\"}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":4,\"event\":{\"type\":\"content.part\",\"stepUuid\":\"completed\",\"part\":{\"type\":\"text\",\"text\":\"completed first\"}}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":5,\"event\":{\"type\":\"step.end\",\"uuid\":\"completed\"}}\n",
        "{\"type\":\"turn.prompt\",\"time\":6,\"input\":[{\"type\":\"text\",\"text\":\"next\"}],\"origin\":{\"kind\":\"user\"}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":7,\"event\":{\"type\":\"content.part\",\"stepUuid\":\"orphan\",\"part\":{\"type\":\"text\",\"text\":\"orphan\"}}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":8,\"event\":{\"type\":\"step.begin\",\"uuid\":\"last\"}}\n",
        "{\"type\":\"context.append_loop_event\",\"time\":9,\"event\":{\"type\":\"content.part\",\"stepUuid\":\"last\",\"part\":{\"type\":\"text\",\"text\":\"last\"}}}\n",
    );

    let messages = transcript::parse_messages(lines);
    assert_eq!(
        messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        ["completed first", "pending first", "next", "orphan", "last"]
    );
}

#[test]
fn wire_timestamps_require_positive_in_range_milliseconds() {
    let lines = concat!(
        "{\"type\":\"turn.prompt\",\"time\":0,\"input\":[{\"type\":\"text\",\"text\":\"zero\"}],\"origin\":{\"kind\":\"user\"}}\n",
        "{\"type\":\"turn.prompt\",\"time\":-1,\"input\":[{\"type\":\"text\",\"text\":\"negative\"}],\"origin\":{\"kind\":\"user\"}}\n",
        "{\"type\":\"turn.prompt\",\"time\":1e30,\"input\":[{\"type\":\"text\",\"text\":\"overflow\"}],\"origin\":{\"kind\":\"user\"}}\n",
        "{\"type\":\"turn.prompt\",\"time\":1770000000000,\"input\":[{\"type\":\"text\",\"text\":\"valid\"}],\"origin\":{\"kind\":\"user\"}}\n",
    );

    let messages = transcript::parse_messages(lines);
    assert!(messages[..3].iter().all(|message| message.at.is_none()));
    assert!(messages[3].at.is_some());
}

#[test]
fn incremental_assistant_pages_keep_torn_lines_and_accept_mid_step_pages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wire.jsonl");
    let begin = "{\"type\":\"context.append_loop_event\",\"event\":{\"type\":\"step.begin\",\"uuid\":\"s1\"}}\n";
    let first = "{\"type\":\"context.append_loop_event\",\"event\":{\"type\":\"content.part\",\"stepUuid\":\"s1\",\"part\":{\"type\":\"text\",\"text\":\"first\"}}}\n";
    let torn = "{\"type\":\"context.append_loop_event\",\"event\":{\"type\":\"content.part\",\"stepUuid\":\"s1\",\"part\":{\"type\":\"text\",\"text\":\"sec";
    std::fs::write(&path, format!("{begin}{first}{torn}")).unwrap();

    let page = KimiAdapter
        .read_assistant_transcript_page(
            &path,
            None,
            crate::agents::transcript::TranscriptPosition::START,
        )
        .unwrap();
    assert_eq!(page.messages, ["first"]);

    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    file.write_all(b"ond\"}}}\n").unwrap();
    let page = KimiAdapter
        .read_assistant_transcript_page(&path, None, page.next)
        .unwrap();
    assert_eq!(page.messages, ["second"]);
}

#[test]
fn latest_answer_cannot_cross_a_newer_unanswered_prompt() {
    let completed = concat!(
        "{\"type\":\"turn.prompt\",\"input\":[{\"type\":\"text\",\"text\":\"first\"}],\"origin\":{\"kind\":\"user\"}}\n",
        "{\"type\":\"context.append_loop_event\",\"event\":{\"type\":\"content.part\",\"stepUuid\":\"s1\",\"part\":{\"type\":\"text\",\"text\":\"answer\"}}}\n",
    );
    assert_eq!(
        transcript::latest_assistant(completed).as_deref(),
        Some("answer")
    );
    let failed = format!(
        "{completed}{{\"type\":\"turn.prompt\",\"input\":[{{\"type\":\"text\",\"text\":\"second\"}}],\"origin\":{{\"kind\":\"user\"}}}}\n"
    );
    assert_eq!(transcript::latest_assistant(&failed), None);
}

#[test]
fn prior_transcript_path_must_be_the_bound_main_agent_wire() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("s1/agents/main/wire.jsonl");
    let child = dir.path().join("s1/agents/agent-0/wire.jsonl");
    std::fs::create_dir_all(main.parent().unwrap()).unwrap();
    std::fs::create_dir_all(child.parent().unwrap()).unwrap();
    std::fs::write(&main, "").unwrap();
    std::fs::write(&child, "").unwrap();

    assert_eq!(
        KimiAdapter
            .session_transcript("s1", Some(&main), &std::collections::BTreeMap::new())
            .as_deref(),
        Some(main.as_path())
    );
    assert!(!valid_main_wire(&child, "s1"));
    assert!(!valid_main_wire(&main, "other"));
}

#[test]
fn live_cost_prices_the_full_file_outside_the_bounded_tail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s1/agents/main/wire.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let early = "{\"type\":\"usage.record\",\"time\":1770000000000,\"model\":\"moonshot/kimi-k2.5\",\"usageScope\":\"turn\",\"usage\":{\"inputOther\":1000,\"output\":100}}\n";
    let padding = format!(
        "{{\"type\":\"tools.update_store\",\"payload\":\"{}\"}}\n",
        "x".repeat(70_000)
    );
    std::fs::write(&path, format!("{early}{padding}")).unwrap();
    let stat = TranscriptStat::from_path(&path).unwrap();
    let cache = dir.path().join("prices.json");
    crate::agents::PriceBook::write_fixture_cache(&cache);
    let ctx = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &std::collections::BTreeMap::new(),
        agent_id: "s1",
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: Some(path.to_str().unwrap()),
        prior_transcript_stat: None,
        prior_spend_fold: None,
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: &cache,
    };

    let refresh = refresh_wire_path(&path, &[], stat, &ctx).unwrap();
    assert!(
        refresh
            .context
            .cost
            .into_set()
            .unwrap()
            .total_cost_usd
            .unwrap()
            > 0.0
    );
    let tokens = refresh.context.tokens.into_value().unwrap();
    assert_eq!(tokens.reading(), None);
    assert_eq!(tokens.reading_call(), None);
}

#[test]
fn unknown_alias_costs_zero_instead_of_guessing_k25() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s1/agents/main/wire.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        concat!(
            "{\"type\":\"llm.request\",\"time\":1770000000000,\"provider\":\"custom\",\"model\":\"future-model\",\"modelAlias\":\"kimi-code/future\"}\n",
            "{\"type\":\"usage.record\",\"time\":1770000001000,\"model\":\"future\",\"usageScope\":\"session\",\"usage\":{\"inputOther\":1000,\"output\":100}}\n",
        ),
    )
    .unwrap();

    let parsed = spend::parse(&path, None, &super::super::PriceBook::fixture());
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].model.as_deref(), Some("future"));
    assert_eq!(parsed.entries[0].cost_usd, 0.0);
    assert!(parsed.unknown_models.contains_key("future"));
}

#[test]
fn request_attribution_prices_alias_usage_and_history_groups_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s1/agents/main/wire.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        concat!(
            "{\"type\":\"turn.prompt\",\"time\":1770000000000,\"input\":[{\"type\":\"text\",\"text\":\"fix history\"}],\"origin\":{\"kind\":\"user\"}}\n",
            "{\"type\":\"llm.request\",\"time\":1770000000100,\"provider\":\"moonshot\",\"model\":\"kimi-k2.5\",\"modelAlias\":\"kimi-code/kimi-for-coding\"}\n",
            "{\"type\":\"usage.record\",\"time\":1770000000200,\"model\":\"kimi-for-coding\",\"usageScope\":\"turn\",\"usage\":{\"inputOther\":100,\"output\":50,\"inputCacheRead\":10,\"inputCacheCreation\":5}}\n",
            "{\"type\":\"usage.record\",\"time\":0,\"model\":\"moonshot/kimi-k2.5\",\"usageScope\":\"session\",\"usage\":{\"inputOther\":999}}\n",
            "{\"type\":\"usage.record\",\"model\":\"moonshot/kimi-k2.5\",\"usageScope\":\"session\",\"usage\":{\"inputOther\":999}}\n",
            "{\"type\":\"context.append_loop_event\",\"time\":1770000000300,\"event\":{\"type\":\"content.part\",\"stepUuid\":\"s1\",\"part\":{\"type\":\"text\",\"text\":\"done\"}}}\n",
        ),
    )
    .unwrap();

    let messages = KimiAdapter.read_transcript_messages(&path, None).unwrap();
    let parsed = spend::parse(&path, None, &super::super::PriceBook::fixture());
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(
        parsed.entries[0].model.as_deref(),
        Some("moonshot/kimi-k2.5")
    );
    assert!(parsed.entries[0].cost_usd > 0.0);
    let turns = crate::agents::turns::session_turns(&messages, &parsed.entries, "s1", false);
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].prompt, "fix history");
    assert_eq!(turns[0].api_calls, 1);
    assert_eq!(turns[0].fresh_input, 100);
    assert_eq!(turns[0].output, 50);
    assert_eq!(turns[0].outcome, crate::agents::turns::TurnOutcome::Done);
}

#[test]
fn refresh_triggers_seed_and_stat_gate_the_stable_transcript_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s1/agents/main/wire.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "{\"type\":\"context.append_loop_event\",\"time\":1770000000000,\"event\":{\"type\":\"step.end\",\"uuid\":\"s1\",\"usage\":{\"inputOther\":100}}}\n",
    )
    .unwrap();
    let cache = dir.path().join("prices.json");
    let path_text = path.to_string_lossy().into_owned();
    let ctx = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &std::collections::BTreeMap::new(),
        agent_id: "s1",
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: Some(&path_text),
        prior_transcript_stat: None,
        prior_spend_fold: None,
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: &cache,
    };

    assert!(
        KimiAdapter
            .local_context_refresh(RefreshTrigger::Hook("PreToolUse"), &ctx)
            .is_none()
    );
    let refresh = KimiAdapter
        .local_context_refresh(RefreshTrigger::Hook("SessionStart"), &ctx)
        .unwrap();
    assert!(
        KimiAdapter
            .local_context_refresh(RefreshTrigger::Hook("TurnStarted"), &ctx)
            .is_some()
    );
    assert_eq!(refresh.transcript_path.as_deref(), Some(path_text.as_str()));
    let stat = refresh.transcript_stat.unwrap();
    let unchanged = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &std::collections::BTreeMap::new(),
        prior_transcript_stat: Some(&stat),
        prior_spend_fold: None,
        ..ctx
    };
    assert!(
        KimiAdapter
            .local_context_refresh(RefreshTrigger::Hook("StopFailure"), &unchanged)
            .is_none()
    );
}

#[test]
fn stop_failure_label_prefers_error_message_and_caps_it() {
    let adapter = KimiAdapter;
    let label = |payload: serde_json::Value| {
        hook_output(&adapter, "StopFailure", &payload)
            .turn_error()
            .cloned()
            .unwrap()
            .label
    };
    let long = format!("  {}bcd  ", "a".repeat(199));
    assert_eq!(
        label(json!({"error_message": long, "error_type": "rate_limit"})),
        Some(format!("{}b", "a".repeat(199)))
    );
    assert_eq!(
        label(json!({"error_type": " rate_limit "})),
        Some("rate_limit".to_owned())
    );
    for blank in ["", "   "] {
        assert_eq!(
            label(json!({"error_message": blank, "error_type": " rate_limit "})),
            Some("rate_limit".to_owned())
        );
        assert_eq!(
            label(json!({"error_message": blank, "error_type": blank})),
            None
        );
    }
}

#[test]
fn stop_failure_with_blank_message_classifies_from_error_type() {
    let adapter = KimiAdapter;
    let class = |error_type: &str| {
        hook_output(
            &adapter,
            "StopFailure",
            &json!({"error_message": "", "error_type": error_type}),
        )
        .turn_error()
        .unwrap()
        .class
    };
    assert_eq!(
        class("APIProviderQuotaExhaustedError"),
        TurnErrorClass::PausedRateLimit
    );
    assert_eq!(
        class("APIProviderOverloadedError"),
        TurnErrorClass::PausedOverloaded
    );
}

#[test]
fn configured_identity_and_decode_hook_read_passed_login_env() {
    let homes = crate::agents::testkit::AccountHomes::new("KIMI_CODE_HOME");
    homes.unset("RIMZ_KIMI_CONFIG");
    homes.write_pair(
        "config.toml",
        "default_model = \"kimi-ambient\"\n",
        "default_model = \"kimi-named\"\n",
    );
    homes.write_pair(
        "sessions/wd/s1/state.json",
        r#"{"cwd":"/workspace"}"#,
        r#"{"cwd":"/workspace"}"#,
    );
    let wire = |reply, child| {
        format!(
            "{{\"type\":\"context.append_loop_event\",\"time\":1770000000300,\"event\":{{\"type\":\"content.part\",\"stepUuid\":\"s1\",\"part\":{{\"type\":\"text\",\"text\":\"{reply}\"}}}}}}\n\
             {{\"type\":\"subagent.spawned\",\"subagentId\":\"{child}\",\"subagentName\":\"coder\"}}\n"
        )
    };
    let expected_wire = homes
        .write_pair(
            "sessions/wd/s1/agents/main/wire.jsonl",
            &wire("ambient reply", "ambient-child"),
            &wire("named reply", "named-child"),
        )
        .canonicalize()
        .unwrap();

    assert_eq!(
        KimiAdapter.configured_identity(&homes.named_env),
        (Some("kimi-named".to_owned()), None)
    );
    let payload = json!({ "session_id": "s1", "cwd": "/workspace" });
    let start = KimiAdapter
        .decode_hook("SessionStart", &payload, &homes.named_env)
        .unwrap();
    assert_eq!(
        start
            .lifecycle()
            .and_then(|obs| obs.transcript_path.as_deref()),
        Some(expected_wire.to_string_lossy().as_ref())
    );
    let stop = KimiAdapter
        .decode_hook("Stop", &payload, &homes.named_env)
        .unwrap();
    assert_eq!(stop.final_message(), Some("named reply"));

    let parent_id = AgentSessionId::from("s1");
    let derive = |login_env| {
        KimiAdapter
            .derive_subagent_observations(crate::agents::SubagentSpawnInput {
                parent_agent_id: &parent_id,
                parent_transcript_path: None,
                parent_workspace: None,
                login_env,
            })
            .into_iter()
            .filter_map(|obs| obs.agent_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        (derive(&homes.named_env), derive(&BTreeMap::new())),
        (vec![AgentSessionId::from("s1:named-child")], Vec::new())
    );
}

#[test]
fn wire_context_undo_clears_sidecar_reading_until_next_step() {
    let dir = tempfile::tempdir().unwrap();
    let pricing = dir.path().join("pricing.json");
    let wire_path = dir.path().join("wire.jsonl");
    let step_one = "{\"type\":\"context.append_loop_event\",\"time\":1770000001000,\"event\":{\"type\":\"step.end\",\"uuid\":\"s1\",\"usage\":{\"input_other\":40000,\"input_cache_read\":10000,\"input_cache_creation\":30,\"output\":5000}}}\n";
    let undo = "{\"type\":\"context.undo\",\"time\":1770000002000}\n";
    let step_two = "{\"type\":\"context.append_loop_event\",\"time\":1770000003000,\"event\":{\"type\":\"step.end\",\"uuid\":\"s2\",\"usage\":{\"input_other\":12000,\"input_cache_read\":3000,\"input_cache_creation\":0,\"output\":400}}}\n";
    let ctx = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &BTreeMap::new(),
        agent_id: "s1",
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

    std::fs::write(&wire_path, step_one).unwrap();
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "kimi",
        "s1",
        crate::agents::context::AgentContext::new(
            "kimi",
            Timestamp::from_millisecond(1_770_000_001_000).unwrap(),
        ),
    );
    let r1 = refresh_wire_path(
        &wire_path,
        &[],
        TranscriptStat::from_path(&wire_path).unwrap(),
        &ctx,
    )
    .unwrap();
    record.apply_local_refresh(
        &KIMI_DESCRIPTOR,
        r1,
        Timestamp::from_millisecond(1_770_000_001_000).unwrap(),
    );
    assert_eq!(
        record
            .context
            .tokens
            .as_ref()
            .and_then(|t| t.reading())
            .and_then(ContextReading::occupancy_tokens),
        Some(50_030)
    );

    std::fs::write(&wire_path, format!("{step_one}{undo}")).unwrap();
    let r2 = refresh_wire_path(
        &wire_path,
        &[],
        TranscriptStat::from_path(&wire_path).unwrap(),
        &ctx,
    )
    .unwrap();
    let t_undo = Timestamp::from_millisecond(1_770_000_002_000).unwrap();
    record.apply_local_refresh(&KIMI_DESCRIPTOR, r2, t_undo);
    let after_undo = record.context.tokens.as_ref().expect("cleared tokens");
    assert_eq!(after_undo.reading(), None);
    assert_eq!(after_undo.explicit_clear_at(), Some(t_undo));

    std::fs::write(&wire_path, format!("{step_one}{undo}{step_two}")).unwrap();
    let r3 = refresh_wire_path(
        &wire_path,
        &[],
        TranscriptStat::from_path(&wire_path).unwrap(),
        &ctx,
    )
    .unwrap();
    let t_next = Timestamp::from_millisecond(1_770_000_003_000).unwrap();
    record.apply_local_refresh(&KIMI_DESCRIPTOR, r3, t_next);
    assert_eq!(
        record
            .context
            .tokens
            .as_ref()
            .and_then(|t| t.reading())
            .and_then(ContextReading::occupancy_tokens),
        Some(15_000)
    );
}

#[test]
fn pre_tool_use_emits_tool_start_and_excludes_asks_and_post_tool() {
    use crate::agent_activity::ToolUse;

    let pre = hook_output(
        &KimiAdapter,
        "PreToolUse",
        &json!({
            "session_id": "sess-1",
            "cwd": "/repo",
            "tool_name": "Shell",
            "tool_call_id": "call-1",
            "tool_input": { "command": "git status" }
        }),
    );
    assert_eq!(
        pre.tool_start(),
        Some(&ToolUse {
            name: "Shell".to_owned(),
            target: Some("git status".to_owned()),
        })
    );

    let ask = hook_output(
        &KimiAdapter,
        "PreToolUse",
        &json!({
            "session_id": "sess-1",
            "tool_name": "AskUserQuestion",
            "tool_call_id": "call-ask",
            "tool_input": { "questions": [{ "question": "Proceed?", "options": [] }] }
        }),
    );
    assert_eq!(ask.tool_start(), None);

    let post = hook_output(
        &KimiAdapter,
        "PostToolUse",
        &json!({
            "session_id": "sess-1",
            "tool_name": "Shell",
            "tool_call_id": "call-1"
        }),
    );
    assert_eq!(post.tool_start(), None);
}

#[test]
fn hooks_non_array_refuses_and_managed_artifacts_track_owned_entries() {
    use crate::agents::capabilities::InstallationCapability;

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let frame_env = BTreeMap::from([(
        "RIMZ_KIMI_CONFIG".to_owned(),
        config.to_string_lossy().into_owned(),
    )]);
    let empty = BTreeMap::new();
    let managed = KimiAdapter.managed_integration().unwrap();

    crate::utils::env::with_frame(frame_env, dir.path().to_path_buf(), || {
        assert!(!managed.managed_artifacts_present(&empty));

        std::fs::write(
            &config,
            "[[hooks]]\nevent = 'SessionStart'\ncommand = 'echo foreign'\n",
        )
        .unwrap();
        assert!(!managed.managed_artifacts_present(&empty));

        let non_array = "hooks = \"text\"\n";
        std::fs::write(&config, non_array).unwrap();
        assert!(!managed.managed_artifacts_present(&empty));
        for result in [
            managed.install(&empty, Default::default()).map(|_| ()),
            managed.preview(&empty, Default::default()).map(|_| ()),
        ] {
            let error = result
                .expect_err("hooks = \"text\" must refuse")
                .to_string();
            assert!(
                error.contains("must be an array of tables"),
                "unexpected error: {error}"
            );
            assert!(error.contains("ignores every hook"), "{error}");
            assert_eq!(std::fs::read_to_string(&config).unwrap(), non_array);
        }

        std::fs::write(
            &config,
            "[[hooks]]\nevent = 'SessionStart'\ncommand = 'RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source kimi'\n",
        )
        .unwrap();
        assert!(managed.managed_artifacts_present(&empty));

        managed.install(&empty, Default::default()).unwrap();
        assert!(managed.managed_artifacts_present(&empty));
        managed.uninstall(&empty).unwrap();
        assert!(!managed.managed_artifacts_present(&empty));
    });
}

#[test]
fn subagent_start_and_stop_hooks_record_no_lifecycle() {
    for event in ["SubagentStart", "SubagentStop"] {
        let out = hook_output(
            &KimiAdapter,
            event,
            &json!({
                "session_id": "sid",
                "cwd": "/repo",
                "agent_id": "child-1"
            }),
        );
        assert_eq!(out.class(), AgentHookClass::Unknown, "{event}");
        assert!(out.lifecycle().is_none(), "{event}");
        assert!(out.turn_error().is_none(), "{event}");
        assert!(out.final_message().is_none(), "{event}");
    }
}

#[test]
fn session_scan_picks_newest_bucket_when_index_is_absent() {
    use std::time::{Duration, SystemTime};

    let dir = tempfile::tempdir().unwrap();
    let older_wire = dir
        .path()
        .join("sessions/z-older/sid/agents/main/wire.jsonl");
    let newer_wire = dir
        .path()
        .join("sessions/a-newer/sid/agents/main/wire.jsonl");
    for wire in [&older_wire, &newer_wire] {
        std::fs::create_dir_all(wire.parent().unwrap()).unwrap();
        std::fs::write(wire, "{\"type\":\"metadata\"}\n").unwrap();
        let state = wire
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("state.json");
        std::fs::write(state, "{}").unwrap();
    }

    let now = SystemTime::now();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&newer_wire)
        .unwrap()
        .set_modified(now + Duration::from_secs(60))
        .unwrap();

    let env = BTreeMap::from([(
        "KIMI_CODE_HOME".to_owned(),
        dir.path().to_string_lossy().into_owned(),
    )]);
    assert_eq!(
        KimiAdapter.session_transcript("sid", None, &env),
        Some(std::fs::canonicalize(&newer_wire).unwrap())
    );

    std::fs::OpenOptions::new()
        .write(true)
        .open(&older_wire)
        .unwrap()
        .set_modified(now + Duration::from_secs(120))
        .unwrap();
    assert_eq!(
        KimiAdapter.session_transcript("sid", None, &env),
        Some(std::fs::canonicalize(&older_wire).unwrap())
    );
}

#[test]
fn install_preserves_symlinked_config_file() {
    use crate::agents::capabilities::InstallationCapability;

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("shared-config.toml");
    let link = dir.path().join("config.toml");
    std::fs::write(&target, "default_model = \"keep\"\n").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let frame_env = BTreeMap::from([(
        "RIMZ_KIMI_CONFIG".to_owned(),
        link.to_string_lossy().into_owned(),
    )]);
    let managed = KimiAdapter.managed_integration().unwrap();
    crate::utils::env::with_frame(frame_env, dir.path().to_path_buf(), || {
        managed
            .install(&BTreeMap::new(), Default::default())
            .unwrap();
    });

    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_link(&link).unwrap(), target);
    let written = std::fs::read_to_string(&target).unwrap();
    assert!(written.contains("default_model = \"keep\""), "{written}");
    assert!(
        written.contains("rimz hooks feed --source kimi"),
        "{written}"
    );
}

const CHILD_FIRED_REREAD_BOUND: std::time::Duration = std::time::Duration::from_millis(250);

fn session_with_open_step() -> (tempfile::TempDir, PathBuf, BTreeMap<String, String>) {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("sessions/bucket/sid");
    let wire = session.join("agents/main/wire.jsonl");
    std::fs::create_dir_all(wire.parent().unwrap()).unwrap();
    std::fs::write(session.join("state.json"), "{}").unwrap();
    let spawn = json!({"type":"subagent.spawned","subagentId":"child","subagentName":"coder"});
    let begin =
        json!({"type":"context.append_loop_event","event":{"type":"step.begin","uuid":"step"}});
    std::fs::write(&wire, format!("{spawn}\n{begin}\n")).unwrap();
    let env = BTreeMap::from([(
        "KIMI_CODE_HOME".to_owned(),
        dir.path().to_string_lossy().into_owned(),
    )]);
    (dir, wire, env)
}

#[test]
fn child_fired_reread_clears_suppression_when_main_step_flushes() {
    use std::io::Write as _;
    use std::time::{Duration, Instant};

    let end = json!({"type":"context.append_loop_event","event":{"type":"step.end","uuid":"step"}});
    let signal = (0..10)
        .find_map(|_| {
            let (_dir, wire, env) = session_with_open_step();
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&wire)
                .unwrap();
            let barrier = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                let writer = scope.spawn(|| {
                    barrier.wait();
                    std::thread::sleep(Duration::from_millis(20));
                    writeln!(file, "{end}").unwrap();
                    Instant::now()
                });
                let started = Instant::now();
                barrier.wait();
                let output = KimiAdapter
                    .decode_hook("Stop", &json!({"session_id": "sid"}), &env)
                    .unwrap();
                let flushed_after = writer.join().unwrap().duration_since(started);
                (flushed_after < CHILD_FIRED_REREAD_BOUND)
                    .then(|| output.lifecycle().map(|obs| obs.signal.clone()))
            })
        })
        .expect("one of ten writers flushes before the last reread");

    assert_eq!(
        signal,
        Some(LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        })
    );
}

#[test]
fn child_fired_reread_gives_up_after_its_bound_when_main_step_stays_open() {
    let (_dir, _wire, env) = session_with_open_step();
    let started = std::time::Instant::now();
    let output = KimiAdapter
        .decode_hook("Stop", &json!({"session_id": "sid"}), &env)
        .unwrap();
    let waited = started.elapsed();
    let signal = output.lifecycle().map(|obs| obs.signal.clone());
    assert_eq!(signal, None);
    assert!(
        waited >= CHILD_FIRED_REREAD_BOUND,
        "gave up after {waited:?}"
    );
}

#[test]
fn context_window_reads_login_env_and_resolves_prefixed_model_keys() {
    let dir = tempfile::tempdir().unwrap();
    let kimi_home = dir.path().join("kimi-home");
    let config = kimi_home.join("config.toml");
    let wire_path = kimi_home.join("sessions/bucket/s1/agents/main/wire.jsonl");
    std::fs::create_dir_all(wire_path.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        concat!(
            "[models.\"kimi-code/kimi-for-coding\"]\n",
            "max_context_size = 512000\n",
            "[models.plain-alias]\n",
            "max_context_size = 384000\n",
        ),
    )
    .unwrap();
    assert_eq!(
        configured_context_window_at(&config, Some("kimi-code/kimi-for-coding")),
        Some(512_000)
    );
    assert_eq!(
        configured_context_window_at(&config, Some("kimi-for-coding")),
        Some(512_000)
    );
    assert_eq!(
        configured_context_window_at(&config, Some("kimi-code/plain-alias")),
        Some(384_000)
    );

    std::fs::write(
        &wire_path,
        concat!(
            "{\"type\":\"llm.request\",\"time\":1770000000000,\"model\":\"kimi-k2.5\",\"modelAlias\":\"kimi-code/kimi-for-coding\"}\n",
            "{\"type\":\"context.append_loop_event\",\"time\":1770000001000,\"event\":{\"type\":\"step.end\",\"uuid\":\"a\",\"usage\":{\"inputOther\":1000}}}\n",
        ),
    )
    .unwrap();
    let process_home = dir.path().join("process-kimi-home");
    std::fs::create_dir_all(&process_home).unwrap();
    std::fs::write(
        process_home.join("config.toml"),
        concat!(
            "[models.\"kimi-code/kimi-for-coding\"]\n",
            "max_context_size = 64000\n",
        ),
    )
    .unwrap();
    let process_frame = BTreeMap::from([(
        "KIMI_CODE_HOME".to_owned(),
        process_home.to_string_lossy().into_owned(),
    )]);

    let cache = dir.path().join("prices.json");
    crate::agents::PriceBook::write_fixture_cache(&cache);
    let wire_str = wire_path.to_string_lossy().into_owned();
    let login_env = BTreeMap::from([(
        "KIMI_CODE_HOME".to_owned(),
        kimi_home.to_string_lossy().into_owned(),
    )]);
    let ctx = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &login_env,
        agent_id: "s1",
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: Some(&wire_str),
        prior_transcript_stat: None,
        prior_spend_fold: None,
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: &cache,
    };
    let refreshed =
        crate::utils::env::with_frame(process_frame.clone(), dir.path().to_path_buf(), || {
            KimiAdapter
                .local_context_refresh(RefreshTrigger::Hook("PostToolUse"), &ctx)
                .unwrap()
        });
    assert_eq!(
        refreshed.context.model_id.as_set().map(String::as_str),
        Some("kimi-for-coding")
    );
    assert_eq!(
        refreshed
            .context
            .tokens
            .into_value()
            .and_then(|tokens| tokens.context_window_size),
        Some(512_000)
    );

    let hint_only_wire = kimi_home.join("sessions/bucket/s2/agents/main/wire.jsonl");
    std::fs::create_dir_all(hint_only_wire.parent().unwrap()).unwrap();
    std::fs::write(
        &hint_only_wire,
        "{\"type\":\"context.append_loop_event\",\"time\":1770000001000,\"event\":{\"type\":\"step.end\",\"uuid\":\"a\",\"usage\":{\"inputOther\":1000}}}\n",
    )
    .unwrap();
    let hint_wire_str = hint_only_wire.to_string_lossy().into_owned();
    let hint_ctx = LocalContextRefreshCtx {
        agent_id: "s2",
        model_hint: Some("kimi-for-coding"),
        prior_transcript_path: Some(&hint_wire_str),
        ..ctx
    };
    let hint_refreshed =
        crate::utils::env::with_frame(process_frame, dir.path().to_path_buf(), || {
            KimiAdapter
                .local_context_refresh(RefreshTrigger::Hook("PostToolUse"), &hint_ctx)
                .unwrap()
        });
    assert_eq!(
        hint_refreshed
            .context
            .tokens
            .into_value()
            .and_then(|tokens| tokens.context_window_size),
        Some(512_000)
    );
}

#[test]
fn spend_drops_blank_aliases_and_out_of_range_timestamps() {
    let dir = tempfile::tempdir().unwrap();
    let wire = dir.path().join("sessions/bucket/s1/agents/main/wire.jsonl");
    std::fs::create_dir_all(wire.parent().unwrap()).unwrap();
    std::fs::write(
        &wire,
        concat!(
            "{\"type\":\"llm.request\",\"time\":1770000000000,\"modelAlias\":\"kimi-code/\"}\n",
            "{\"type\":\"usage.record\",\"time\":1770000001000,\"model\":\"moonshot/unpriced-x\",\"usage\":{\"inputOther\":10,\"output\":5}}\n",
            "{\"type\":\"llm.request\",\"time\":1770000002000,\"modelAlias\":\"   \"}\n",
            "{\"type\":\"usage.record\",\"time\":1770000003000,\"model\":\"\",\"usage\":{\"inputOther\":10,\"output\":5}}\n",
            "{\"type\":\"usage.record\",\"time\":1e300,\"model\":\"moonshot/kimi-k2.5\",\"usage\":{\"inputOther\":10,\"output\":5}}\n",
            "{\"type\":\"usage.record\",\"time\":-1000,\"model\":\"moonshot/kimi-k2.5\",\"usage\":{\"inputOther\":10,\"output\":5}}\n",
        ),
    )
    .unwrap();
    let prices = crate::agents::PriceBook::from_litellm_json("{}");
    let parsed = KimiAdapter.parse_spend(&wire, None, &prices);
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(
        parsed.entries[0].model.as_deref(),
        Some("moonshot/unpriced-x")
    );
    assert_eq!(parsed.entries[0].ts_secs, 1_770_000_001);
    assert_eq!(
        parsed.unknown_models.keys().collect::<Vec<_>>(),
        vec!["moonshot/unpriced-x"]
    );
}

#[test]
fn token_usage_total_saturates_and_empty_home_resolves_none() {
    let huge = wire::TokenUsage {
        input_other: Some(u64::MAX),
        output: Some(3),
        input_cache_read: Some(10),
        input_cache_creation: Some(5),
    };
    assert_eq!(huge.total(), u64::MAX);

    let empty_home = BTreeMap::from([("HOME".to_owned(), String::new())]);
    assert_eq!(KimiAdapter.config_home(&empty_home), None);
    let both_empty = BTreeMap::from([
        ("KIMI_CODE_HOME".to_owned(), String::new()),
        ("HOME".to_owned(), String::new()),
    ]);
    assert_eq!(KimiAdapter.config_home(&both_empty), None);
}

#[test]
fn subagent_derive_normalizes_spawn_model_and_falls_back_on_blank_fields() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("sessions/bucket/parent-1");
    let main_wire = session.join("agents/main/wire.jsonl");
    let child_blank = session.join("agents/child-blank/wire.jsonl");
    let child_prefix = session.join("agents/child-prefix/wire.jsonl");
    for path in [&main_wire, &child_blank, &child_prefix] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    std::fs::write(
        &main_wire,
        concat!(
            "{\"type\":\"subagent.spawned\",\"time\":1,\"subagentId\":\"child-named\",\"subagentName\":\"worker\",\"model\":\"kimi-code/kimi-for-coding\",\"thinkingEffort\":\"  high  \"}\n",
            "{\"type\":\"subagent.spawned\",\"time\":2,\"subagentId\":\"child-blank\",\"subagentName\":\"worker\",\"model\":\"   \",\"thinkingEffort\":\"  \"}\n",
            "{\"type\":\"subagent.spawned\",\"time\":3,\"subagentId\":\"child-prefix\",\"subagentName\":\"worker\",\"model\":\"kimi-code/\",\"thinkingEffort\":\"\"}\n",
        ),
    )
    .unwrap();
    let child_attribution = "{\"type\":\"llm.request\",\"time\":10,\"modelAlias\":\"kimi-code/child-model\",\"thinkingEffort\":\"medium\"}\n";
    std::fs::write(&child_blank, child_attribution).unwrap();
    std::fs::write(&child_prefix, child_attribution).unwrap();

    let derived = subagents::derive_at(&session, &AgentSessionId::from("parent-1"));
    let by_id: BTreeMap<_, _> = derived
        .into_iter()
        .map(|obs| (obs.agent_id.clone().unwrap(), obs))
        .collect();

    let named = &by_id[&AgentSessionId::from("parent-1:child-named")];
    assert_eq!(named.launch.model.as_deref(), Some("kimi-for-coding"));
    assert_eq!(named.launch.effort.as_deref(), Some("high"));

    for id in ["parent-1:child-blank", "parent-1:child-prefix"] {
        let obs = &by_id[&AgentSessionId::from(id)];
        assert_eq!(obs.launch.model.as_deref(), Some("child-model"), "{id}");
        assert_eq!(obs.launch.effort.as_deref(), Some("medium"), "{id}");
    }
}
