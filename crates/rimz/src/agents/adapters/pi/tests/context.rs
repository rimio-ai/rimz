use super::*;

use crate::agents::AgentHookClass;

#[test]
fn cache_write_envelopes_are_tolerant_and_absence_keeps_the_observation() {
    use crate::agents::context::CacheWriteRetention::{FiveMinutes, OneHour, Unsplit};
    let actual: Vec<_> = ["5m", "1h", "unsplit"]
        .map(|value| {
            normalized_context(json!({"last_cache_write": value}))
                .and_then(|context| context.last_cache_write)
        })
        .into_iter()
        .collect();
    let unknown = normalized_context(json!({"model": "kept", "last_cache_write": "30m"})).unwrap();
    assert_eq!(
        (actual, unknown.model_id, unknown.last_cache_write),
        (
            vec![Some(FiveMinutes), Some(OneHour), Some(Unsplit)],
            Some("kept".to_owned()),
            None,
        )
    );
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "pi",
        "sess-1",
        AgentContext {
            last_cache_write: Some(OneHour),
            ..AgentContext::default()
        },
    );
    record.merge_observed(
        "pi",
        normalized_context(json!({"model": "new"})).unwrap(),
        Timestamp::now(),
    );
    assert_eq!(record.context.last_cache_write, Some(OneHour));
}

fn normalized_context(mut payload: Value) -> Option<AgentContext> {
    payload["session_id"] = json!("sess-1");
    let mut context = PiAdapter.observe_context("pi", &payload)?.context;
    let frozen = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    context.observed_at = frozen;
    if let Some(tokens) = context.tokens.as_mut() {
        tokens.set_reading_observed_at(frozen);
    }
    Some(context)
}

#[test]
fn observed_context_keeps_fast_readings_distinct_from_older_envelopes() {
    let actual: Vec<_> = [Some(true), Some(false), None]
        .into_iter()
        .map(|fast| {
            let mut payload = json!({"model": "gpt-5.6-sol"});
            if let Some(fast) = fast {
                payload["fast"] = json!(fast);
            }
            normalized_context(payload).unwrap().fast
        })
        .collect();
    assert_eq!(actual, [Some(true), Some(false), None]);
}

#[test]
fn observed_context_projects_the_extension_envelope() {
    let context = normalized_context(json!({
        "model": "gpt-5.5",
        "provider": "openai-codex",
        "session_name": "Parser cleanup",
        "effort": "high",
        "context_pct": 42,
        "context_window": 272_000,
        "total_tokens": 114_000,
        "total_cost_usd": 0.125,
        "input_tokens": 10,
        "cache_write_input_tokens": 4,
        "cache_read_input_tokens": 30,
        "output_tokens": 2,
        "rate_limits": [
            {
                "used_percentage": 72,
                "resets_at": 1_700_018_000i64,
                "duration_mins": 300,
                "observed_at": 1_700_000_000i64
            },
            {
                "used_percentage": 35,
                "resets_at": 1_700_604_800i64,
                "duration_mins": 10_080,
                "observed_at": 1_700_000_000i64
            }
        ]
    }))
    .expect("rich context");
    insta::assert_json_snapshot!(context, @r###"
        {
          "source": "pi",
          "session_name": "Parser cleanup",
          "model_id": "gpt-5.5",
          "sub_provider": "openai-codex",
          "effort": "high",
          "cost": {
            "total_cost_usd": 0.125
          },
          "tokens": {
            "context_window_size": 272000,
            "current_usage": {
              "input_tokens": 10,
              "output_tokens": 2,
              "cache_creation_input_tokens": 4,
              "cache_read_input_tokens": 30
            },
            "reading_shape": "call",
            "reading_observed_at": "2023-11-14T22:13:20Z"
          },
          "rate_limits": {
            "windows": [
              {
                "used_percentage": 72,
                "resets_at": "2023-11-15T03:13:20Z",
                "duration_mins": 300,
                "observed_at": "2023-11-14T22:13:20Z"
              },
              {
                "used_percentage": 35,
                "resets_at": "2023-11-21T22:13:20Z",
                "duration_mins": 10080,
                "observed_at": "2023-11-14T22:13:20Z"
              }
            ]
          },
          "observed_at": "2023-11-14T22:13:20Z"
        }
        "###);
}

#[test]
fn provider_only_payload_is_a_context_observation() {
    let payload = json!({"session_id": "sess-1", "provider": "anthropic"});
    let decoded = decode("model_select", &payload);
    let context = decoded.observed_context().expect("provider-only context");
    assert_eq!(context.context.sub_provider.as_deref(), Some("anthropic"));
    assert_eq!(signal("model_select", &payload), None);
    assert_eq!(
        normalized_context(payload).unwrap().sub_provider.as_deref(),
        Some("anthropic"),
    );
}

#[test]
fn observed_context_omits_absent_and_zero_sections() {
    let without_cost = normalized_context(json!({
        "context_pct": 7,
        "context_window": 128_000,
        "input_tokens": 9
    }))
    .expect("context without cost");
    assert!(without_cost.cost.is_none());
    assert_eq!(
        without_cost
            .tokens
            .as_ref()
            .unwrap()
            .reading()
            .and_then(|reading| reading.occupancy_tokens()),
        Some(9)
    );
    assert_eq!(
        without_cost.tokens.as_ref().unwrap().reading_percent(),
        None
    );

    let without_rate_limits = normalized_context(json!({
        "context_pct": 12,
        "context_window": 128_000,
        "input_tokens": 6,
        "output_tokens": 1
    }))
    .expect("context without windows");
    assert!(without_rate_limits.rate_limits.is_none());
    assert_eq!(
        without_rate_limits
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.reading())
            .and_then(|reading| reading.call())
            .map(|call| call.fresh_input()),
        Some(6)
    );

    let zero_split = normalized_context(json!({
        "context_pct": 0,
        "context_window": 128_000,
        "input_tokens": 0,
        "cache_write_input_tokens": 0,
        "cache_read_input_tokens": 0,
        "output_tokens": 0
    }))
    .expect("zero split still carries the window");
    assert_eq!(
        zero_split.tokens.as_ref().unwrap().reading(),
        None,
        "all-zero token split drops the per-call breakdown"
    );

    assert!(
        PiAdapter
            .observe_context("pi", &json!({ "context_window": "not a number" }))
            .is_none(),
        "malformed context payloads degrade to no enrichment"
    );
}

