use super::*;
use crate::agents::lifecycle::{LifecycleState, PriorTurnIds, TurnPhase, step};
use serde_json::{Value, json};

#[test]
fn outdated_files_compare_only_owned_yaml_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let env = BTreeMap::from([("HERMES_HOME".into(), dir.path().display().to_string())]);
    let integration = HermesAdapter.managed_integration().unwrap();
    assert!(
        integration
            .outdated_files(&env, Default::default())
            .is_empty()
    );
    install::install_at(&path, None).unwrap();
    assert!(
        integration
            .outdated_files(&env, Default::default())
            .is_empty()
    );
    let mut canonical: Value =
        serde_saphyr::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    canonical["hooks"]["pre_llm_call"]
        .as_array_mut()
        .unwrap()
        .push(json!({"command":"echo user"}));
    std::fs::write(&path, format!("hooks: {}\n", canonical["hooks"])).unwrap();
    assert!(
        integration
            .outdated_files(&env, Default::default())
            .is_empty()
    );
    let reserved = ["output_spill", "outbound"].map(|key| {
        let mut config = canonical.clone();
        config["hooks"][key] = json!([canonical["hooks"]["pre_llm_call"][0]]);
        std::fs::write(&path, format!("hooks: {}\n", config["hooks"])).unwrap();
        integration.outdated_files(&env, Default::default())
    });
    assert_eq!(reserved, [Vec::<std::path::PathBuf>::new(), Vec::new()]);
    for retired in [false, true] {
        let mut drift = canonical.clone();
        if retired {
            drift["hooks"]["RetiredEvent"] = json!([canonical["hooks"]["pre_llm_call"][0]]);
        } else {
            drift["hooks"]["pre_llm_call"][0]["timeout"] = json!(999);
        }
        std::fs::write(&path, format!("hooks: {}\n", drift["hooks"])).unwrap();
        assert_eq!(
            integration.outdated_files(&env, Default::default()),
            std::slice::from_ref(&path)
        );
    }
    std::fs::write(&path, "hooks: {pre_llm_call: [{command: echo user}]}\n").unwrap();
    assert!(
        integration
            .outdated_files(&env, Default::default())
            .is_empty()
    );
    std::fs::write(&path, "hooks: [").unwrap();
    assert!(
        integration
            .outdated_files(&env, Default::default())
            .is_empty()
    );
}

fn decode(event: &str, extra: Value) -> HookOutput {
    HermesAdapter
        .decode_hook(
            event,
            &json!({"hook_event_name":event,"session_id":"parent","cwd":"/repo","extra":extra}),
            &BTreeMap::new(),
        )
        .unwrap()
}

fn advance(
    prior: Option<&LifecycleState>,
    key: Option<&str>,
    event: &str,
    extra: Value,
) -> LifecycleState {
    let output = decode(event, extra);
    step(
        prior,
        key,
        PriorTurnIds::default(),
        &output.lifecycle().expect("mapped lifecycle").signal,
    )
    .next
}

#[test]
fn session_start_and_reset_register_without_ending_the_card() {
    for event in ["on_session_start", "on_session_reset"] {
        let output = HermesAdapter
            .decode_hook(
                event,
                &json!({"session_id":"new","extra":{"reason":"new_session"}}),
                &BTreeMap::new(),
            )
            .unwrap();
        assert_eq!(output.event_agent_id().unwrap().as_str(), "new");
        assert!(!output.ends_session());
        let observation = output.lifecycle().expect("session registration");
        assert_eq!(observation.signal, LifecycleSignal::Registered);
        let state = step(None, None, PriorTurnIds::default(), &observation.signal).next;
        assert_eq!(state.status, AgentStatus::Idle);
    }
}

