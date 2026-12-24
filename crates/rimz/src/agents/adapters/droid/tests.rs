use std::io::Write as _;
use std::path::Path;

use serde_json::{Value, json};

use super::*;
use crate::agents::ToolEffect;

#[test]
fn outdated_files_compare_only_owned_json() {
    crate::agents::testkit::outdated_json_source(
        &MANAGED_SOURCE,
        DROID_HOOKS,
        crate::agents::managed_json_hooks::SyncEncoding::None,
        None,
    );
}

use crate::agents::lifecycle::{LifecycleState, PriorTurnIds, TurnPhase, step};
use crate::agents::testkit::{hook_lifecycle, hook_output, hook_signal};
use crate::agents::transcript::TranscriptCursor;
use crate::agents::{AgentHookClass, AgentStatus, TranscriptPosition, TranscriptRole};

#[test]
fn the_settings_path_resolves_from_the_login_env() {
    let resolved = |pairs: &[(&str, &str)]| {
        let env = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        droid_settings_path(&env).ok()
    };
    assert_eq!(
        [
            resolved(&[("HOME", "/login")]),
            resolved(&[
                ("HOME", "/login"),
                ("RIMZ_DROID_SETTINGS", "/override/settings.json"),
            ]),
            resolved(&[]),
        ],
        [
            Some(Path::new("/login/.factory/settings.json").to_owned()),
            Some(Path::new("/override/settings.json").to_owned()),
            None,
        ]
    );
}

#[test]
fn deadline_context_reply_matches_native_post_tool_contract() {
    let (post, other) = crate::agents::testkit::deadline_context_replies("droid", "PostToolUse");
    insta::assert_json_snapshot!(post, @r#"
    {
      "hookSpecificOutput": {
        "additionalContext": "deadline context"
      }
    }
    "#);
    insta::assert_json_snapshot!(other, @"null");
}

const TRANSCRIPT_FIXTURE: &str = include_str!("tests/fixtures/droid-0.170.0-transcript-v2.jsonl");
const SETTINGS_FIXTURE: &str =
    include_str!("tests/fixtures/droid-0.170.0-transcript-v2.settings.json");

fn transcript_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    std::fs::write(&path, TRANSCRIPT_FIXTURE).unwrap();
    std::fs::write(dir.path().join("session.settings.json"), SETTINGS_FIXTURE).unwrap();
    (dir, path)
}

#[test]
fn install_preview_reclaim_drift_and_uninstall_preserve_user_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(
        &path,
        r#"{
          "model": "custom",
          "hooks": {
            "Notification": [
              { "hooks": [{ "type": "command", "command": "echo user" }] },
              { "hooks": [{ "type": "command", "command": "rimz hooks feed --source droid --event Notification" }] }
            ]
          }
        }"#,
    )
    .unwrap();

    let before = std::fs::read_to_string(&path).unwrap();
    let preview = MANAGED_SOURCE.preview_at(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    let report = MANAGED_SOURCE.install_into(&path).unwrap();
    assert!(report.files[0].existed);
    assert_eq!(
        preview.files[0].candidate,
        std::fs::read_to_string(&path).unwrap()
    );
    assert!(MANAGED_SOURCE.installed_at(&path));

    let mut root: Value = serde_json::from_str(&preview.files[0].candidate).unwrap();
    for entries in root["hooks"].as_object().unwrap().values() {
        for entry in entries.as_array().unwrap() {
            if entry["_rimz_managed"] != true {
                continue;
            }
            assert_eq!(entry["hooks"][0]["timeout"], 2);
        }
    }
    let notification = root["hooks"]["Notification"].as_array().unwrap();
    assert_eq!(notification.len(), 2, "one user hook plus one managed hook");
    assert_eq!(root["model"], "custom");
    root["hooks"].as_object_mut().unwrap().remove("Stop");
    std::fs::write(&path, serde_json::to_string_pretty(&root).unwrap()).unwrap();
    assert!(!MANAGED_SOURCE.installed_at(&path));
    assert!(MANAGED_SOURCE.managed_artifacts_at(&path));
    assert_eq!(
        MANAGED_SOURCE.outdated_files_at(&path),
        std::slice::from_ref(&path)
    );
    MANAGED_SOURCE.install_into(&path).unwrap();
    assert!(MANAGED_SOURCE.installed_at(&path));

    let mut root: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    root["hooks"]["PostToolUse"][0]["hooks"][0]["timeout"] = json!(60);
    std::fs::write(&path, serde_json::to_string_pretty(&root).unwrap()).unwrap();
    assert!(
        !MANAGED_SOURCE.installed_at(&path),
        "timeout drift must re-offer the canonical hook merge"
    );
    MANAGED_SOURCE.install_into(&path).unwrap();
    assert!(MANAGED_SOURCE.installed_at(&path));

    let uninstall = MANAGED_SOURCE.uninstall_from(&path).unwrap();
    assert!(uninstall.files[0].existed);
    let root: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(root["model"], "custom");
    assert_eq!(root["hooks"]["Notification"].as_array().unwrap().len(), 1);
    assert_eq!(
        root["hooks"]["Notification"][0]["hooks"][0]["command"],
        "echo user"
    );
}

