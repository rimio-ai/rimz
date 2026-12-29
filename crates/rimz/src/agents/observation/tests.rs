use serde_json::json;

use super::{
    AgentLifecycleObservation, AgentUsageSummary, Automation, LaunchRecord, WorkflowTier,
    payload_has_context_observation,
};
use crate::agents::context::reading::{CallSplit, ContextReading};

#[derive(Debug, PartialEq, serde::Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
enum DepthlessAutomation {
    Loop,
    Workflow { workflow: String, step: String },
}

#[test]
fn workflow_depth_decodes_both_ways_across_the_older_shape() {
    let older = json!({"by": "workflow", "workflow": "land", "step": "build"});
    let decoded: Automation = serde_json::from_value(older).unwrap();
    assert_eq!(decoded.workflow_depth(), 1, "{decoded:?}");
    assert_eq!(
        decoded,
        Automation::Workflow {
            workflow: "land".into(),
            step: "build".into(),
            depth: None,
            tier: None,
        }
    );
    assert_eq!(Automation::Loop.workflow_depth(), 0);
    let newer = serde_json::to_value(Automation::Workflow {
        workflow: "land".into(),
        step: "build".into(),
        depth: Some(2),
        tier: Some(WorkflowTier::Machine),
    })
    .unwrap();
    assert_eq!(newer["depth"], 2);
    assert_eq!(newer["tier"], "machine");
    assert_eq!(
        serde_json::from_value::<DepthlessAutomation>(newer.clone()).unwrap(),
        DepthlessAutomation::Workflow {
            workflow: "land".into(),
            step: "build".into(),
        }
    );
    let decoded_newer: Automation = serde_json::from_value(newer).unwrap();
    assert_eq!(decoded_newer.workflow_depth(), 3);
    assert_eq!(
        decoded_newer,
        Automation::Workflow {
            workflow: "land".into(),
            step: "build".into(),
            depth: Some(2),
            tier: Some(WorkflowTier::Machine),
        }
    );
}

#[test]
fn tier_passes_share_move_detection_and_short_and_full_descriptions() {
    let wire = serde_json::json!({
        "tier": "senior", "model": "fable",
        "unbuildable": [{"model": "opus", "error": "drop the user-only skill"}],
        "skipped": [{"model": "astra", "reason": "logged_out"}]
    });
    let mut stamp: super::TierStamp = serde_json::from_value(wire.clone()).unwrap();
    assert!(stamp.moved());
    assert_eq!(
        stamp
            .passes()
            .map(|pass| pass.to_string())
            .collect::<Vec<_>>(),
        ["opus: not buildable", "astra: logged out"]
    );
    assert_eq!(
        stamp
            .passes()
            .map(|pass| format!("{pass:#}"))
            .collect::<Vec<_>>(),
        [
            "opus: not buildable: drop the user-only skill",
            "astra: logged out"
        ]
    );
    assert_eq!(serde_json::to_value(&stamp).unwrap(), wire);
    stamp.skipped.clear();
    assert!(stamp.moved());
    stamp.unbuildable.clear();
    assert!(!stamp.moved());
    assert!(stamp.passes().next().is_none());
    assert!(
        serde_json::to_value(&stamp)
            .unwrap()
            .get("unbuildable")
            .is_none()
    );

    #[derive(serde::Deserialize)]
    struct OldStamp {
        tier: crate::config::tiers::ModelTier,
        model: String,
        skipped: Vec<super::TierSkip>,
    }
    let old: OldStamp = serde_json::from_value(wire).unwrap();
    assert_eq!(old.tier, stamp.tier);
    assert_eq!(old.model, stamp.model);
    assert_eq!(old.skipped.len(), 1);
}

#[test]
fn middleware_stamp_wire_shape_and_assist_gating() {
    let wire = json!({
        "changes": [
            {"field": "model", "before": null, "after": "sonnet"},
            {"field": "maxTurns", "before": 5, "after": 10},
            {"field": "fast", "before": false, "after": null}
        ],
        "notes": ["routed off opus"]
    });
    let mut stored: super::MiddlewareStamp = serde_json::from_value(wire.clone()).unwrap();
    assert!(!stored.is_empty());
    assert!(!stored.changes.is_empty());
    assert!(!stored.records_assist());
    assert_eq!(serde_json::to_value(&stored).unwrap(), wire);
    assert_eq!(stored.changes[0].before_display(), "unset");
    assert_eq!(stored.changes[0].after_display(), "sonnet");
    assert_eq!(stored.changes[1].before_display(), "5");
    assert_eq!(stored.changes[2].before_display(), "false");
    assert_eq!(stored.changes[2].after_display(), "unset");

    let constructed = super::MiddlewareStamp::new(stored.changes.clone(), stored.notes.clone());
    assert!(!constructed.records_assist());
    assert_eq!(constructed, stored);

    let fresh =
        super::MiddlewareStamp::from_evaluation(stored.changes.clone(), stored.notes.clone());
    assert!(fresh.records_assist());
    let fresh_wire = serde_json::to_value(&fresh).unwrap();
    assert_eq!(fresh_wire, wire);
    assert!(fresh_wire.get("assist_pending").is_none());
    let round_tripped: super::MiddlewareStamp = serde_json::from_value(fresh_wire).unwrap();
    assert!(!round_tripped.records_assist());
    assert_eq!(fresh, round_tripped);
    assert_eq!(fresh, stored);

    let note_only_fresh = super::MiddlewareStamp::from_evaluation(Vec::new(), stored.notes.clone());
    assert!(!note_only_fresh.is_empty());
    assert!(note_only_fresh.changes.is_empty());
    assert!(!note_only_fresh.records_assist());

    stored.changes.clear();
    assert!(!stored.is_empty());
    assert!(stored.changes.is_empty());
    assert!(!stored.records_assist());
    let note_only = serde_json::to_value(&stored).unwrap();
    assert!(note_only.get("changes").is_none());
    assert_eq!(note_only["notes"], json!(["routed off opus"]));

    let change_only = super::MiddlewareStamp::new(
        vec![super::MiddlewareFieldChange {
            field: "mode".into(),
            before: None,
            after: Some(super::MiddlewareValue::String("ask".into())),
        }],
        Vec::new(),
    );
    let change_wire = serde_json::to_value(&change_only).unwrap();
    assert!(change_wire.get("notes").is_none());
    assert_eq!(
        change_wire["changes"],
        json!([{"field": "mode", "before": null, "after": "ask"}])
    );

    let launch: super::LaunchParams = serde_json::from_value(json!({
        "middleware": wire
    }))
    .unwrap();
    assert_eq!(serde_json::to_value(&launch).unwrap()["middleware"], wire);
}

#[test]
fn context_observation_evidence_is_presence_based() {
    assert!(!payload_has_context_observation(&json!({})));
    assert!(!payload_has_context_observation(
        &json!({"unrelated": null})
    ));
    assert!(!payload_has_context_observation(
        &json!({"permission_mode": "auto"})
    ));
    for key in [
        "model",
        "provider",
        "effort",
        "rate_limits",
        "total_cost_usd",
        "context_window",
        "total_tokens",
        "context_pct",
    ] {
        assert!(
            payload_has_context_observation(&json!({key: null})),
            "{key} presence is context evidence"
        );
    }
}

