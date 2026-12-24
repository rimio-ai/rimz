use super::*;

use std::path::Path;

use crate::agents::lifecycle::PriorTurnIds;
use crate::agents::testkit::{hook_lifecycle, hook_observation, hook_output};
use crate::agents::{AgentErr, AgentHookClass, AgentStatus, TurnPhase, step};
use serde_json::json;

#[test]
fn version_parser_keeps_the_amp_build_token_only() {
    assert_eq!(
        AmpAdapter
            .parse_version(
                "0.0.1783946745-g8c4c0a (released 2026-07-13T12:45:45.000Z)\n",
                "",
            )
            .as_deref(),
        Some("0.0.1783946745-g8c4c0a")
    );
    assert_eq!(
        AmpAdapter.parse_version("release 0.0.1783946745-g8c4c0a", ""),
        None
    );
    assert_eq!(
        AmpAdapter.parse_version("0.0.1-gnope (released today)", ""),
        None
    );
}

#[test]
fn launch_resume_and_preset_commands_match_amp_cli() {
    assert_eq!(
        AmpAdapter.launch_command(&[], None),
        Some(vec!["amp".to_owned()])
    );
    assert_eq!(
        AmpAdapter.launch_command(&[], Some("")),
        Some(vec!["amp".to_owned()])
    );
    assert_eq!(
        AmpAdapter.launch_command(&["--mode".to_owned(), "high".to_owned()], Some("fix auth")),
        Some(vec![
            "amp".to_owned(),
            "--mode".to_owned(),
            "high".to_owned(),
            "-x".to_owned(),
            "fix auth".to_owned(),
            "--plugin-ready-timeout".to_owned(),
            "30".to_owned(),
            "--no-archive-after-execute".to_owned(),
        ])
    );
    assert_eq!(
        AmpAdapter.resume_command("T-abc123", Path::new("/tmp")),
        Some(vec![
            "amp".to_owned(),
            "threads".to_owned(),
            "continue".to_owned(),
            "T-abc123".to_owned(),
        ])
    );
    assert!(
        AmpAdapter
            .spec()
            .launch
            .preset_arg_matcher(crate::agents::PresetField::Effort)
            .is_none()
    );
    assert_eq!(AmpAdapter.spec().launch.fork_command("T-abc123"), None);
    assert_eq!(
        crate::agents::AgentDefinition::new(&AmpAdapter)
            .plan_compact(crate::agents::CompactRequest::Plain),
        crate::agents::ActionPlan::Unsupported
    );
}

#[test]
fn lifecycle_events_map_through_the_shared_state_machine() {
    let registered = hook_lifecycle(
        &AmpAdapter,
        "session_start",
        &json!({
            "session_id": "T-abc123",
            "cwd": "/tmp/repo",
            "model": "high",
            "effort": "xhigh"
        }),
    );
    assert_eq!(registered.agent_id.as_deref(), Some("T-abc123"));
    assert_eq!(registered.worktree_path.as_deref(), Some("/tmp/repo"));
    assert_eq!(registered.launch.model.as_deref(), Some("high"));
    assert_eq!(registered.launch.effort.as_deref(), Some("xhigh"));
    assert_eq!(registered.origin, Some(SessionOrigin::Fresh));
    let mut state = step(None, None, PriorTurnIds::default(), &registered.signal).next;
    assert_eq!(state.status, AgentStatus::Idle);

    let started = hook_lifecycle(
        &AmpAdapter,
        "agent_start",
        &json!({ "session_id": "T-abc123", "prompt": "  fix auth  " }),
    );
    assert_eq!(started.prompt.as_deref(), Some("fix auth"));
    assert_eq!(started.task.as_deref(), Some("fix auth"));
    state = step(Some(&state), None, PriorTurnIds::default(), &started.signal).next;
    assert_eq!(state.status, AgentStatus::Running);
    assert_eq!(state.phase, TurnPhase::Reasoning);

    let tool = hook_lifecycle(
        &AmpAdapter,
        "tool_result",
        &json!({
            "session_id": "T-abc123",
            "tool_name": "unknown_dynamic_tool",
            "files_modified": true,
            "status": "done"
        }),
    );
    state = step(Some(&state), None, PriorTurnIds::default(), &tool.signal).next;
    assert_eq!(state.status, AgentStatus::Running);
    assert_eq!(state.phase, TurnPhase::Acting);

    let waiting = hook_lifecycle(
        &AmpAdapter,
        "permission_ask",
        &json!({ "session_id": "T-abc123" }),
    );
    state = step(Some(&state), None, PriorTurnIds::default(), &waiting.signal).next;
    assert_eq!(state.status, AgentStatus::Waiting);

    for (status, expected) in [
        ("done", AgentStatus::Success),
        ("error", AgentStatus::Failed),
        ("cancelled", AgentStatus::Idle),
    ] {
        let ended = hook_lifecycle(
            &AmpAdapter,
            "agent_end",
            &json!({ "session_id": "T-abc123", "status": status }),
        );
        assert_eq!(
            step(Some(&state), None, PriorTurnIds::default(), &ended.signal)
                .next
                .status,
            expected
        );
    }
    let cancelled = hook_lifecycle(
        &AmpAdapter,
        "agent_end",
        &json!({ "session_id": "T-abc123", "status": "cancelled" }),
    );
    assert_eq!(
        cancelled.signal,
        LifecycleSignal::TurnInterrupted { turn_id: None }
    );
}