#[test]
fn lifecycle_maps_basic_turn_tools_compaction_and_end() {
    let startup = hook_lifecycle(
        &DroidAdapter,
        "SessionStart",
        &json!({
            "session_id": "sess-1",
            "transcript_path": "/tmp/droid.jsonl",
            "cwd": "/tmp/project",
            "source": "startup"
        }),
    );
    assert_eq!(startup.signal, LifecycleSignal::Registered);
    assert_eq!(startup.origin, Some(SessionOrigin::Fresh));
    assert_eq!(startup.agent_id.as_deref(), Some("sess-1"));
    assert_eq!(startup.transcript_path.as_deref(), Some("/tmp/droid.jsonl"));

    let prompt = hook_lifecycle(
        &DroidAdapter,
        "UserPromptSubmit",
        &json!({"session_id": "sess-1", "prompt": "  fix auth  "}),
    );
    assert_eq!(
        prompt.signal,
        LifecycleSignal::TurnStarted { turn_id: None }
    );
    assert_eq!(prompt.prompt.as_deref(), Some("fix auth"));
    let running = step(None, None, PriorTurnIds::default(), &prompt.signal).next;
    assert_eq!(running.status, AgentStatus::Running);
    assert_eq!(running.phase, TurnPhase::Reasoning);

    for (tool, effect) in [
        ("Edit", ToolEffect::Editing),
        ("Execute", ToolEffect::Mutating),
        ("Read", ToolEffect::Observed),
    ] {
        assert_eq!(
            hook_signal(
                &DroidAdapter,
                "PostToolUse",
                &json!({"session_id": "sess-1", "tool_name": tool})
            ),
            LifecycleSignal::ToolUsed {
                effect,
                name: None,
                native_key: None,
                turn_id: None,
            }
        );
    }

    let stop = hook_lifecycle(&DroidAdapter, "Stop", &json!({"session_id": "sess-1"}));
    assert_eq!(
        stop.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        }
    );
    let prior = LifecycleState {
        status: AgentStatus::Running,
        phase: TurnPhase::Reasoning,
        compacting: false,
    };
    assert_eq!(
        step(Some(&prior), None, PriorTurnIds::default(), &stop.signal)
            .next
            .status,
        AgentStatus::Success
    );

    assert_eq!(
        hook_signal(
            &DroidAdapter,
            "PreCompact",
            &json!({"session_id": "sess-1"})
        ),
        LifecycleSignal::Compacting
    );
    assert_eq!(
        hook_signal(
            &DroidAdapter,
            "SessionStart",
            &json!({"session_id": "sess-1", "source": "compact"})
        ),
        LifecycleSignal::CompactionEnded {
            auto: None,
            failed: false,
            echo: false,
        }
    );
    assert!(
        hook_output(
            &DroidAdapter,
            "SessionEnd",
            &json!({ "session_id": "sess-1" })
        )
        .ends_session()
    );
    assert_eq!(
        hook_signal(
            &DroidAdapter,
            "SessionEnd",
            &json!({"session_id": "sess-1"})
        ),
        LifecycleSignal::Ended
    );
}

#[test]
fn transcript_v2_follows_active_chain_and_filters_private_blocks() {
    let messages = DroidAdapter.parse_transcript_messages(TRANSCRIPT_FIXTURE);

    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, TranscriptRole::User);
    assert_eq!(messages[0].text, "ping");
    assert_eq!(messages[1].role, TranscriptRole::Assistant);
    assert_eq!(messages[1].text, "pong\nsecond block");
    assert_eq!(
        messages[0].at.map(|at| at.to_string()).as_deref(),
        Some("2026-07-13T20:19:51.315Z")
    );
    assert!(messages.iter().all(|message| {
        !message.text.contains("hidden")
            && !message.text.contains("abandoned")
            && !message.text.contains("hook")
    }));
}