#[test]
fn zero_split_with_a_nonzero_total_is_an_estimate_not_a_call() {
    let mut usage = AgentUsageSummary {
        context_window: Some(372_400),
        total_tokens: Some(19_359),
        fresh_input_tokens: Some(0),
        cache_read_input_tokens: Some(0),
        cache_write_input_tokens: Some(0),
        output_tokens: Some(0),
        ..Default::default()
    };
    assert_eq!(usage.reading().and_then(ContextReading::call), None);
    assert_eq!(
        usage.reading().and_then(ContextReading::occupancy_tokens),
        Some(19_359)
    );
    assert_eq!(usage.merge(None, None).context_pct, Some(5));

    for total in [Some(0), None] {
        usage.total_tokens = total;
        assert_eq!(usage.reading().and_then(ContextReading::call), None);
        assert_eq!(
            usage.reading().and_then(ContextReading::occupancy_tokens),
            total
        );
    }
    usage.total_tokens = Some(19_359);
    for (fresh, read, write) in [(1, 0, 0), (0, 1, 0), (0, 0, 1)] {
        usage.fresh_input_tokens = Some(fresh);
        usage.cache_read_input_tokens = Some(read);
        usage.cache_write_input_tokens = Some(write);
        assert_eq!(
            usage
                .reading()
                .and_then(ContextReading::call)
                .map(CallSplit::input_tokens),
            Some(1)
        );
    }
}

#[test]
fn usage_merge_replaces_prior_reading_whole_and_resolves_percentage_once() {
    let prior = AgentUsageSummary {
        context_pct: Some(91),
        context_window: Some(200_000),
        context_capacity: None,
        total_tokens: Some(80_000),
        run_total_tokens: Some(120_000),
        cache_read_input_tokens: Some(60_000),
        cache_write_input_tokens: Some(5_000),
        fresh_input_tokens: Some(15_000),
        output_tokens: Some(2_000),
        ..AgentUsageSummary::default()
    };
    let incoming = AgentUsageSummary {
        total_tokens: Some(100_000),
        fresh_input_tokens: Some(35_000),
        ..AgentUsageSummary::default()
    };

    let merged = incoming.merge(Some(&prior), Some(1_000_000));

    assert_eq!(merged.context_window, Some(200_000));
    assert_eq!(
        merged.reading().and_then(ContextReading::occupancy_tokens),
        Some(35_000)
    );
    assert_eq!(merged.context_pct, Some(17));
    assert_eq!(merged.total_tokens, Some(100_000));
    assert_eq!(merged.cache_read_input_tokens, None);
    assert_eq!(merged.cache_write_input_tokens, None);
    assert_eq!(merged.output_tokens, None);
    assert_eq!(merged.run_total_tokens, Some(120_000));
    assert_eq!(
        AgentUsageSummary {
            run_total_tokens: Some(150_000),
            ..Default::default()
        }
        .merge(Some(&merged), None)
        .run_total_tokens,
        Some(150_000)
    );
}

#[test]
fn usage_merge_honors_explicit_prior_and_default_window_precedence() {
    let explicit = AgentUsageSummary {
        context_pct: Some(7),
        total_tokens: Some(100_000),
        ..AgentUsageSummary::default()
    }
    .merge(None, Some(200_000));
    assert_eq!(explicit.context_pct, Some(7));

    let derived = AgentUsageSummary {
        total_tokens: Some(100_000),
        ..AgentUsageSummary::default()
    }
    .merge(None, Some(200_000));
    assert_eq!(derived.context_pct, Some(50));
    assert_eq!(derived.context_window, None);

    let prior = AgentUsageSummary {
        context_pct: Some(63),
        ..AgentUsageSummary::default()
    };
    assert_eq!(
        AgentUsageSummary::default()
            .merge(Some(&prior), None)
            .context_pct,
        Some(63)
    );
}

#[test]
fn usage_merge_keeps_window_and_published_capacity_paired() {
    let prior = AgentUsageSummary {
        context_window: Some(983_010),
        context_capacity: Some(1_048_576),
        ..Default::default()
    };
    let sparse = AgentUsageSummary::default().merge(Some(&prior), None);
    assert_eq!(sparse.context_window, prior.context_window);
    assert_eq!(sparse.context_capacity, prior.context_capacity);

    let switched = AgentUsageSummary {
        context_window: Some(200_000),
        ..Default::default()
    }
    .merge(Some(&prior), None);
    assert_eq!(switched.context_window, Some(200_000));
    assert_eq!(switched.context_capacity, None);

    let published = AgentUsageSummary {
        context_window: Some(200_000),
        context_capacity: Some(400_000),
        ..Default::default()
    };
    assert_eq!(published.merge(Some(&prior), None), published);
}

#[test]
fn report_to_resolve_follows_explicit_then_fire_then_one_task_then_nobody() {
    use super::ReportTo;
    for (explicit, under_fire, one_task, expected) in [
        (Some(true), false, false, ReportTo::Launcher),
        (Some(true), false, true, ReportTo::Launcher),
        (Some(true), true, false, ReportTo::Launcher),
        (Some(true), true, true, ReportTo::Launcher),
        (Some(false), false, false, ReportTo::Nobody),
        (Some(false), false, true, ReportTo::Nobody),
        (Some(false), true, false, ReportTo::Nobody),
        (Some(false), true, true, ReportTo::Nobody),
        (None, true, false, ReportTo::Launcher),
        (None, true, true, ReportTo::Launcher),
        (None, false, true, ReportTo::Launcher),
        (None, false, false, ReportTo::Nobody),
    ] {
        assert_eq!(
            ReportTo::resolve(explicit, under_fire, one_task),
            expected,
            "explicit={explicit:?} under_fire={under_fire} one_task={one_task}"
        );
    }
}