#[test]
fn rate_limit_windows_tolerate_wire_and_sibling_drift() {
    let context = normalized_context(json!({
        "model": "gpt-5",
        "rateLimits": [
            {
                "usedPercent": "101.4",
                "resetsAt": "2023-11-15T03:13:20Z",
                "durationMins": 300,
                "observedAt": "1700000000"
            },
            {
                "used_percentage": -2.0,
                "resets_at": "1700018000"
            },
            { "used_percentage": "NaN", "duration_mins": "bad" },
            { "observed_at": 1700000000 },
            "invalid"
        ]
    }))
    .unwrap();
    let windows = context.rate_limits.unwrap().windows;
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0].used_percentage, Some(100));
    assert_eq!(windows[0].duration_mins, Some(300));
    assert_eq!(
        windows[0].resets_at.unwrap().to_string(),
        "2023-11-15T03:13:20Z"
    );
    assert_eq!(windows[1].used_percentage, Some(0));
    assert_eq!(
        windows[1].resets_at.unwrap().to_string(),
        "2023-11-15T03:13:20Z"
    );

    for rate_limits in [json!([]), json!({"bad": true})] {
        let context = normalized_context(json!({
            "model": "kept",
            "rate_limits": rate_limits
        }))
        .unwrap();
        assert_eq!(context.model_id.as_deref(), Some("kept"));
        assert!(context.rate_limits.is_none());
    }

    let context = normalized_context(json!({
        "total_cost_usd": "malformed sibling",
        "rate_limits": [{"used_percentage": 50}]
    }))
    .unwrap();
    assert_eq!(
        context.rate_limits.unwrap().windows[0].used_percentage,
        Some(50),
        "a malformed sibling field must not discard independently valid windows"
    );
}

#[test]
fn model_select_enriches_without_a_lifecycle_signal() {
    let payload = json!({ "session_id": "s", "model": "gpt-5.5", "effort": "high" });
    assert_eq!(
        decode("model_select", &payload).class(),
        AgentHookClass::Lifecycle
    );
    assert_eq!(signal("model_select", &payload), None);
    assert_eq!(
        PiAdapter
            .observe_context("pi", &payload)
            .unwrap()
            .context
            .model_id
            .as_deref(),
        Some("gpt-5.5")
    );
}