#[test]
fn transcript_v2_abstains_on_unknown_version_and_malformed_graphs() {
    let unknown = TRANSCRIPT_FIXTURE.replacen("\"version\":2", "\"version\":3", 1);
    assert!(DroidAdapter.parse_transcript_messages(&unknown).is_empty());

    let missing_parent = concat!(
        "{\"type\":\"session_start\",\"version\":2}\n",
        "{\"type\":\"message\",\"id\":\"a\",\"parentId\":\"missing\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"nope\"}]}}\n",
    );
    assert!(
        DroidAdapter
            .parse_transcript_messages(missing_parent)
            .is_empty()
    );

    let cycle = concat!(
        "{\"type\":\"session_start\",\"version\":2}\n",
        "{\"type\":\"message\",\"id\":\"a\",\"parentId\":\"b\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"one\"}]}}\n",
        "{\"type\":\"message\",\"id\":\"b\",\"parentId\":\"a\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"two\"}]}}\n",
    );
    assert!(DroidAdapter.parse_transcript_messages(cycle).is_empty());
}

#[test]
fn final_answer_and_identity_are_version_gated_and_bounded() {
    let (_dir, path) = transcript_fixture();
    let decoded = DroidAdapter
        .decode_hook(
            "Stop",
            &json!({
                "session_id": "sess-1",
                "transcript_path": path,
            }),
            &BTreeMap::new(),
        )
        .unwrap();
    let observation = decoded.lifecycle().cloned().unwrap();

    assert_eq!(
        observation.launch.model.as_deref(),
        Some("custom:DeepSeek-V4-Pro-0")
    );
    assert_eq!(observation.launch.effort.as_deref(), Some("medium"));
    assert_eq!(observation.usage.context_window, None);
    assert_eq!(observation.usage.reading(), None);
    assert_eq!(
        decoded.final_message().map(str::to_owned),
        Some("pong\nsecond block".to_owned())
    );
    assert_eq!(
        DroidAdapter
            .decode_hook("SessionEnd", &Value::Null, &BTreeMap::new())
            .unwrap()
            .final_message()
            .map(str::to_owned),
        None
    );

    std::fs::remove_file(path.with_file_name("session.settings.json")).unwrap();
    let transcript = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        format!(
            "{transcript}{{\"type\":\"status\",\"message\":{{\"role\":\"assistant\",\"modelId\":\"bogus\",\"reasoningEffort\":\"low\"}}}}\n"
        ),
    )
    .unwrap();
    let fallback = hook_lifecycle(
        &DroidAdapter,
        "Stop",
        &json!({"session_id": "sess-1", "transcript_path": path}),
    );
    assert_eq!(
        fallback.launch.model.as_deref(),
        Some("custom:fixture-model")
    );
    assert_eq!(fallback.launch.effort.as_deref(), Some("high"));
}

#[test]
fn settings_telemetry_keeps_root_cumulative_categories_out_of_context_truth() {
    let (_dir, path) = transcript_fixture();
    let refresh = transcript::telemetry(&path, None).unwrap();
    let usage = refresh.telemetry.session_usage.unwrap();

    assert_eq!(
        refresh.telemetry.model.as_deref(),
        Some("custom:DeepSeek-V4-Pro-0")
    );
    assert_eq!(usage.input_tokens, Some(18_007));
    assert_eq!(usage.output_tokens, Some(31));
    assert_eq!(usage.cache_creation_input_tokens, Some(2_400));
    assert_eq!(usage.cache_read_input_tokens, Some(91_000));
    assert_eq!(usage.thinking_tokens, Some(212));
    assert_eq!(usage.displayed_input_tokens(), 20_407);
    assert_eq!(usage.displayed_output_tokens(), 243);
    assert_eq!(usage.displayed_total_tokens(), 20_650);
    assert_eq!(usage.cache_read_tokens(), 91_000);
    assert!(refresh.telemetry.current_call.is_none());
    assert!(refresh.telemetry.native_permission_wait.is_none());
    assert_eq!(
        transcript::telemetry(&refresh.settings_path, Some(&refresh.stat)),
        None,
        "the paired transcript/settings source is stat-gated"
    );
}