#[test]
fn launch_params_and_agent_state_report_to_serde_is_forward_and_backward_compatible() {
    use super::{LaunchParams, ReportTo};
    use crate::agents::AgentState;
    use jiff::Timestamp;

    let old_params: LaunchParams = serde_json::from_str("{}").unwrap();
    assert_eq!(old_params.report_to, ReportTo::Launcher);
    let default_json = serde_json::to_value(&old_params).unwrap();
    assert!(default_json.get("report_to").is_none(), "{default_json}");

    let nobody_params = LaunchParams {
        report_to: ReportTo::Nobody,
        ..LaunchParams::default()
    };
    let nobody_json = serde_json::to_value(&nobody_params).unwrap();
    assert_eq!(nobody_json["report_to"], serde_json::json!("nobody"));
    assert_eq!(
        serde_json::from_value::<LaunchParams>(nobody_json.clone()).unwrap(),
        nobody_params
    );

    #[derive(serde::Deserialize)]
    struct OldLaunchParams {
        #[serde(default)]
        profile: Option<String>,
    }
    let decoded_old: OldLaunchParams = serde_json::from_value(nobody_json).unwrap();
    assert_eq!(decoded_old.profile, None);

    let mut state = crate::testkit::agent_state("claude", "peer-1", Timestamp::UNIX_EPOCH);
    assert_eq!(state.report_to, ReportTo::Launcher);
    let state_default = serde_json::to_value(&state).unwrap();
    assert!(state_default.get("report_to").is_none(), "{state_default}");
    assert_eq!(
        serde_json::from_value::<AgentState>(state_default)
            .unwrap()
            .report_to,
        ReportTo::Launcher
    );

    state.report_to = ReportTo::Nobody;
    let state_nobody = serde_json::to_value(&state).unwrap();
    assert_eq!(state_nobody["report_to"], serde_json::json!("nobody"));
    assert_eq!(
        serde_json::from_value::<AgentState>(state_nobody.clone())
            .unwrap()
            .report_to,
        ReportTo::Nobody
    );
    #[derive(serde::Deserialize)]
    struct OldAgentState {
        agent_id: String,
    }
    let old_row: OldAgentState = serde_json::from_value(state_nobody).unwrap();
    assert_eq!(old_row.agent_id, "peer-1");
}

#[test]
fn replay_harness_converts_legacy_agent_and_keeps_same_kind_harness() {
    use super::{LaunchRecord, ReplayHarness};
    use crate::agents::find_runtime;

    let opencode = find_runtime("opencode").expect("opencode runtime");
    let opencode_mini = find_runtime("opencode-mini").expect("opencode-mini runtime");
    let antigravity = find_runtime("antigravity").expect("antigravity runtime");

    let converted = LaunchRecord {
        harness: Some("opencode-mini".into()),
        ..Default::default()
    };
    assert_eq!(
        converted.replay_harness("opencode"),
        ReplayHarness {
            runtime: Some(opencode_mini),
            discarded_legacy_agent: None,
        }
    );

    let wrong_harness = LaunchRecord {
        harness: Some("codex".into()),
        ..Default::default()
    };
    assert_eq!(
        wrong_harness.replay_harness("claude"),
        ReplayHarness::default()
    );

    for (legacy_agent, session_kind, expected_runtime) in [
        ("opencode-mini", "opencode", opencode_mini),
        ("opencode", "opencode", opencode),
        ("agy", "antigravity", antigravity),
    ] {
        let record = LaunchRecord {
            agent: Some(legacy_agent.into()),
            ..Default::default()
        };
        assert_eq!(
            record.replay_harness(session_kind),
            ReplayHarness {
                runtime: Some(expected_runtime),
                discarded_legacy_agent: None,
            },
            "legacy_agent={legacy_agent} session_kind={session_kind}"
        );
    }

    for (legacy_agent, session_kind) in [
        ("codex", "claude"),
        ("astra", "codex"),
        ("nosuch", "claude"),
    ] {
        let record = LaunchRecord {
            agent: Some(legacy_agent.into()),
            ..Default::default()
        };
        assert_eq!(
            record.replay_harness(session_kind),
            ReplayHarness {
                runtime: None,
                discarded_legacy_agent: Some(legacy_agent.into()),
            },
            "legacy_agent={legacy_agent} session_kind={session_kind}"
        );
    }

    for agent in [None, Some(""), Some("   ")] {
        let record = LaunchRecord {
            agent: agent.map(str::to_owned),
            ..Default::default()
        };
        assert_eq!(
            record.replay_harness("claude"),
            ReplayHarness::default(),
            "agent={agent:?}"
        );
    }
}