#[test]
fn router_envelope_preserves_selected_model_provider_separately_from_physical_provider() {
    let start = normalized_context(json!({
        "model": "routed-model",
        "model_provider": "router",
        "provider": "router",
    }))
    .expect("router session_start context");
    let mut record =
        crate::agents::context::record::AgentContextRecord::new("pi", "sess-router", start);
    let turn = normalized_context(json!({
        "model": "routed-model",
        "model_provider": "router",
        "provider": "anthropic",
    }))
    .expect("router turn_end context");
    record.merge_observed("pi", turn, Timestamp::now());
    assert_eq!(record.context.sub_provider.as_deref(), Some("anthropic"));
    assert_eq!(record.context.model_provider.as_deref(), Some("router"));

    let mut parent =
        crate::agents::AgentState::stub("pi", "sess-router", crate::agents::AgentStatus::Running);
    parent.attach_context(Some(record.context.clone()));
    assert_eq!(
        PiAdapter.inherit_model(&parent),
        Ok(Some("router/routed-model".to_owned()))
    );

    let unknown_select = normalized_context(json!({
        "model": "gpt-5",
        "provider": "openai-codex",
    }))
    .expect("unknown-provider model_select");
    record.merge_observed("pi", unknown_select, Timestamp::now());
    assert_eq!(record.context.model_id.as_deref(), Some("gpt-5"));
    assert_eq!(record.context.model_provider, None);
}

#[test]
fn pi_readings_use_call_split_ignore_output_inclusive_totals_and_clear_on_compaction() {
    use crate::agents::context::reading::CallSplit;

    let call_payload = json!({
        "session_id": "sess-1",
        "context_window": 272_000,
        "context_pct": 42,
        "total_tokens": 114_000,
        "input_tokens": 100,
        "cache_write_input_tokens": 40,
        "cache_read_input_tokens": 30,
        "output_tokens": 20,
    });
    let expected_call = CallSplit::new(Some(100), Some(40), Some(30), Some(20)).unwrap();
    let sidecar_tokens = PiAdapter
        .observe_context("pi", &call_payload)
        .expect("sidecar observation")
        .context
        .tokens
        .expect("sidecar tokens");
    let sidecar_reading = sidecar_tokens.reading().expect("sidecar call reading");
    assert_eq!(sidecar_reading.call(), Some(expected_call));
    assert_eq!(sidecar_reading.occupancy_tokens(), Some(170));
    assert_eq!(sidecar_reading.occupancy_percent(), None);
    assert_eq!(sidecar_tokens.context_window_size, Some(272_000));

    let lifecycle_out = decode("agent_settled", &call_payload);
    let lifecycle = lifecycle_out.lifecycle().expect("lifecycle observation");
    let durable_reading = lifecycle.usage.reading().expect("durable call reading");
    assert_eq!(durable_reading.call(), Some(expected_call));
    assert_eq!(durable_reading.occupancy_tokens(), Some(170));
    assert_eq!(durable_reading.occupancy_percent(), None);
    assert_eq!(lifecycle.usage.context_window, Some(272_000));

    let estimate_only = json!({
        "session_id": "sess-1",
        "context_window": 200_000,
        "context_pct": 55,
        "total_tokens": 99_000,
    });
    let estimate_sidecar = PiAdapter
        .observe_context("pi", &estimate_only)
        .expect("window-only observation")
        .context
        .tokens
        .expect("window-only tokens");
    assert_eq!(estimate_sidecar.reading(), None);
    assert_eq!(estimate_sidecar.context_window_size, Some(200_000));
    let estimate_out = decode("session_start", &estimate_only);
    let estimate_lifecycle = estimate_out.lifecycle().expect("session_start lifecycle");
    assert_eq!(estimate_lifecycle.usage.reading(), None);
    assert_eq!(estimate_lifecycle.usage.context_window, Some(200_000));

    let compacted = json!({
        "session_id": "sess-1",
        "hook_event_name": "session_compact",
        "context_window": 272_000,
        "compaction_reason": "manual",
    });
    let compacted_decoded = decode("session_compact", &compacted);
    let compacted_tokens = compacted_decoded
        .observed_context()
        .expect("compaction sidecar clear")
        .context
        .tokens
        .as_ref()
        .expect("compaction sidecar tokens");
    assert_eq!(compacted_tokens.reading(), None);
    assert!(compacted_tokens.explicit_clear_at().is_some());
    assert_eq!(compacted_tokens.context_window_size, Some(272_000));
    let compacted_lifecycle = compacted_decoded.lifecycle().expect("compaction lifecycle");
    assert!(compacted_lifecycle.usage.is_reading_cleared());
    assert_eq!(compacted_lifecycle.usage.reading(), None);
    assert_eq!(compacted_lifecycle.usage.context_window, Some(272_000));

    let bare_compacted_decoded = decode("session_compact", &json!({ "session_id": "sess-1" }));
    let bare_compacted_tokens = bare_compacted_decoded
        .observed_context()
        .expect("bare compaction sidecar clear")
        .context
        .tokens
        .as_ref()
        .expect("bare compaction sidecar tokens");
    assert_eq!(bare_compacted_tokens.reading(), None);
    assert!(bare_compacted_tokens.explicit_clear_at().is_some());
    assert_eq!(bare_compacted_tokens.context_window_size, None);
    assert!(
        bare_compacted_decoded
            .lifecycle()
            .expect("bare compaction lifecycle")
            .usage
            .is_reading_cleared()
    );

    assert!(
        decode(
            "tool_execution_end",
            &json!({ "session_id": "sess-1", "tool_name": "bash" }),
        )
        .observed_context()
        .is_none()
    );

    let stopped_out = decode(
        "subagent_stopped",
        &json!({
            "session_id": "parent-1",
            "subagent_id": "child-1",
            "total_tokens": 1234,
        }),
    );
    assert!(stopped_out.observed_context().is_none());
    let stopped_child = stopped_out.lifecycle().expect("subagent_stopped lifecycle");
    assert_eq!(stopped_child.usage.run_total_tokens, None);
    assert_eq!(stopped_child.usage.reading(), None);
}