#[test]
fn transcript_ask_user_projects_and_clears_a_native_wait() {
    let dir = tempfile::tempdir().unwrap();
    let transcript_path = dir.path().join("ask.jsonl");
    let settings_path = dir.path().join("ask.settings.json");
    std::fs::write(
        &transcript_path,
        concat!(
            "{\"type\":\"session_start\",\"version\":2}\n",
            "{\"type\":\"message\",\"id\":\"user\",\"timestamp\":\"2026-07-14T15:13:51Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"ask me\"}]}}\n",
            "{\"type\":\"message\",\"id\":\"ask\",\"parentId\":\"user\",\"timestamp\":\"2026-07-14T15:13:55Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"call-1\",\"name\":\"AskUser\",\"input\":{\"questionnaire\":\"1. [question] Language?\"}}]}}\n",
        ),
    )
    .unwrap();
    std::fs::write(&settings_path, r#"{"model":"gpt-5"}"#).unwrap();

    let asking = transcript::telemetry(&transcript_path, None).unwrap();
    assert_eq!(
        asking.telemetry.native_permission_wait,
        Some("2026-07-14T15:13:55Z".parse().unwrap())
    );
    assert!(asking.stat.companion.is_some());

    let mut transcript = std::fs::read_to_string(&transcript_path).unwrap();
    transcript.push_str(
        "{\"type\":\"status\",\"id\":\"note\",\"timestamp\":\"2026-07-14T15:13:58Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"status\"}]}}\n",
    );
    std::fs::write(&transcript_path, &transcript).unwrap();

    let still_asking = transcript::telemetry(&transcript_path, Some(&asking.stat)).unwrap();
    assert_eq!(
        still_asking.telemetry.native_permission_wait,
        Some("2026-07-14T15:13:55Z".parse().unwrap())
    );

    transcript.push_str(
        "{\"type\":\"message\",\"id\":\"answer\",\"parentId\":\"ask\",\"timestamp\":\"2026-07-14T15:14:01Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"call-1\"}]}}\n",
    );
    std::fs::write(&transcript_path, &transcript).unwrap();

    let answered = transcript::telemetry(&transcript_path, Some(&still_asking.stat)).unwrap();
    assert!(answered.telemetry.native_permission_wait.is_none());

    transcript.push_str(
        "{\"type\":\"status\",\"id\":\"fake-ask\",\"timestamp\":\"2026-07-14T15:14:05Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"call-2\",\"name\":\"AskUser\"}]}}\n",
    );
    std::fs::write(&transcript_path, transcript).unwrap();

    let ignored_non_message =
        transcript::telemetry(&transcript_path, Some(&answered.stat)).unwrap();
    assert!(
        ignored_non_message
            .telemetry
            .native_permission_wait
            .is_none()
    );
}

#[test]
fn settings_path_rejects_an_empty_settings_stem() {
    assert_eq!(
        transcript::settings_path(Path::new("/tmp/.settings.json")),
        None
    );
    assert_eq!(transcript::settings_path(Path::new(".settings.json")), None);
    assert_eq!(
        transcript::settings_path(Path::new("/tmp/sess-1.settings.json")),
        Some(PathBuf::from("/tmp/sess-1.settings.json"))
    );
    assert_eq!(
        transcript::settings_path(Path::new("/tmp/sess-1.jsonl")),
        Some(PathBuf::from("/tmp/sess-1.settings.json"))
    );
}

#[test]
fn unchanged_telemetry_refresh_skips_reading_settings() {
    let dir = tempfile::tempdir().unwrap();
    let transcript_path = dir.path().join("unchanged.jsonl");
    let settings_path = dir.path().join("unchanged.settings.json");
    std::fs::write(
        &transcript_path,
        format!(
            "{{\"type\":\"session_start\",\"version\":2,\"cwd\":{}}}\n",
            serde_json::to_string(&dir.path().to_string_lossy()).unwrap()
        ),
    )
    .unwrap();
    std::fs::write(&settings_path, r#"{"model":"gpt-5"}"#).unwrap();

    let before = transcript::settings_read_count();
    let first = transcript::telemetry(&transcript_path, None).unwrap();
    assert_eq!(transcript::settings_read_count(), before + 1);
    assert!(transcript::telemetry(&transcript_path, Some(&first.stat)).is_none());
    assert_eq!(transcript::settings_read_count(), before + 1);

    let mut lines = std::fs::read_to_string(&transcript_path).unwrap();
    lines.push_str(
        "{\"type\":\"message\",\"id\":\"a1\",\"timestamp\":\"2026-07-14T15:13:55Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n",
    );
    std::fs::write(&transcript_path, lines).unwrap();

    let second = transcript::telemetry(&transcript_path, Some(&first.stat)).unwrap();
    assert_eq!(transcript::settings_read_count(), before + 2);
    assert!(transcript::telemetry(&transcript_path, Some(&second.stat)).is_none());
    assert_eq!(transcript::settings_read_count(), before + 2);
}

#[test]
fn local_refresh_prices_exact_cache_rows_and_fills_gauge_from_last_call() {
    let dir = tempfile::tempdir().unwrap();
    let transcript_path = dir.path().join("priced.jsonl");
    let settings_path = dir.path().join("priced.settings.json");
    std::fs::write(
        &transcript_path,
        format!(
            "{{\"type\":\"session_start\",\"version\":2,\"cwd\":{}}}\n",
            serde_json::to_string(&dir.path().to_string_lossy()).unwrap()
        ),
    )
    .unwrap();
    std::fs::write(
        &settings_path,
        r#"{"model":"gpt-5","reasoningEffort":"high","tokenUsage":{"inputTokens":100000,"outputTokens":20000,"cacheCreationTokens":10000,"cacheReadTokens":30000,"thinkingTokens":5000},"lastCallTokenUsage":{"inputTokens":6700,"outputTokens":825,"cacheCreationTokens":1200,"cacheReadTokens":56900}}"#,
    )
    .unwrap();
    let pricing_cache = dir.path().join("pricing.v1.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(
        &pricing_cache,
        r#"{"gpt-5":{"input_cost_per_token":0.00000125,"output_cost_per_token":0.00001,"cache_read_input_token_cost":0.000000125,"cache_creation_input_token_cost":0.00000125,"max_input_tokens":400000}}"#,
    );
    let transcript_text = transcript_path.to_string_lossy().into_owned();
    let ctx = LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &std::collections::BTreeMap::new(),
        agent_id: "priced",
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: Some(&transcript_text),
        prior_transcript_path: None,
        prior_transcript_stat: None,
        prior_spend_fold: None,
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: &pricing_cache,
    };

    let refresh = DroidAdapter
        .local_context_refresh(RefreshTrigger::Hook("Stop"), &ctx)
        .unwrap();
    assert_eq!(
        refresh.context.model_id.as_set().map(String::as_str),
        Some("gpt-5")
    );
    let tokens = refresh.context.tokens.into_value().unwrap();
    assert_eq!(tokens.context_window_size, Some(400_000));
    let reading = tokens.reading().unwrap();
    let call = reading.call().unwrap();
    assert_eq!(reading.occupancy_tokens(), Some(64_800));
    assert_eq!(call.fresh_input(), 6_700);
    assert_eq!(call.output(), 825);
    assert_eq!(call.cache_write(), 1_200);
    assert_eq!(call.cache_read(), 56_900);
    assert_eq!(tokens.session_usage.unwrap().thinking_tokens, Some(5_000));
    let cost = refresh.context.cost.into_set().unwrap();
    assert_eq!(cost.coverage, crate::agents::CostCoverage::Session);
    assert!(cost.total_cost_usd.unwrap() > 0.0);
    assert_eq!(
        refresh.transcript_path.as_deref(),
        Some(transcript_path.to_string_lossy().as_ref())
    );
}

#[test]
fn suffix_streaming_is_exactly_once_torn_safe_and_resets_after_truncation() {
    let (_dir, path) = transcript_fixture();
    let path_text = path.to_string_lossy().into_owned();
    let mut cursor = TranscriptCursor::new(true);

    assert_eq!(
        cursor.messages(
            Some(&path_text),
            None,
            crate::agents::definition_by_kind("droid").unwrap()
        ),
        ["abandoned answer", "pong\nsecond block"]
    );
    assert!(
        cursor
            .messages(
                Some(&path_text),
                None,
                crate::agents::definition_by_kind("droid").unwrap()
            )
            .is_empty()
    );

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    file.write_all(b"{\"type\":\"message\",\"id\":\"new\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"fi")
        .unwrap();
    file.flush().unwrap();
    assert!(
        cursor
            .messages(
                Some(&path_text),
                None,
                crate::agents::definition_by_kind("droid").unwrap()
            )
            .is_empty()
    );
    file.write_all(b"nal\"}]}}\n").unwrap();
    file.flush().unwrap();
    assert_eq!(
        cursor.messages(
            Some(&path_text),
            None,
            crate::agents::definition_by_kind("droid").unwrap()
        ),
        ["final"]
    );
    assert!(
        cursor
            .messages(
                Some(&path_text),
                None,
                crate::agents::definition_by_kind("droid").unwrap()
            )
            .is_empty()
    );

    std::fs::write(
        &path,
        concat!(
            "{\"type\":\"session_start\",\"version\":2}\n",
            "{\"type\":\"message\",\"id\":\"fresh\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"fresh\"}]}}\n",
        ),
    )
    .unwrap();
    assert_eq!(
        cursor.messages(
            Some(&path_text),
            None,
            crate::agents::definition_by_kind("droid").unwrap()
        ),
        ["fresh"]
    );
}

#[test]
fn transcript_positions_abstain_for_missing_or_unknown_headers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    std::fs::write(&path, "{\"type\":\"session_start\",\"version\":9}\n").unwrap();

    assert_eq!(DroidAdapter.transcript_position(&path, None), None);
    assert_eq!(
        DroidAdapter.read_assistant_transcript_page(&path, None, TranscriptPosition::START),
        None
    );
}

#[test]
fn neutral_malformed_pid_and_launch_surfaces_are_explicit() {
    assert_eq!(
        DroidAdapter.spec().launch.picker,
        Some(["droid", "--resume"].as_slice())
    );
    assert_eq!(
        hook_output(&DroidAdapter, "Notification", &json!({})).class(),
        AgentHookClass::Lifecycle
    );
    insta::assert_json_snapshot!(hook_output(&DroidAdapter, "Stop", &Value::Null).json_reply().cloned(), @"null");
    insta::assert_json_snapshot!(
        hook_lifecycle(&DroidAdapter, "Stop", &json!([])),
        @r###"
        {
          "signal": {
            "signal": "turn_ended",
            "errored": false,
            "parked_on_background": false
          }
        }
        "###
    );

    let definition = DroidAdapter.spec();
    assert!(definition.runs_as("droid"));
    assert!(definition.runs_as("droid-aarch64-unknown-linux-gnu"));
    assert!(!definition.runs_as("node"));
    assert_eq!(
        DroidAdapter.launch_command(&["--auto".to_owned(), "medium".to_owned()], Some("review")),
        Some(vec![
            "droid".to_owned(),
            "--auto".to_owned(),
            "medium".to_owned(),
            "--".to_owned(),
            "review".to_owned()
        ])
    );
    assert_eq!(
        DroidAdapter.resume_command("sess-1", Path::new("/tmp")),
        Some(vec![
            "droid".to_owned(),
            "--resume".to_owned(),
            "sess-1".to_owned()
        ])
    );
    assert_eq!(
        DroidAdapter.spec().launch.fork_command("sess-1"),
        Some(vec![
            "droid".to_owned(),
            "--fork".to_owned(),
            "sess-1".to_owned()
        ])
    );
    assert_eq!(
        crate::agents::AgentDefinition::new(&DroidAdapter)
            .plan_compact(crate::agents::CompactRequest::Guided)
            .recipe()
            .map(|recipe| recipe.render("keep\nthe plan"))
            .as_deref(),
        Some("/compress keep the plan")
    );
    assert_eq!(
        DroidAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Auto),
        ["--auto", "medium"]
    );
    assert!(
        DroidAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Ask)
            .is_empty()
    );
    assert!(
        DroidAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Yolo)
            .is_empty()
    );
    assert_eq!(
        DroidAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Plan),
        ["--use-spec"]
    );
}