#[test]
fn assign_ask_ids_mints_blocking_reuses_queued_and_stays_lazy() {
    use crate::agents::{
        AgentState, AgentStatus, AnsweredQuestion, AskKind, AskQueueEdit, LifecycleSignal,
        QueuedAsk, QueuedQuestion,
    };
    use crate::ids::AskId;
    use crate::transcript::AskQuestion;
    use jiff::Timestamp;

    let mut prior_calls = 0usize;
    let mut blocking = AgentLifecycleObservation::new(
        Some("sess-1".into()),
        LifecycleSignal::AwaitingInput {
            kind: AskKind::Permission,
            ask_id: None,
            detail: Some("Bash: echo ok".to_owned()),
            extra_questions: 0,
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    blocking.assign_ask_ids(|_| -> Option<&AgentState> {
        prior_calls += 1;
        None
    });
    assert_eq!(
        prior_calls, 0,
        "hooks without ask_queue must not read prior state"
    );
    let LifecycleSignal::AwaitingInput { ask_id, .. } = &blocking.signal else {
        panic!("expected awaiting input");
    };
    let minted = ask_id.clone().expect("id-less blocking ask gets an AskId");

    blocking.assign_ask_ids(|_| -> Option<&AgentState> { None });
    let LifecycleSignal::AwaitingInput { ask_id, .. } = &blocking.signal else {
        panic!("expected awaiting input");
    };
    assert_eq!(ask_id.as_ref(), Some(&minted));

    let existing_id = AskId::parse("ask_0123456789abcdef").unwrap();
    let mut prior = AgentState::stub("codex", "sess-1", AgentStatus::Running);
    prior.queued_asks.push(QueuedAsk {
        id: existing_id.clone(),
        detail: "Existing?".to_owned(),
        native_key: "key-existing".to_owned(),
        since: Timestamp::UNIX_EPOCH,
    });
    let dummy_question = |text: &str| AskQuestion {
        question: text.to_owned(),
        options: Vec::new(),
        multi_select: false,
        has_option_previews: false,
    };
    let mut queued_obs = AgentLifecycleObservation::new(
        Some("sess-1".into()),
        LifecycleSignal::ToolUsed {
            effect: crate::agents::ToolEffect::Observed,
            name: Some("request_user_input_async".to_owned()),
            native_key: None,
            turn_id: None,
        },
    );
    queued_obs.ask_queue = Some(AskQueueEdit {
        queued: vec![
            QueuedQuestion {
                ask_id: None,
                native_key: "key-existing".to_owned(),
                detail: "Existing?".to_owned(),
                question: dummy_question("Existing?"),
            },
            QueuedQuestion {
                ask_id: None,
                native_key: "key-fresh".to_owned(),
                detail: "Fresh?".to_owned(),
                question: dummy_question("Fresh?"),
            },
        ],
        answered: vec![
            AnsweredQuestion {
                ask_id: None,
                native_key: "key-existing".to_owned(),
                answer: "yes".to_owned(),
            },
            AnsweredQuestion {
                ask_id: None,
                native_key: "key-missing".to_owned(),
                answer: "no".to_owned(),
            },
        ],
        clear_all: false,
    });
    let mut lookups = 0usize;
    queued_obs.assign_ask_ids(|id| {
        lookups += 1;
        (id.as_str() == "sess-1").then_some(&prior)
    });
    assert_eq!(lookups, 1);
    let edit = queued_obs.ask_queue.as_ref().unwrap();
    assert_eq!(edit.queued[0].ask_id.as_ref(), Some(&existing_id));
    let fresh_id = edit.queued[1]
        .ask_id
        .as_ref()
        .expect("fresh queued question gets a minted AskId");
    assert_ne!(fresh_id, &existing_id);
    assert_eq!(edit.answered[0].ask_id.as_ref(), Some(&existing_id));
    assert_eq!(edit.answered[1].ask_id, None);
}

#[test]
fn resolved_keyed_ask_releases_only_root_proven_resolved_waiting_asks() {
    use crate::agents::{
        AgentState, AgentStatus, AskKind, LifecycleSignal, OpenAsk, ToolEffect, definition_by_kind,
    };
    use crate::ids::AskId;
    use jiff::Timestamp;

    let claude = definition_by_kind("claude").expect("claude built-in");
    let temp = tempfile::tempdir().unwrap();
    let transcript = temp.path().join("chat.jsonl");
    std::fs::write(
        &transcript,
        concat!(
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_open","content":"answered"}]}}"#,
            "\n"
        ),
    )
    .unwrap();
    let resolved_payload = json!({ "transcript_path": transcript.display().to_string() });
    let unresolved_payload = json!({});

    let mut waiting = AgentState::stub("claude", "sess-1", AgentStatus::Waiting);
    waiting.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: AskKind::Question,
        detail: Some("Pick?".to_owned()),
        native_key: Some("toolu_open".to_owned()),
        since: Timestamp::UNIX_EPOCH,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });

    let sibling_tool = AgentLifecycleObservation::new(
        Some("sess-1".into()),
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: Some("Read".to_owned()),
            native_key: Some("toolu_other".to_owned()),
            turn_id: None,
        },
    );
    let empty_env = std::collections::BTreeMap::new();
    let derived = sibling_tool
        .resolved_keyed_ask(claude, &resolved_payload, &empty_env, |_| Some(&waiting))
        .expect("proven resolved ask releases before sibling tool");
    assert_eq!(derived.agent_id.as_deref(), Some("sess-1"));
    assert_eq!(
        derived.signal,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: Some("toolu_open".to_owned()),
            turn_id: None,
        }
    );
    assert!(
        sibling_tool
            .resolved_keyed_ask(claude, &unresolved_payload, &empty_env, |_| Some(&waiting))
            .is_none(),
        "missing transcript proof must keep the ask open"
    );

    let parked_end = AgentLifecycleObservation::new(
        Some("sess-1".into()),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: None,
        },
    );
    assert!(
        parked_end
            .resolved_keyed_ask(claude, &resolved_payload, &empty_env, |_| Some(&waiting))
            .is_some(),
        "proven resolved ask releases before clean parked turn end"
    );

    let matching_tool = AgentLifecycleObservation::new(
        Some("sess-1".into()),
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: Some("AskUserQuestion".to_owned()),
            native_key: Some("toolu_open".to_owned()),
            turn_id: None,
        },
    );
    assert!(
        matching_tool
            .resolved_keyed_ask(claude, &resolved_payload, &empty_env, |_| Some(&waiting))
            .is_none()
    );

    let mut child_lookups = 0usize;
    let mut child_tool = sibling_tool.clone();
    child_tool.parent_agent_id = Some("parent-1".into());
    assert!(
        child_tool
            .resolved_keyed_ask(
                claude,
                &resolved_payload,
                &empty_env,
                |_| -> Option<&AgentState> {
                    child_lookups += 1;
                    Some(&waiting)
                }
            )
            .is_none()
    );
    assert_eq!(
        child_lookups, 0,
        "child observations must short-circuit before reading prior state"
    );

    let mut turn_start_lookups = 0usize;
    let turn_start = AgentLifecycleObservation::new(
        Some("sess-1".into()),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    assert!(
        turn_start
            .resolved_keyed_ask(
                claude,
                &resolved_payload,
                &empty_env,
                |_| -> Option<&AgentState> {
                    turn_start_lookups += 1;
                    Some(&waiting)
                }
            )
            .is_none()
    );
    assert_eq!(
        turn_start_lookups, 0,
        "non-triggering signals must short-circuit before reading prior state"
    );
}

#[test]
fn shared_transcript_ask_and_answer_entry_decisions_cover_blocking_queued_and_native() {
    use crate::agents::{
        AgentHookClass, AskKind, ClassifiedHook, HookOutput, LifecycleSignal, NativeAnswerContext,
        ToolEffect,
    };
    use crate::disk::paths::StatePaths;
    use crate::ids::{AgentKind, AgentSessionId, AskId, WorkspaceId};
    use crate::transcript::{AskAnswer, AskOption, AskQuestion, TranscriptEntry, TranscriptKind};

    let now: jiff::Timestamp = "2016-04-12T10:00:00Z".parse().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let paths = StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let session = AgentSessionId::from("sess-transcript-shared");
    let ask_id = AskId::parse("ask_0123456789abcdef").unwrap();

    let mut blocking_obs = AgentLifecycleObservation::new(
        Some(session.clone()),
        LifecycleSignal::AwaitingInput {
            ask_id: Some(ask_id.clone()),
            kind: AskKind::Question,
            detail: Some("Deploy?".to_owned()),
            extra_questions: 0,
            native_key: Some("toolu_1".to_owned()),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    let questions = vec![AskQuestion {
        question: "Deploy?".to_owned(),
        options: vec![AskOption {
            label: "Yes".to_owned(),
            description: Some("Roll out now".to_owned()),
            caution: None,
        }],
        multi_select: true,
        has_option_previews: false,
    }];
    let make_entry = |entry_kind, text| {
        TranscriptEntry::new(now, kind.clone(), session.clone(), entry_kind, text)
    };
    let entry = blocking_obs
        .blocking_ask_transcript_entry(Some("  Preceding summary.  "), &questions, make_entry)
        .expect("blocking ask entry");
    assert_eq!(entry.entry, TranscriptKind::Ask);
    assert_eq!(entry.text, "Preceding summary.");
    assert_eq!(entry.id.as_ref(), Some(&ask_id));
    assert_eq!(entry.questions, questions);
    crate::transcript::append(&paths, &entry).unwrap();

    blocking_obs.parent_agent_id = Some("parent-1".into());
    assert!(
        blocking_obs
            .blocking_ask_transcript_entry(Some("Context"), &questions, make_entry)
            .is_none(),
        "child blocking asks write no transcript Ask entry"
    );

    let mut decoded = HookOutput::new(ClassifiedHook {
        event_name: "PostToolUse".to_owned(),
        class: AgentHookClass::Lifecycle,
        ask_kind: None,
    });
    decoded.attach_lifecycle(AgentLifecycleObservation::new(
        Some(session.clone()),
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: Some("AskUserQuestion".to_owned()),
            native_key: Some("toolu_1".to_owned()),
            turn_id: None,
        },
    ));
    decoded.set_native_answers(Some(vec![AskAnswer {
        question: Some("Deploy?".to_owned()),
        chosen: vec!["Yes".to_owned()],
        note: None,
    }]));
    let answer = decoded
        .native_answer_entry(
            &paths,
            NativeAnswerContext {
                kind: kind.clone(),
                at: now + jiff::SignedDuration::from_secs(5),
                state: None,
                waiting_cleared: false,
                cleared_ask_id: None,
                require_ask_id: false,
            },
            |_| false,
        )
        .expect("native answer entry");
    assert_eq!(answer.entry, TranscriptKind::Answer);
    assert_eq!(answer.id.as_ref(), Some(&ask_id));
    assert_eq!(answer.from.as_deref(), Some(crate::transcript::HUMAN_FROM));
    assert_eq!(answer.text, "Yes");
    assert_eq!(answer.answers.len(), 1);

    let queued_id = AskId::parse("ask_fedcba9876543210").unwrap();
    let mut queue_obs = AgentLifecycleObservation::new(
        Some(session.clone()),
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: Some("request_user_input_async".to_owned()),
            native_key: None,
            turn_id: None,
        },
    );
    queue_obs.ask_queue = Some(crate::agents::AskQueueEdit {
        queued: vec![crate::agents::QueuedQuestion {
            native_key: "q1".to_owned(),
            detail: "Format?".to_owned(),
            ask_id: Some(queued_id.clone()),
            question: AskQuestion {
                question: "Format?".to_owned(),
                options: Vec::new(),
                multi_select: false,
                has_option_previews: false,
            },
        }],
        answered: vec![crate::agents::AnsweredQuestion {
            native_key: "q1".to_owned(),
            ask_id: Some(queued_id.clone()),
            answer: "JSON".to_owned(),
        }],
        clear_all: false,
    });
    let (asks, answers) = queue_obs.ask_queue_transcript_entries(true, make_entry, |_| false);
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].id.as_ref(), Some(&queued_id));
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].id.as_ref(), Some(&queued_id));
    assert_eq!(answers[0].text, "JSON");
    let (replay_asks, _) = queue_obs.ask_queue_transcript_entries(false, make_entry, |_| false);
    assert!(replay_asks.is_empty());
}