#[test]
fn files_modified_flag_precedes_static_tool_fallback() {
    for (payload, effect) in [
        (
            json!({ "session_id": "T-abc123", "tool_name": "read", "files_modified": true }),
            ToolEffect::Editing,
        ),
        (
            json!({ "session_id": "T-abc123", "tool_name": "apply_patch", "files_modified": false }),
            ToolEffect::Mutating,
        ),
        (
            json!({ "session_id": "T-abc123", "tool_name": "apply_patch" }),
            ToolEffect::Editing,
        ),
        (
            json!({ "session_id": "T-abc123", "tool_name": "read" }),
            ToolEffect::Mutating,
        ),
    ] {
        let observed = hook_lifecycle(&AmpAdapter, "tool_result", &payload);
        assert_eq!(
            observed.signal,
            LifecycleSignal::ToolUsed {
                effect,
                name: None,
                native_key: None,
                turn_id: None,
            }
        );
    }
}

#[test]
fn agent_end_extracts_the_supervised_final_answer() {
    let payload = json!({
        "session_id": "T-abc123",
        "status": "done",
        "last_assistant_message": "  Fixed the race.  "
    });
    assert_eq!(
        hook_output(&AmpAdapter, "agent_end", &payload)
            .final_message()
            .map(str::to_owned)
            .as_deref(),
        Some("Fixed the race.")
    );
    assert_eq!(
        hook_output(&AmpAdapter, "tool_result", &payload)
            .final_message()
            .map(str::to_owned),
        None
    );
}

#[test]
fn ask_classification_and_neutral_output_are_pinned() {
    let classified = hook_output(
        &AmpAdapter,
        "permission_ask",
        &json!({ "session_id": "T-abc123" }),
    );
    assert_eq!(classified.class(), AgentHookClass::AwaitingUser);
    assert_eq!(classified.ask_kind(), Some(AskKind::Permission));
    insta::assert_snapshot!(
        format!("{:?}", hook_output(&AmpAdapter, "permission_ask", &Value::Null).json_reply().cloned()),
        @"None"
    );
}

#[test]
fn malformed_payloads_fold_to_no_observation() {
    insta::assert_snapshot!(
        format!("{:?}", hook_observation(&AmpAdapter, "agent_start", &json!({ "prompt": "missing id" }))),
        @"None"
    );
    insta::assert_snapshot!(
        format!("{:?}", hook_observation(&AmpAdapter, "agent_start", &json!("junk"))),
        @"None"
    );
}