#[test]
fn notification_types_drive_asks_and_interrupts_through_step() {
    let running = LifecycleState {
        status: AgentStatus::Running,
        phase: TurnPhase::Reasoning,
        compacting: false,
    };
    for (kind, ask) in [
        ("permission_prompt", AskKind::Permission),
        ("elicitation_dialog", AskKind::Question),
    ] {
        let message = format!("Factory CLI {kind}");
        let decoded = hook_output(
            &DroidAdapter,
            "Notification",
            &json!({
                "session_id": "sess-1",
                "transcript_path": "/tmp/droid.jsonl",
                "notification_type": kind,
                "message": message,
            }),
        );
        assert_eq!(decoded.class(), AgentHookClass::AwaitingUser, "{kind}");
        assert!(decoded.json_reply().is_none(), "neutral reply for {kind}");
        let signal = decoded.lifecycle().unwrap().signal.clone();
        assert_eq!(
            signal,
            LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind: ask,
                ask_id: None,
                detail: Some(message.clone()),
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            }
        );
        let waiting = step(Some(&running), None, PriorTurnIds::default(), &signal).next;
        assert_eq!(waiting.status, AgentStatus::Waiting, "{kind}");

        let answered = hook_signal(
            &DroidAdapter,
            "PostToolUse",
            &json!({"session_id": "sess-1", "tool_name": "Execute"}),
        );
        assert_eq!(
            step(Some(&waiting), None, PriorTurnIds::default(), &answered)
                .next
                .status,
            AgentStatus::Running,
            "{kind}"
        );
    }

    let interrupted = hook_signal(
        &DroidAdapter,
        "Notification",
        &json!({"session_id": "sess-1", "notification_type": "idle_prompt"}),
    );
    assert_eq!(
        interrupted,
        LifecycleSignal::TurnInterrupted { turn_id: None }
    );
    let waiting = LifecycleState {
        status: AgentStatus::Waiting,
        ..running
    };
    for prior in [running, waiting] {
        assert_eq!(
            step(Some(&prior), None, PriorTurnIds::default(), &interrupted)
                .next
                .status,
            AgentStatus::Idle
        );
    }

    for older in [
        json!({"session_id": "sess-1", "message": "Droid needs your permission"}),
        json!({"session_id": "sess-1", "notification_type": "auth_success"}),
    ] {
        let decoded = hook_output(&DroidAdapter, "Notification", &older);
        assert_eq!(decoded.class(), AgentHookClass::Lifecycle);
        assert!(decoded.lifecycle().is_none());
    }
}