#[test]
fn a_native_answer_reads_the_transcript_only_without_other_proof_and_reports_a_failed_read() {
    use crate::agents::{
        AgentHookClass, ClassifiedHook, HookOutput, HookRouting, NativeAnswerContext,
    };
    use crate::transcript::AskAnswer;

    let dir = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::for_project_root_under(dir.path(), dir.path()).unwrap();
    let at: jiff::Timestamp = "2026-06-01T12:00:00Z".parse().unwrap();
    std::fs::create_dir_all(paths.transcript_dir.join("2026-06-01.jsonl")).unwrap();
    let mut decoded = HookOutput::new(ClassifiedHook {
        event_name: "PostToolUse".to_owned(),
        class: AgentHookClass::Lifecycle,
        ask_kind: None,
    });
    decoded.set_routing(HookRouting::session(Some("session".into())));
    decoded.set_native_answers(Some(vec![AskAnswer {
        question: Some("Deploy?".to_owned()),
        chosen: vec!["Yes".to_owned()],
        note: None,
    }]));
    for waiting_cleared in [true, false] {
        let log = dir.path().join("warnings.log");
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_writer(std::sync::Mutex::new(std::fs::File::create(&log).unwrap()))
            .finish();
        let entry = tracing::subscriber::with_default(subscriber, || {
            decoded.native_answer_entry(
                &paths,
                NativeAnswerContext {
                    kind: crate::ids::AgentKind::new_unchecked("claude"),
                    at,
                    state: None,
                    waiting_cleared,
                    cleared_ask_id: None,
                    require_ask_id: false,
                },
                |_| false,
            )
        });
        assert_eq!(entry.is_some(), waiting_cleared);
        assert_eq!(
            std::fs::read_to_string(&log).unwrap().contains("open ask"),
            !waiting_cleared
        );
    }
}

#[test]
fn correlate_subagent_reuses_native_parent_and_respects_launched_and_pane_root_rules() {
    use std::collections::BTreeMap;

    use crate::agents::{AgentState, AgentStatus, LifecycleSignal, definition_by_kind};
    use crate::ids::{AgentSessionId, MuxName, PaneId};
    use crate::pane::PaneRef;

    let grok = definition_by_kind("grok").expect("grok adapter");
    let antigravity = definition_by_kind("antigravity").expect("antigravity adapter");
    let pane_id = PaneId::from_parts(MuxName::Tmux, "%1");
    let dir = tempfile::TempDir::new().unwrap();
    let workspace = dir.path().canonicalize().unwrap();
    let workspace_str = workspace.to_string_lossy().into_owned();

    let mut prior_child = AgentState::stub("grok", "child-1", AgentStatus::Running);
    prior_child.parent_agent_id = Some(AgentSessionId::from("parent-1"));
    let mut child_stop = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child-1")),
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let unreachable_env = || -> BTreeMap<String, String> {
        panic!("login_env must not be read when early correlation guards reject")
    };
    child_stop.correlate_subagent(grok, [&prior_child], &workspace, false, unreachable_env);
    assert_eq!(child_stop.parent_agent_id.as_deref(), Some("parent-1"));
    assert_eq!(
        child_stop.signal,
        LifecycleSignal::SubagentStopped { errored: true }
    );

    let mut child_parked = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child-1")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: None,
        },
    );
    child_parked.correlate_subagent(grok, [&prior_child], &workspace, false, unreachable_env);
    assert_eq!(child_parked.parent_agent_id.as_deref(), Some("parent-1"));
    assert!(matches!(
        child_parked.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            ..
        }
    ));

    let mut launched_child = AgentState::stub("grok", "launched-1", AgentStatus::Running);
    launched_child.parent_agent_id = Some(AgentSessionId::from("parent-1"));
    launched_child.launch_depth = Some(1);
    let mut launched_turn = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("launched-1")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    launched_turn.correlate_subagent(grok, [&launched_child], &workspace, false, unreachable_env);
    assert_eq!(launched_turn.parent_agent_id, None);
    assert_eq!(
        launched_turn.signal,
        LifecycleSignal::TurnStarted { turn_id: None }
    );

    let mut no_candidates = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("solo-root")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    no_candidates.pane_id = Some(pane_id.clone());
    no_candidates.worktree_path = Some(workspace_str.clone());
    no_candidates.correlate_subagent(antigravity, [], &workspace, true, unreachable_env);
    assert_eq!(no_candidates.parent_agent_id, None);

    let mut root = AgentState::stub("antigravity", "root-1", AgentStatus::Running);
    root.pane = Some(PaneRef::from_id(pane_id.clone()));
    root.worktree_path = Some(workspace_str.clone());
    let mut opener = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("native-child-1")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    opener.pane_id = Some(pane_id.clone());
    opener.worktree_path = Some(workspace_str);
    opener.correlate_subagent(antigravity, [&root], &workspace, true, BTreeMap::new);
    assert_eq!(opener.parent_agent_id.as_deref(), Some("root-1"));
    assert_eq!(opener.signal, LifecycleSignal::SubagentStarted);

    let mut missing_ws_opener = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("native-child-2")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    missing_ws_opener.pane_id = Some(pane_id);
    missing_ws_opener.worktree_path = Some("/nonexistent/sample/workspace".to_owned());
    missing_ws_opener.correlate_subagent(antigravity, [&root], &workspace, true, BTreeMap::new);
    assert_eq!(missing_ws_opener.parent_agent_id, None);
    assert_eq!(
        missing_ws_opener.signal,
        LifecycleSignal::TurnStarted { turn_id: None }
    );
}