#[test]
fn turns_and_tools_reach_the_consumer_state() {
    let running = advance(None, None, "pre_llm_call", json!({}));
    assert_eq!(running.status, AgentStatus::Running);
    for (tool, effect) in [
        ("write_file", ToolEffect::Editing),
        ("patch", ToolEffect::Editing),
        ("terminal", ToolEffect::Mutating),
        ("read_file", ToolEffect::Observed),
    ] {
        let output = HermesAdapter
            .decode_hook(
                "post_tool_call",
                &json!({"session_id":"parent","tool_name":tool,"extra":{}}),
                &BTreeMap::new(),
            )
            .unwrap();
        assert!(
            matches!(&output.lifecycle().expect("tool").signal, LifecycleSignal::ToolUsed {effect: e,..} if *e==effect)
        );
        let state = step(
            Some(&running),
            None,
            PriorTurnIds::default(),
            &output.lifecycle().unwrap().signal,
        )
        .next;
        assert_eq!(
            state.phase,
            if effect == ToolEffect::Editing {
                TurnPhase::Acting
            } else {
                TurnPhase::Reasoning
            }
        );
    }
    for (reason, status) in [
        ("completed", AgentStatus::Success),
        ("failed", AgentStatus::Failed),
        ("interrupted", AgentStatus::Success),
    ] {
        assert_eq!(
            advance(Some(&running), None, "on_session_end", json!({reason:true})).status,
            status
        );
        assert!(!decode("on_session_end", json!({reason:true})).ends_session());
    }
}

#[test]
fn keyed_prompts_survive_tools_and_late_resolution_preserves_settlement() {
    let running = advance(None, None, "pre_llm_call", json!({}));
    for (kind, expected) in [
        ("approval", AskKind::Permission),
        ("sudo", AskKind::Permission),
        ("clarify", AskKind::Question),
        ("future", AskKind::Question),
    ] {
        let output = decode(
            "on_human_input_request",
            json!({"kind":kind,"request_id":"request"}),
        );
        assert!(
            matches!(&output.lifecycle().expect("native prompt").signal, LifecycleSignal::AwaitingInput {kind,..} if *kind==expected)
        );
        let waiting = advance(
            Some(&running),
            None,
            "on_human_input_request",
            json!({"kind":kind,"request_id":"request"}),
        );
        assert_eq!(waiting.status, AgentStatus::Waiting);
        let after_tool = advance(Some(&waiting), Some("request"), "post_tool_call", json!({}));
        assert_eq!(after_tool.status, AgentStatus::Waiting);
        let resolved = advance(
            Some(&after_tool),
            Some("request"),
            "on_human_input_resolved",
            json!({"request_id":"request"}),
        );
        assert_eq!(resolved.status, AgentStatus::Running);
        let settled = advance(
            Some(&waiting),
            Some("request"),
            "on_session_end",
            json!({"completed":true}),
        );
        assert_eq!(
            advance(
                Some(&settled),
                None,
                "on_human_input_resolved",
                json!({"request_id":"request"})
            ),
            settled
        );
    }
}

#[test]
fn every_installed_event_has_empty_stdout() {
    for event in HERMES_HOOKS.iter().map(|hook| hook.event) {
        let output = decode(
            event,
            json!({"request_id":"r","kind":"approval","child_session_id":"child"}),
        );
        insta::allow_duplicates! {
            insta::assert_snapshot!(match output.reply() {HookReply::Silent => "", HookReply::Json(_) => "unexpected directive"}, @"");
        }
    }
}