#[test]
fn compaction_close_routes_to_the_compacted_session() {
    let decoded = hook_output(
        &DroidAdapter,
        "SessionStart",
        &json!({
            "session_id": "sess-new",
            "previous_session_id": "sess-old",
            "transcript_path": "/tmp/sess-new.jsonl",
            "source": "compact",
        }),
    );
    let close = decoded.lifecycle().unwrap();
    assert_eq!(close.agent_id.as_deref(), Some("sess-old"));
    assert_eq!(
        decoded.context_agent_id().map(AgentSessionId::as_str),
        Some("sess-old")
    );
    assert_eq!(close.transcript_path, None);
    assert_eq!(
        close.signal,
        LifecycleSignal::CompactionEnded {
            auto: None,
            failed: false,
            echo: false,
        }
    );
    let compacting = LifecycleState {
        status: AgentStatus::Running,
        phase: TurnPhase::Reasoning,
        compacting: true,
    };
    assert!(
        !step(
            Some(&compacting),
            None,
            PriorTurnIds::default(),
            &close.signal
        )
        .next
        .compacting
    );

    let resumed = hook_lifecycle(
        &DroidAdapter,
        "SessionStart",
        &json!({
            "session_id": "sess-new",
            "previous_session_id": "sess-parent",
            "transcript_path": "/tmp/sess-new.jsonl",
            "source": "resume",
        }),
    );
    assert_eq!(resumed.agent_id.as_deref(), Some("sess-new"));
    assert_eq!(
        resumed.transcript_path.as_deref(),
        Some("/tmp/sess-new.jsonl")
    );
}