#[test]
fn spawned_subagents_queries_only_root_tool_used_or_turn_ended() {
    use std::collections::BTreeMap;

    use crate::agents::{LifecycleSignal, ToolEffect, definition_by_kind};
    use crate::ids::AgentSessionId;

    let claude = definition_by_kind("claude").expect("claude adapter");
    let dir = tempfile::TempDir::new().unwrap();
    let parent_transcript = dir.path().join("parent.jsonl");
    std::fs::write(&parent_transcript, "").unwrap();
    let subagents_dir = dir.path().join("parent").join("subagents");
    std::fs::create_dir_all(&subagents_dir).unwrap();
    let child_file = subagents_dir.join("agent-child-1.jsonl");
    std::fs::write(
        &child_file,
        format!(
            "{}\n",
            serde_json::json!({
                "type": "user",
                "isSidechain": true,
                "agentId": "child-1",
                "timestamp": "2026-07-20T12:01:00Z",
                "message": {"content": "[Request interrupted by user for tool use]"}
            })
        ),
    )
    .unwrap();

    let mut tool_used = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: Some("Read".to_owned()),
            native_key: None,
            turn_id: None,
        },
    );
    tool_used.transcript_path = Some(parent_transcript.to_string_lossy().into_owned());
    let found = tool_used.spawned_subagents(claude, None, BTreeMap::new);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].child_agent_id.as_str(), "child-1");
    assert!(found[0].finished);

    let mut turn_ended = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    turn_ended.transcript_path = Some(parent_transcript.to_string_lossy().into_owned());
    assert_eq!(
        turn_ended
            .spawned_subagents(claude, None, BTreeMap::new)
            .len(),
        1
    );

    let unreachable_env = || -> BTreeMap<String, String> {
        panic!("login_env must not be read when spawned_subagents guards reject")
    };
    let mut child_tool = tool_used.clone();
    child_tool.parent_agent_id = Some(AgentSessionId::from("root"));
    assert!(
        child_tool
            .spawned_subagents(claude, None, unreachable_env)
            .is_empty()
    );

    let mut turn_started = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    turn_started.transcript_path = Some(parent_transcript.to_string_lossy().into_owned());
    assert!(
        turn_started
            .spawned_subagents(claude, None, unreachable_env)
            .is_empty()
    );

    let mut idless = tool_used;
    idless.agent_id = None;
    assert!(
        idless
            .spawned_subagents(claude, None, unreachable_env)
            .is_empty()
    );
}

#[test]
fn launch_params_ignores_legacy_account_amendment_field() {
    use super::LaunchParams;

    #[derive(serde::Deserialize)]
    struct FlattenedPayload {
        agent_id: String,
        #[serde(flatten)]
        launch: LaunchParams,
    }

    for payload in [
        json!({ "login": "work", "account_amendment": { "from": "default" } }),
        json!({ "login": "work", "account_amendment": {} }),
    ] {
        let decoded: LaunchParams = serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(
            decoded.login.as_ref().map(crate::ids::LoginName::as_str),
            Some("work")
        );
        let mut flattened = payload;
        flattened
            .as_object_mut()
            .unwrap()
            .insert("agent_id".to_owned(), json!("launch_1"));
        let decoded: FlattenedPayload = serde_json::from_value(flattened).unwrap();
        assert_eq!(decoded.agent_id, "launch_1");
        assert_eq!(
            decoded
                .launch
                .login
                .as_ref()
                .map(crate::ids::LoginName::as_str),
            Some("work")
        );
    }
}

#[test]
fn usage_input_context_tokens_uses_checked_sum_and_r1() {
    let overflow = AgentUsageSummary {
        fresh_input_tokens: Some(u64::MAX),
        cache_read_input_tokens: Some(1),
        ..AgentUsageSummary::default()
    };
    assert_eq!(overflow.reading().and_then(ContextReading::call), None);

    let output_only = AgentUsageSummary {
        output_tokens: Some(500),
        ..AgentUsageSummary::default()
    };
    assert_eq!(output_only.reading().and_then(ContextReading::call), None);

    let cache_only = AgentUsageSummary {
        cache_read_input_tokens: Some(42_000),
        ..AgentUsageSummary::default()
    };
    assert_eq!(
        cache_only
            .reading()
            .and_then(ContextReading::call)
            .map(CallSplit::input_tokens),
        Some(42_000)
    );
}

#[test]
fn usage_merge_replaces_reading_whole_and_preserves_orthogonal_fields() {
    let prior = AgentUsageSummary {
        context_pct: Some(91),
        context_window: Some(200_000),
        context_capacity: Some(256_000),
        total_tokens: Some(80_000),
        run_total_tokens: Some(120_000),
        cache_read_input_tokens: Some(60_000),
        cache_write_input_tokens: Some(5_000),
        fresh_input_tokens: Some(15_000),
        output_tokens: Some(2_000),
        ..AgentUsageSummary::default()
    };
    let incoming = AgentUsageSummary {
        fresh_input_tokens: Some(35_000),
        ..AgentUsageSummary::default()
    };
    let merged = incoming.merge(Some(&prior), Some(1_000_000));
    assert_eq!(merged.context_window, Some(200_000));
    assert_eq!(merged.context_capacity, Some(256_000));
    assert_eq!(merged.run_total_tokens, Some(120_000));
    assert_eq!(merged.fresh_input_tokens, Some(35_000));
    assert_eq!(merged.cache_read_input_tokens, None);
    assert_eq!(merged.cache_write_input_tokens, None);
    assert_eq!(merged.output_tokens, None);
    assert_eq!(merged.total_tokens, None);
    assert_eq!(
        merged.reading().and_then(ContextReading::occupancy_tokens),
        Some(35_000)
    );
    assert_eq!(merged.context_pct, Some(17));

    let output_only = AgentUsageSummary {
        output_tokens: Some(999),
        ..AgentUsageSummary::default()
    };
    let preserved = output_only.merge(Some(&prior), None);
    assert_eq!(preserved.fresh_input_tokens, Some(15_000));
    assert_eq!(preserved.cache_read_input_tokens, Some(60_000));
    assert_eq!(preserved.cache_write_input_tokens, Some(5_000));
    assert_eq!(preserved.output_tokens, Some(2_000));
    assert_eq!(preserved.total_tokens, Some(80_000));
}