#[test]
fn malformed_sibling_keeps_session_id_and_both_rate_limit_spellings() {
    for key in ["rate_limits", "rateLimits"] {
        let payload = json!({
            "session_id": "sess-drift",
            "total_cost_usd": "malformed sibling",
            key: [{ "used_percentage": 50, "duration_mins": 300 }]
        });
        let via_observe = PiAdapter
            .observe_context("pi", &payload)
            .unwrap_or_else(|| panic!("observe_context should recover {key}"));
        assert_eq!(via_observe.agent_id.as_str(), "sess-drift", "{key}");
        let windows = via_observe
            .context
            .rate_limits
            .as_ref()
            .expect("recovered windows")
            .windows
            .as_slice();
        assert_eq!(windows.len(), 1, "{key}");
        assert_eq!(windows[0].used_percentage, Some(50), "{key}");
        assert_eq!(windows[0].duration_mins, Some(300), "{key}");

        let decoded = decode("agent_settled", &payload);
        let via_hook = decoded
            .observed_context()
            .unwrap_or_else(|| panic!("decode_hook should recover {key}"));
        assert_eq!(via_hook.agent_id.as_str(), "sess-drift", "{key}");
        let hook_windows = via_hook
            .context
            .rate_limits
            .as_ref()
            .expect("hook recovered windows")
            .windows
            .as_slice();
        assert_eq!(hook_windows.len(), 1, "{key}");
        assert_eq!(hook_windows[0].used_percentage, Some(50), "{key}");
        assert_eq!(hook_windows[0].duration_mins, Some(300), "{key}");
    }
}

#[test]
fn decode_hook_observes_session_name_cache_write_rate_limits_tokens_and_fast_only_payloads() {
    use crate::agents::context::CacheWriteRetention;

    let renamed = decode(
        "session_info_changed",
        &json!({"session_id": "sess-1", "session_name": "Parser cleanup"}),
    );
    assert_eq!(
        renamed
            .observed_context()
            .and_then(|obs| obs.context.session_name.as_deref()),
        Some("Parser cleanup")
    );

    let cache = decode(
        "message_update",
        &json!({"session_id": "sess-1", "last_cache_write": "5m"}),
    );
    assert_eq!(
        cache
            .observed_context()
            .and_then(|obs| obs.context.last_cache_write),
        Some(CacheWriteRetention::FiveMinutes)
    );

    let camel_limits = decode(
        "after_provider_response",
        &json!({
            "session_id": "sess-1",
            "rateLimits": [{"usedPercent": 40, "resetsAt": "2023-11-15T03:13:20Z", "durationMins": 300}]
        }),
    );
    assert_eq!(
        camel_limits
            .observed_context()
            .and_then(|obs| obs.context.rate_limits.as_ref())
            .map(|limits| limits.windows.len()),
        Some(1)
    );

    let tokens_only = decode(
        "message_update",
        &json!({"session_id": "sess-1", "input_tokens": 120}),
    );
    assert!(
        tokens_only
            .observed_context()
            .and_then(|obs| obs.context.tokens.as_ref())
            .is_some()
    );

    for fast in [true, false] {
        let payload = json!({"session_id": "sess-1", "fast": fast});
        assert_eq!(
            PiAdapter
                .observe_context("pi", &payload)
                .and_then(|obs| obs.context.fast),
            Some(fast),
            "observe_context fast={fast}"
        );
        assert_eq!(
            decode("model_select", &payload)
                .observed_context()
                .and_then(|obs| obs.context.fast),
            Some(fast),
            "decode_hook fast={fast}"
        );
    }
}