#[test]
fn malformed_payloads_are_neutral_and_empty_identity_is_absent() {
    let missing = HermesAdapter
        .decode_hook("", &json!({}), &BTreeMap::new())
        .unwrap();
    let malformed = HermesAdapter
        .decode_hook(
            "on_human_input_request",
            &json!({"session_id":"","extra":42}),
            &BTreeMap::new(),
        )
        .unwrap();
    insta::assert_debug_snapshot!((missing.class(), missing.reply(), malformed.event_agent_id(), malformed.ask_kind(), malformed.reply()), @r"
    (
        Unknown,
        Silent,
        None,
        None,
        Silent,
    )
    ");
}

#[test]
fn request_context_is_occupancy_not_cumulative_usage() {
    for (extra, used, capacity) in [
        (
            json!({"model":"model","usage":{"prompt_tokens":120},"context_length":1000,"response":"private"}),
            Some(120),
            Some(1000),
        ),
        (
            json!({"model":"model","context_length":1000}),
            None,
            Some(1000),
        ),
        (
            json!({"model":"model","usage":{"prompt_tokens":40}}),
            Some(40),
            None,
        ),
        (
            json!({"model":"model","usage":{"prompt_tokens":25},"context_length":2000}),
            Some(25),
            Some(2000),
        ),
    ] {
        let output = decode("post_api_request", extra);
        let context = &output.observed_context().expect("request context").context;
        assert_eq!(context.model_id.as_deref(), Some("model"));
        let tokens = context.tokens.as_ref().unwrap();
        assert_eq!(tokens.reading_tokens(), used);
        assert_eq!(tokens.context_window_size, capacity);
        assert!(context.cost.is_none());
        assert!(!serde_json::to_string(context).unwrap().contains("private"));
    }
}

#[test]
fn child_hooks_pair_on_the_child_session() {
    let start = decode(
        "subagent_start",
        json!({"child_session_id":"child","child_subagent_id":"start-only","child_goal":"task"}),
    );
    let stop = decode(
        "subagent_stop",
        json!({"child_session_id":"child","child_status":"completed"}),
    );
    let start = start.lifecycle().expect("child start");
    let stop = stop.lifecycle().expect("child stop");
    assert_eq!(start.agent_id, stop.agent_id);
    assert_eq!(start.agent_id.as_ref().unwrap().as_str(), "child");
    assert_eq!(start.parent_agent_id.as_ref().unwrap().as_str(), "parent");
    assert_eq!(
        stop.subagent_outcome,
        Some(crate::agents::SubagentOutcome::Succeeded)
    );
    let running = step(None, None, PriorTurnIds::default(), &start.signal).next;
    assert_eq!(running.status, AgentStatus::Running);
    assert_eq!(
        step(Some(&running), None, PriorTurnIds::default(), &stop.signal)
            .next
            .status,
        AgentStatus::Success
    );
    assert!(decode("subagent_stop", json!({})).lifecycle().is_none());
    for status in ["failed", "error", "timeout"] {
        let stopped = decode(
            "subagent_stop",
            json!({"child_session_id":"child","child_status":status}),
        );
        let obs = stopped.lifecycle().unwrap();
        assert_eq!(
            obs.subagent_outcome,
            Some(crate::agents::SubagentOutcome::Failed),
            "{status}"
        );
        assert_eq!(
            step(Some(&running), None, PriorTurnIds::default(), &obs.signal)
                .next
                .status,
            AgentStatus::Failed,
            "{status}"
        );
    }
    for status in [
        "cancelled",
        "canceled",
        "aborted",
        "interrupted",
        "success",
        "succeeded",
        "unknown",
    ] {
        let stopped = decode(
            "subagent_stop",
            json!({"child_session_id":"child","child_status":status}),
        );
        assert_eq!(
            stopped.lifecycle().unwrap().subagent_outcome,
            None,
            "{status}"
        );
    }
}

#[test]
fn launch_and_presets_match_the_classic_parser() {
    insta::assert_json_snapshot!((HermesAdapter.launch_command(&[],Some("-x test")),HermesAdapter.resume_command("session",std::path::Path::new("/repo")),HermesAdapter.spec().launch.permission_args(PermissionMode::Yolo),crate::agents::AgentDefinition::new(&HermesAdapter).plan_compact(crate::agents::CompactRequest::Guided).recipe().map(|recipe| recipe.render("focus"))), @r#"
    [
      [
        "hermes",
        "chat",
        "--cli",
        "--query=-x test"
      ],
      [
        "hermes",
        "chat",
        "--cli",
        "--resume",
        "session"
      ],
      [
        "--yolo"
      ],
      "/compress focus"
    ]
    "#);
    let preset = LaunchPreset {
        model: Some("model".into()),
        effort: Some("high".into()),
        ..LaunchPreset::default()
    };
    assert_eq!(
        HermesAdapter.spec().render_preset(&preset).unwrap(),
        ["--model", "model", "--reasoning", "high"]
    );
    let bad = LaunchPreset {
        effort: Some("bogus".into()),
        ..LaunchPreset::default()
    };
    assert!(HermesAdapter.spec().render_preset(&bad).is_err());
}

#[test]
fn config_home_is_explicit_xdg_independent_and_named_accounts_are_refused() {
    let env = std::collections::BTreeMap::from([
        ("HOME".into(), "/fixture/home".into()),
        ("HERMES_HOME".into(), "/selected".into()),
        ("XDG_CONFIG_HOME".into(), "/elsewhere".into()),
    ]);
    assert_eq!(
        HermesAdapter.config_home(&env),
        Some(std::path::PathBuf::from("/selected"))
    );
    assert_eq!(
        HermesAdapter.skills_home(&env),
        Some(std::path::PathBuf::from("/selected/skills"))
    );
    assert!(matches!(
        crate::agents::login::ProviderLogin::named(
            crate::ids::AgentKind::new_unchecked("hermes"),
            "work".parse().unwrap(),
            "/named".into()
        ),
        Err(crate::agents::login::LoginErr::Unsupported { .. })
    ));
}

#[test]
fn post_api_request_projects_call_split_keeping_model_through_sidecar_ingress() {
    let t1 = jiff::Timestamp::from_second(1_780_000_000).unwrap();
    let split = decode(
        "post_api_request",
        json!({
            "model": "anthropic/claude-sonnet-4-6",
            "context_length": 200_000,
            "usage": {
                "input_tokens": 1_200,
                "cache_write_tokens": 300,
                "cache_read_tokens": 500,
                "output_tokens": 80,
                "prompt_tokens": 2_000,
                "total_tokens": 2_080
            }
        }),
    );
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "hermes",
        "parent",
        crate::agents::context::AgentContext::new("hermes", t1),
    );
    assert!(record.merge_observed(
        "hermes",
        split.observed_context().unwrap().context.clone(),
        t1
    ));
    assert_eq!(
        record.context.model_id.as_deref(),
        Some("anthropic/claude-sonnet-4-6")
    );
    let tokens = record.context.tokens.as_ref().expect("hermes tokens");
    assert_eq!(tokens.context_window_size, Some(200_000));
    let reading = tokens.reading().expect("hermes call reading");
    assert_eq!(reading.occupancy_tokens(), Some(2_000));
    let call = reading.call().expect("hermes 4-bucket split");
    assert_eq!(
        (
            call.fresh_input(),
            call.cache_write(),
            call.cache_read(),
            call.output(),
        ),
        (1_200, 300, 500, 80)
    );

    let t2 = jiff::Timestamp::from_second(1_780_000_010).unwrap();
    let prompt_only = decode(
        "post_api_request",
        json!({
            "model": "openai/gpt-5",
            "usage": {
                "prompt_tokens": 1_500,
                "total_tokens": 1_580
            }
        }),
    );
    assert!(record.merge_observed(
        "hermes",
        prompt_only.observed_context().unwrap().context.clone(),
        t2
    ));
    assert_eq!(record.context.model_id.as_deref(), Some("openai/gpt-5"));
    let fallback = record
        .context
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.reading())
        .expect("prompt_tokens fallback reading");
    assert_eq!(fallback.occupancy_tokens(), Some(1_500));
    assert_eq!(fallback.call(), None);
}