#[test]
fn usage_summary_reading_keys_decode_both_ways_standalone_and_flattened() {
    use crate::agents::context::reading::{
        CallSplit, ContextReading, Occupancy, OccupancyMeasure, ReadingShapeMarker,
    };

    #[derive(serde::Deserialize)]
    struct LegacyUsageSummary {
        #[serde(default)]
        context_pct: Option<u8>,
        #[serde(default)]
        context_window: Option<u64>,
        #[serde(default)]
        context_capacity: Option<u64>,
        #[serde(default)]
        total_tokens: Option<u64>,
        #[serde(default)]
        run_total_tokens: Option<u64>,
        #[serde(default)]
        cache_read_input_tokens: Option<u64>,
        #[serde(default)]
        cache_write_input_tokens: Option<u64>,
        #[serde(default)]
        fresh_input_tokens: Option<u64>,
        #[serde(default)]
        output_tokens: Option<u64>,
    }

    let t = jiff::Timestamp::UNIX_EPOCH;
    let call = CallSplit::new(Some(1_500), Some(500), Some(8_000), Some(250)).unwrap();
    let mut marked = AgentUsageSummary::from_reading(ContextReading::provider_and_call(
        Occupancy::percent(42.5).unwrap(),
        call,
        t,
    ));
    marked.context_window = Some(200_000);
    marked.context_capacity = Some(400_000);
    marked.run_total_tokens = Some(90_000);
    let wire = serde_json::to_value(&marked).unwrap();
    assert_eq!(wire["reading_shape"], "provider_and_call");
    assert_eq!(wire["context_pct_exact"], 42.5);
    assert_eq!(wire["context_pct"], 43);
    assert!(wire.get("reading_is_estimate").is_none());

    let decoded: AgentUsageSummary = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(decoded, marked);
    assert_eq!(
        decoded.reading(),
        Some(ContextReading::provider_and_call(
            Occupancy::percent(42.5).unwrap(),
            call,
            t,
        ))
    );

    let legacy: LegacyUsageSummary = serde_json::from_value(wire).unwrap();
    assert_eq!(legacy.context_pct, Some(43));
    assert_eq!(legacy.context_window, Some(200_000));
    assert_eq!(legacy.context_capacity, Some(400_000));
    assert_eq!(legacy.run_total_tokens, Some(90_000));
    assert_eq!(legacy.fresh_input_tokens, Some(1_500));
    assert_eq!(legacy.cache_read_input_tokens, Some(8_000));
    assert_eq!(legacy.cache_write_input_tokens, Some(500));
    assert_eq!(legacy.output_tokens, Some(250));
    assert_eq!(legacy.total_tokens, None);

    let estimate = AgentUsageSummary::from_reading(ContextReading::post_compaction_estimate(
        Occupancy::tokens(19_359),
        t,
    ));
    let est_wire = serde_json::to_value(&estimate).unwrap();
    assert_eq!(est_wire["reading_shape"], "occupancy_provider_figure");
    assert_eq!(est_wire["reading_is_estimate"], true);
    assert_eq!(est_wire["total_tokens"], 19_359);
    let est_decoded: AgentUsageSummary = serde_json::from_value(est_wire.clone()).unwrap();
    assert_eq!(est_decoded, estimate);
    assert!(est_decoded.reading().unwrap().is_estimate());
    let est_legacy: LegacyUsageSummary = serde_json::from_value(est_wire).unwrap();
    assert_eq!(est_legacy.total_tokens, Some(19_359));

    let old_record: AgentUsageSummary = serde_json::from_value(serde_json::json!({
        "context_pct": 12,
        "context_window": 200_000,
        "total_tokens": 25_000,
        "fresh_input_tokens": 24_000,
        "output_tokens": 1_000,
    }))
    .unwrap();
    assert_eq!(old_record.reading_shape, None);
    assert_eq!(old_record.context_pct_exact, None);
    assert!(!old_record.reading_is_estimate);
    assert_eq!(
        old_record.reading(),
        Some(ContextReading::from_call(
            CallSplit::new(Some(24_000), None, None, Some(1_000)).unwrap(),
            t,
        ))
    );

    let mut obs = AgentLifecycleObservation::new(
        Some(crate::ids::AgentSessionId::from("sess-1")),
        crate::agents::lifecycle::LifecycleSignal::TurnStarted { turn_id: None },
    );
    obs.usage = AgentUsageSummary::from_reading(ContextReading::occupancy_only(
        Occupancy::tokens(14_000),
        OccupancyMeasure::CallInput,
        t,
    ));
    let obs_wire = serde_json::to_value(&obs).unwrap();
    assert_eq!(obs_wire["reading_shape"], "occupancy_call_input");
    assert_eq!(obs_wire["total_tokens"], 14_000);
    let obs_decoded: AgentLifecycleObservation = serde_json::from_value(obs_wire).unwrap();
    assert_eq!(
        obs_decoded.usage.reading_shape,
        Some(ReadingShapeMarker::OccupancyCallInput)
    );
    assert_eq!(obs_decoded.usage.reading(), obs.usage.reading());
}

#[test]
fn marked_call_rejects_zero_input_call_beside_legacy_total() {
    use crate::agents::context::reading::ReadingShapeMarker;

    let usage: AgentUsageSummary = serde_json::from_value(serde_json::json!({
        "reading_shape": "call",
        "total_tokens": 19_359,
        "fresh_input_tokens": 0,
        "cache_write_input_tokens": 0,
        "cache_read_input_tokens": 0,
        "output_tokens": 42,
    }))
    .unwrap();
    assert_eq!(usage.reading_shape, Some(ReadingShapeMarker::Call));
    assert_eq!(usage.total_tokens, Some(19_359));
    assert_eq!(usage.reading(), None);
}

#[test]
fn companion_percent_round_trips_additively_on_durable_rail() {
    use crate::agents::context::reading::{
        ContextReading, Occupancy, OccupancyMeasure, ReadingShapeMarker,
    };

    #[derive(serde::Deserialize)]
    struct LegacyUsageSummary {
        #[serde(default)]
        context_pct: Option<u8>,
        #[serde(default)]
        context_window: Option<u64>,
        #[serde(default)]
        total_tokens: Option<u64>,
    }

    let t = jiff::Timestamp::UNIX_EPOCH;
    let reading = ContextReading::occupancy_only(
        Occupancy::tokens(70_000),
        OccupancyMeasure::ProviderFigure,
        t,
    )
    .with_companion_percent(70.5);
    let marked = AgentUsageSummary::from_reading(reading);
    let wire = serde_json::to_value(&marked).unwrap();
    assert_eq!(wire["reading_shape"], "occupancy_provider_figure");
    assert_eq!(wire["total_tokens"], 70_000);
    assert_eq!(wire["context_pct"], 71);
    assert_eq!(wire["context_pct_exact"], 70.5);
    assert!(wire.get("context_window").is_none());

    let legacy: LegacyUsageSummary = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(legacy.total_tokens, Some(70_000));
    assert_eq!(legacy.context_pct, Some(71));
    assert_eq!(legacy.context_window, None);

    let decoded: AgentUsageSummary = serde_json::from_value(wire).unwrap();
    assert_eq!(decoded, marked);
    assert_eq!(decoded.reading(), Some(reading));

    let trunk_windowless: AgentUsageSummary = serde_json::from_value(serde_json::json!({
        "total_tokens": 70_000,
        "context_pct": 70,
    }))
    .unwrap();
    assert_eq!(trunk_windowless.reading_shape, None);
    let trunk_reading = trunk_windowless.reading().unwrap();
    assert_eq!(trunk_reading.occupancy_tokens(), Some(70_000));
    assert_eq!(trunk_reading.companion_percent(), Some(70.0));

    let trunk_windowed: AgentUsageSummary = serde_json::from_value(serde_json::json!({
        "total_tokens": 70_000,
        "context_pct": 70,
        "context_window": 200_000,
    }))
    .unwrap();
    assert_eq!(trunk_windowed.reading().unwrap().companion_percent(), None);

    let plain_tokens = AgentUsageSummary::from_reading(ContextReading::occupancy_only(
        Occupancy::tokens(70_000),
        OccupancyMeasure::ProviderFigure,
        t,
    ));
    let merged = plain_tokens.merge(None, Some(200_000));
    assert_eq!(
        merged.reading_shape,
        Some(ReadingShapeMarker::OccupancyProviderFigure)
    );
    assert_eq!(merged.context_pct, Some(35));
    assert_eq!(merged.context_pct_exact, None);
    assert_eq!(merged.reading().unwrap().companion_percent(), None);
}