#[test]
fn session_info_changed_without_session_name_clears_stored_name() {
    let t0 = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    let t1 = jiff::Timestamp::from_second(1_700_000_010).unwrap();
    let t2 = jiff::Timestamp::from_second(1_700_000_020).unwrap();

    for clear_payload in [
        json!({"session_id": "sess-1"}),
        json!({"session_id": "sess-1", "session_name": serde_json::Value::Null}),
        json!({"session_id": "sess-1", "session_name": "   "}),
    ] {
        let mut record = crate::agents::context::record::AgentContextRecord::new(
            "pi",
            "sess-1",
            AgentContext {
                session_name: Some("Old title".to_owned()),
                model_id: Some("gpt-5".to_owned()),
                ..AgentContext::new("pi", t0)
            },
        );
        let cleared = decode("session_info_changed", &clear_payload)
            .take_observed_context()
            .expect("session_info_changed clear must emit a context observation");
        assert_eq!(cleared.context.session_name, None);
        assert!(record.merge_context_observation("pi", cleared, t1));
        assert_eq!(record.context.session_name, None);
        assert_eq!(record.context.model_id.as_deref(), Some("gpt-5"));
    }

    let mut malformed_sibling = crate::agents::context::record::AgentContextRecord::new(
        "pi",
        "sess-1",
        AgentContext {
            session_name: Some("Old title".to_owned()),
            ..AgentContext::new("pi", t0)
        },
    );
    let sibling_obs = decode(
        "session_info_changed",
        &json!({
            "session_id": "sess-1",
            "session_name": "New",
            "total_cost_usd": "bad"
        }),
    )
    .take_observed_context()
    .expect("session_info_changed with valid session_name and malformed sibling");
    assert!(malformed_sibling.merge_context_observation("pi", sibling_obs, t1));
    assert_eq!(
        malformed_sibling.context.session_name.as_deref(),
        Some("New")
    );

    let mut wrong_type = crate::agents::context::record::AgentContextRecord::new(
        "pi",
        "sess-1",
        AgentContext {
            session_name: Some("Old title".to_owned()),
            ..AgentContext::new("pi", t0)
        },
    );
    assert!(
        decode(
            "session_info_changed",
            &json!({"session_id": "sess-1", "session_name": 123}),
        )
        .take_observed_context()
        .is_none()
    );
    let wrong_type_with_limits = decode(
        "session_info_changed",
        &json!({
            "session_id": "sess-1",
            "session_name": 123,
            "rate_limits": [{"used_percentage": 50}]
        }),
    )
    .take_observed_context()
    .expect("session_info_changed with malformed session_name and valid rate_limits");
    assert!(wrong_type.merge_context_observation("pi", wrong_type_with_limits, t1));
    assert_eq!(
        wrong_type.context.session_name.as_deref(),
        Some("Old title")
    );

    let mut preserved = crate::agents::context::record::AgentContextRecord::new(
        "pi",
        "sess-1",
        AgentContext {
            session_name: Some("Kept title".to_owned()),
            ..AgentContext::new("pi", t0)
        },
    );
    let model_only = decode(
        "model_select",
        &json!({"session_id": "sess-1", "model": "gpt-5.5"}),
    )
    .take_observed_context()
    .expect("model_select context");
    assert!(preserved.merge_context_observation("pi", model_only, t2));
    assert_eq!(
        preserved.context.session_name.as_deref(),
        Some("Kept title")
    );
}