#[test]
fn install_preview_drift_and_uninstall_only_touch_managed_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugins/rimz.ts");
    let events = || {
        AMP_HOOKS
            .iter()
            .map(|hook| hook.event.to_owned())
            .collect::<Vec<_>>()
    };

    let installed = AMP_MANAGED_SOURCE.install_into(&path).unwrap();
    assert!(!installed.files[0].existed);
    assert_eq!(installed.installed_events, events());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), PLUGIN_SOURCE);
    assert!(AMP_MANAGED_SOURCE.installed_at(&path));
    assert!(AMP_MANAGED_SOURCE.outdated_files_at(&path).is_empty());

    std::fs::write(&path, "// stale _rimz_managed plugin\n").unwrap();
    assert_eq!(
        AMP_MANAGED_SOURCE.outdated_files_at(&path),
        std::slice::from_ref(&path)
    );
    let preview = AMP_MANAGED_SOURCE.preview_at(&path).unwrap();
    assert!(preview.files[0].existed);
    assert_eq!(preview.files[0].candidate, PLUGIN_SOURCE);
    AMP_MANAGED_SOURCE.install_into(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), PLUGIN_SOURCE);

    let removed = AMP_MANAGED_SOURCE.uninstall_from(&path).unwrap();
    assert_eq!(removed.removed_events, events());
    assert!(!path.exists());
    assert!(AMP_MANAGED_SOURCE.outdated_files_at(&path).is_empty());

    let user_path = dir.path().join("user.ts");
    std::fs::write(&user_path, "// user plugin\n").unwrap();
    assert!(AMP_MANAGED_SOURCE.outdated_files_at(&user_path).is_empty());
    assert!(matches!(
        AMP_MANAGED_SOURCE.install_into(&user_path),
        Err(AgentErr::Install { agent: "amp", .. })
    ));
    assert!(matches!(
        AMP_MANAGED_SOURCE.preview_at(&user_path),
        Err(AgentErr::Install { agent: "amp", .. })
    ));
    assert!(
        AMP_MANAGED_SOURCE
            .uninstall_from(&user_path)
            .unwrap()
            .removed_events
            .is_empty()
    );
    assert_eq!(
        std::fs::read_to_string(&user_path).unwrap(),
        "// user plugin\n"
    );
}

#[test]
fn plugin_source_pins_active_thread_observation_wire_and_pid() {
    assert!(
        PLUGIN_SOURCE
            .lines()
            .next()
            .unwrap()
            .contains("_rimz_managed")
    );
    assert!(PLUGIN_SOURCE.contains("\"hooks\", \"feed\", \"--source\", \"amp\""));
    assert!(PLUGIN_SOURCE.contains("RIMZ_AGENT_PID: String(process.ppid)"));
    assert!(PLUGIN_SOURCE.contains("amp.activeThread.current"));
    assert!(PLUGIN_SOURCE.contains("awaiting-approval"));
    assert!(PLUGIN_SOURCE.contains("filesModifiedByToolCall"));
    assert!(PLUGIN_SOURCE.contains("sendQueue = sendQueue.then"));
    assert!(PLUGIN_SOURCE.contains("lastAssistantMessage(event.messages)"));
    assert!(PLUGIN_SOURCE.contains("files == null ? undefined"));
    assert!(!PLUGIN_SOURCE.contains("amp.on(\"tool.call\""));
    for event in ["session.start", "agent.start", "tool.result", "agent.end"] {
        assert!(PLUGIN_SOURCE.contains(event), "plugin missing {event}");
    }
}

#[test]
fn amp_plugin_path_and_account_probe_read_login_env_only() {
    use crate::agents::account::{AccountProbe, AccountProbeError};

    let empty = BTreeMap::new();
    assert!(amp_plugin_path(&empty).is_err());
    assert!(matches!(
        AmpAdapter.probe_account(&empty),
        AccountProbe::Unavailable(AccountProbeError::SourceUnavailable)
    ));

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let xdg = dir.path().join("xdg");
    let explicit = dir.path().join("custom/plugin.ts");

    let home_env = BTreeMap::from([("HOME".into(), home.display().to_string())]);
    assert_eq!(
        amp_plugin_path(&home_env).unwrap(),
        home.join(".config/amp/plugins/rimz.ts")
    );
    assert!(matches!(
        AmpAdapter.probe_account(&home_env),
        AccountProbe::LoggedOut
    ));

    let xdg_env = BTreeMap::from([
        ("HOME".into(), home.display().to_string()),
        ("XDG_CONFIG_HOME".into(), xdg.display().to_string()),
    ]);
    assert_eq!(
        amp_plugin_path(&xdg_env).unwrap(),
        xdg.join("amp/plugins/rimz.ts")
    );

    let explicit_env = BTreeMap::from([
        ("HOME".into(), home.display().to_string()),
        ("RIMZ_AMP_PLUGIN".into(), explicit.display().to_string()),
    ]);
    assert_eq!(amp_plugin_path(&explicit_env).unwrap(), explicit);

    let secrets = home.join(".local/share/amp/secrets.json");
    std::fs::create_dir_all(secrets.parent().unwrap()).unwrap();
    std::fs::write(&secrets, "{}").unwrap();
    assert!(matches!(
        AmpAdapter.probe_account(&home_env),
        AccountProbe::Found(_)
    ));

    let key_env = BTreeMap::from([("AMP_API_KEY".into(), "sgamp_test".into())]);
    assert!(matches!(
        AmpAdapter.probe_account(&key_env),
        AccountProbe::Found(_)
    ));
}