#[test]
fn reading_cleared_round_trips_and_drops_prior_reading_while_keeping_separate_facts() {
    use crate::agents::context::reading::{CallSplit, ContextReading};

    let t = jiff::Timestamp::UNIX_EPOCH;
    let cleared = AgentUsageSummary::cleared();
    let wire = serde_json::to_value(&cleared).unwrap();
    assert_eq!(wire["reading_cleared"], true);
    let decoded: AgentUsageSummary = serde_json::from_value(wire).unwrap();
    assert!(decoded.is_reading_cleared());
    assert_eq!(decoded.reading(), None);

    let default_wire = serde_json::to_value(AgentUsageSummary::default()).unwrap();
    assert!(default_wire.get("reading_cleared").is_none());

    let mut prior = AgentUsageSummary::from_reading(ContextReading::from_call(
        CallSplit::new(Some(4_000), Some(1_000), Some(20_000), Some(300)).unwrap(),
        t,
    ));
    prior.context_window = Some(200_000);
    prior.context_capacity = Some(256_000);
    prior.run_total_tokens = Some(99_000);
    prior.context_pct = Some(13);

    let merged = cleared.merge(Some(&prior), Some(200_000));
    assert_eq!(merged.reading(), None);
    assert_eq!(merged.context_pct, None);
    assert_eq!(merged.context_pct_exact, None);
    assert_eq!(merged.total_tokens, None);
    assert_eq!(merged.fresh_input_tokens, None);
    assert_eq!(merged.cache_read_input_tokens, None);
    assert_eq!(merged.cache_write_input_tokens, None);
    assert_eq!(merged.output_tokens, None);
    assert_eq!(merged.reading_shape, None);
    assert!(!merged.is_reading_cleared());
    assert_eq!(merged.context_window, Some(200_000));
    assert_eq!(merged.context_capacity, Some(256_000));
    assert_eq!(merged.run_total_tokens, Some(99_000));
}

#[test]
fn marked_call_mirrors_legacy_total_tokens_for_older_binaries() {
    use crate::agents::context::reading::{CallSplit, ContextReading};

    #[derive(serde::Deserialize)]
    struct PreM1UsageSummary {
        #[serde(default)]
        total_tokens: Option<u64>,
        #[serde(default)]
        fresh_input_tokens: Option<u64>,
        #[serde(default)]
        cache_write_input_tokens: Option<u64>,
        #[serde(default)]
        cache_read_input_tokens: Option<u64>,
        #[serde(default)]
        output_tokens: Option<u64>,
    }

    let t = jiff::Timestamp::UNIX_EPOCH;
    let full_call = CallSplit::new(Some(400), Some(100), Some(50), Some(105)).unwrap();
    let full_reading = ContextReading::from_call(full_call, t);
    let full_usage =
        AgentUsageSummary::from_reading(full_reading).with_context_window(Some(200_000));
    let full_wire = serde_json::to_value(&full_usage).unwrap();
    assert_eq!(full_wire["reading_shape"], "call");
    assert_eq!(full_wire["total_tokens"], 550);
    let legacy_full: PreM1UsageSummary = serde_json::from_value(full_wire.clone()).unwrap();
    assert_eq!(legacy_full.total_tokens, Some(550));
    assert_eq!(legacy_full.fresh_input_tokens, Some(400));
    assert_eq!(legacy_full.cache_write_input_tokens, Some(100));
    assert_eq!(legacy_full.cache_read_input_tokens, Some(50));
    assert_eq!(legacy_full.output_tokens, Some(105));
    let decoded_full: AgentUsageSummary = serde_json::from_value(full_wire).unwrap();
    assert_eq!(decoded_full.reading(), Some(full_reading));

    let cache_only_call = CallSplit::new(None, None, Some(500), Some(20)).unwrap();
    let cache_only_reading = ContextReading::from_call(cache_only_call, t);
    let cache_only_usage = AgentUsageSummary::from_reading(cache_only_reading);
    let cache_only_wire = serde_json::to_value(&cache_only_usage).unwrap();
    assert_eq!(cache_only_wire["reading_shape"], "call");
    assert_eq!(cache_only_wire["total_tokens"], 500);
    let legacy_cache_only: PreM1UsageSummary =
        serde_json::from_value(cache_only_wire.clone()).unwrap();
    assert_eq!(legacy_cache_only.total_tokens, Some(500));
    let decoded_cache_only: AgentUsageSummary = serde_json::from_value(cache_only_wire).unwrap();
    assert_eq!(decoded_cache_only.reading(), Some(cache_only_reading));
}

#[test]
fn launch_record_fast_distinguishes_forced_off_from_omitted_on_wire() {
    let forced_on = LaunchRecord {
        fast: Some(true),
        ..Default::default()
    };
    let on_wire = serde_json::to_value(&forced_on).unwrap();
    assert_eq!(on_wire["fast"], true);
    assert_eq!(
        serde_json::from_value::<LaunchRecord>(on_wire).unwrap(),
        forced_on
    );

    let forced_off = LaunchRecord {
        fast: Some(false),
        ..Default::default()
    };
    let off_wire = serde_json::to_value(&forced_off).unwrap();
    assert_eq!(off_wire["fast"], false);
    assert_eq!(
        serde_json::from_value::<LaunchRecord>(off_wire).unwrap(),
        forced_off
    );

    let auto = LaunchRecord::default();
    let auto_wire = serde_json::to_value(&auto).unwrap();
    assert!(auto_wire.get("fast").is_none());
    assert_eq!(
        serde_json::from_value::<LaunchRecord>(auto_wire).unwrap(),
        auto
    );
}