#[test]
fn notification_without_lifecycle_signal_keeps_context_identity() {
    let decoded = hook_output(
        &DroidAdapter,
        "Notification",
        &json!({"session_id": "sess-1"}),
    );

    assert_eq!(
        decoded.event_agent_id().map(AgentSessionId::as_str),
        Some("sess-1")
    );
    assert_eq!(
        decoded.context_agent_id().map(AgentSessionId::as_str),
        Some("sess-1")
    );
    assert!(decoded.lifecycle().cloned().is_none());
}

#[test]
fn local_refresh_drops_stale_last_call_across_compaction_state_and_recovers() {
    use crate::agents::context::reading::{CallSplit, ContextReading, ReadingShapeMarker};
    use crate::agents::context::record::AgentContextRecord;
    use jiff::Timestamp;

    let dir = tempfile::tempdir().unwrap();
    let transcript_path = dir.path().join("compact.jsonl");
    let settings_path = dir.path().join("compact.settings.json");
    let pricing_cache = dir.path().join("pricing.v1.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(
        &pricing_cache,
        r#"{"gpt-5":{"input_cost_per_token":0.00000125,"output_cost_per_token":0.00001,"cache_read_input_token_cost":0.000000125,"cache_creation_input_token_cost":0.00000125,"max_input_tokens":400000}}"#,
    );
    let t1: Timestamp = "2026-07-14T15:13:55Z".parse().unwrap();
    let t2: Timestamp = "2026-07-14T15:14:10Z".parse().unwrap();
    let t3: Timestamp = "2026-07-14T15:14:30Z".parse().unwrap();

    let header = format!(
        "{{\"type\":\"session_start\",\"version\":2,\"cwd\":{}}}\n",
        serde_json::to_string(&dir.path().to_string_lossy()).unwrap()
    );
    let pre_msg = "{\"type\":\"message\",\"id\":\"a1\",\"timestamp\":\"2026-07-14T15:13:55Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"before\"}]}}\n";
    std::fs::write(&transcript_path, format!("{header}{pre_msg}")).unwrap();
    std::fs::write(
        &settings_path,
        r#"{"model":"gpt-5","tokenUsage":{"inputTokens":100000,"outputTokens":20000},"lastCallTokenUsage":{"inputTokens":6700,"outputTokens":825,"cacheCreationTokens":1200,"cacheReadTokens":56900}}"#,
    )
    .unwrap();

    let transcript_text = transcript_path.to_string_lossy().into_owned();
    let mut record = AgentContextRecord::new(
        "droid",
        "compact",
        crate::agents::AgentContext::new("droid", t1),
    );
    let refresh_from_record = |record: &AgentContextRecord| {
        DroidAdapter.local_context_refresh(
            RefreshTrigger::Hook("Stop"),
            &LocalContextRefreshCtx {
                open_permission_since: None,
                prior_permission_settle: None,
                login_env: &std::collections::BTreeMap::new(),
                agent_id: "compact",
                model_hint: None,
                prior_session_name: None,
                prior_model_display_name: None,
                current_transcript_path: Some(&transcript_text),
                prior_transcript_path: record.transcript_path.as_deref(),
                prior_transcript_stat: record.transcript_stat.as_ref(),
                prior_spend_fold: None,
                prior_model_context_limits_key: None,
                shared_pricing_cache_path: &pricing_cache,
            },
        )
    };

    let first = refresh_from_record(&record).expect("initial refresh");
    record.apply_local_refresh(DroidAdapter.spec(), first, t1);
    let tokens = record.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading_shape(), Some(ReadingShapeMarker::Call));
    assert_eq!(
        tokens.decode_reading(t1).reading,
        Some(ContextReading::from_call(
            CallSplit::new(Some(6_700), Some(1_200), Some(56_900), Some(825)).unwrap(),
            t1,
        )),
    );

    let compaction = "{\"type\":\"compaction_state\",\"id\":\"cmp-1\",\"timestamp\":\"2026-07-14T15:14:10Z\",\"summaryTokens\":1200}\n";
    std::fs::write(&transcript_path, format!("{header}{pre_msg}{compaction}")).unwrap();
    let cleared = refresh_from_record(&record).expect("compaction_state triggers refresh");
    record.apply_local_refresh(DroidAdapter.spec(), cleared, t2);
    let tokens = record.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading(), None);
    assert_eq!(tokens.explicit_clear_at(), Some(t2));
    assert_eq!(tokens.context_window_size, Some(400_000));
    assert_eq!(
        tokens.session_usage.as_ref().and_then(|s| s.input_tokens),
        Some(100_000)
    );

    let post_msg = "{\"type\":\"message\",\"id\":\"a2\",\"parentId\":\"a1\",\"timestamp\":\"2026-07-14T15:14:30Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"after\"}]}}\n";
    std::fs::write(
        &transcript_path,
        format!("{header}{pre_msg}{compaction}{post_msg}"),
    )
    .unwrap();
    std::fs::write(
        &settings_path,
        r#"{"model":"gpt-5","tokenUsage":{"inputTokens":105000,"outputTokens":20500},"lastCallTokenUsage":{"inputTokens":3000,"outputTokens":400,"cacheReadTokens":12000}}"#,
    )
    .unwrap();
    let recovered = refresh_from_record(&record).expect("post-compaction assistant restores call");
    record.apply_local_refresh(DroidAdapter.spec(), recovered, t3);
    let tokens = record.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading_shape(), Some(ReadingShapeMarker::Call));
    assert_eq!(
        tokens.decode_reading(t3).reading,
        Some(ContextReading::from_call(
            CallSplit::new(Some(3_000), None, Some(12_000), Some(400)).unwrap(),
            t3,
        )),
    );
}

#[test]
fn parse_spend_reports_read_error_for_unreadable_settings_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sess.settings.json");
    std::fs::create_dir(&path).unwrap();

    let parsed = DroidAdapter.parse_spend(&path, None, &crate::agents::PriceBook::default());
    assert_eq!(parsed.read_error, Some(std::io::ErrorKind::IsADirectory));
    assert!(parsed.entries.is_empty());
}