#[test]
fn post_api_request_zero_input_split_falls_back_to_prompt_tokens() {
    let with_prompt = decode(
        "post_api_request",
        json!({
            "model": "openai/gpt-5",
            "context_length": 200_000,
            "usage": {
                "input_tokens": 0,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": 50,
                "prompt_tokens": 12_000
            }
        }),
    );
    let tokens = with_prompt
        .observed_context()
        .expect("fallback context")
        .context
        .tokens
        .as_ref()
        .expect("tokens");
    let reading = tokens.reading().expect("prompt_tokens fallback reading");
    assert_eq!(reading.occupancy_tokens(), Some(12_000));
    assert_eq!(reading.call(), None);

    let zero_only = decode(
        "post_api_request",
        json!({
            "model": "openai/gpt-5",
            "context_length": 200_000,
            "usage": {
                "input_tokens": 0,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": 50
            }
        }),
    );
    assert_eq!(
        zero_only
            .observed_context()
            .and_then(|obs| obs.context.tokens.as_ref())
            .and_then(|tokens| tokens.reading()),
        None
    );
}

#[test]
fn config_home_rejects_relative_root_and_home_ancestors_and_works_without_home() {
    for bad in [
        "relative/hermes",
        "/",
        "/fixture/home",
        "/fixture",
        "/fixture/home/..",
    ] {
        let env = BTreeMap::from([
            ("HOME".into(), "/fixture/home".into()),
            ("HERMES_HOME".into(), bad.into()),
        ]);
        assert_eq!(
            HermesAdapter.config_home(&env),
            Some(PathBuf::from("/fixture/home/.hermes")),
            "{bad}"
        );
    }
    let only_hermes_home = BTreeMap::from([("HERMES_HOME".into(), "/selected".into())]);
    assert_eq!(
        HermesAdapter.config_home(&only_hermes_home),
        Some(PathBuf::from("/selected"))
    );
    for bad in ["relative/hermes", "/"] {
        let env = BTreeMap::from([("HERMES_HOME".into(), bad.into())]);
        assert_eq!(HermesAdapter.config_home(&env), None, "{bad}");
    }
}
