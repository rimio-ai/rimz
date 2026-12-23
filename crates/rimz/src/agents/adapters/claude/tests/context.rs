use super::*;
use crate::agents::testkit::{hook_lifecycle, hook_output};

#[test]
fn transcript_tail_reaches_usage_beyond_64_kib_for_both_compaction_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let usage = json!({
        "type": "assistant",
        "message": { "usage": { "input_tokens": 100_000, "output_tokens": 500 } },
    });
    let tool = json!({ "type": "user", "message": { "content": "x".repeat(1024) } });
    std::fs::write(
        &path,
        format!("{usage}\n{}", format!("{tool}\n").repeat(70)),
    )
    .unwrap();

    let readings: Vec<_> = ["PreCompact", "PostCompact"]
        .into_iter()
        .map(|event| {
            hook_lifecycle(
                &ClaudeAdapter,
                event,
                &json!({ "session_id": "sess-1", "transcript_path": path }),
            )
            .usage
        })
        .collect();
    assert_eq!(
        readings[0]
            .reading()
            .and_then(ContextReading::occupancy_tokens),
        Some(100_000)
    );
    let call = readings[0].reading_call().unwrap();
    assert_eq!(call.raw_fresh_input(), Some(100_000));
    assert_eq!(call.raw_cache_read(), Some(0));
    assert_eq!(call.raw_cache_write(), Some(0));
    assert_eq!(call.raw_output(), Some(500));
    assert_eq!(readings[0], readings[1]);
}

#[test]
fn transcript_tail_reaches_a_compaction_boundary_beyond_64_kib() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let boundary =
        json!({ "subtype": "compact_boundary", "compactMetadata": {"postTokens": 14_786} });
    let padding = format!("{}\n", json!({ "content": "x".repeat(1000) })).repeat(120);
    std::fs::write(&path, format!("{boundary}\n{padding}")).unwrap();

    let usage = usage_from_transcript(&path, TranscriptUsageScope::Root);
    assert_eq!(usage.reading, TranscriptReading::Boundary(Some(14_786)));
}

#[test]
fn transcript_tail_reaches_byte_zero_without_usage_beyond_64_kib() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    std::fs::write(&path, "{\"tool\":true}\n".repeat(10_000)).unwrap();
    assert_eq!(
        usage_from_transcript(&path, TranscriptUsageScope::Root).reading,
        TranscriptReading::Fresh
    );
}

#[test]
fn transcript_tail_stops_at_one_mib_without_a_reading() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let boundary =
        json!({ "subtype": "compact_boundary", "compactMetadata": {"postTokens": 14_786} });
    std::fs::write(
        &path,
        format!("{boundary}\n{}", "{\"tool\":true}\n".repeat(100_000)),
    )
    .unwrap();
    assert_eq!(
        usage_from_transcript(&path, TranscriptUsageScope::Root).reading,
        TranscriptReading::Unknown
    );
}

#[test]
fn transcript_tail_drives_context_window_and_tokens() {
    // Claude reports token usage only in the transcript JSONL; the Stop hook
    // reads its tail for the gauge numerator. A bare model id carries no `[1m]`
    // marker, so the adapter asserts no window — the fold applies the 200k
    // definition default (100k of 200k = 50%).
    let dir = tempfile::tempdir().unwrap();
    let bare = dir.path().join("bare.jsonl");
    std::fs::write(
            &bare,
            "{\"type\":\"user\",\"message\":{\"role\":\"user\"}}\n{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-4-7\",\"usage\":{\"input_tokens\":100000,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0,\"output_tokens\":500}}}\n",
        )
        .unwrap();
    let obs = hook_lifecycle(
        &ClaudeAdapter,
        "Stop",
        &json!({ "session_id": "sess-1", "transcript_path": bare.to_str().unwrap() }),
    );
    assert_eq!(
        obs.usage
            .reading()
            .and_then(ContextReading::occupancy_tokens),
        Some(100_000)
    );
    assert_eq!(obs.usage.context_window, None);
    assert_eq!(obs.launch.model.as_deref(), Some("claude-opus-4-7"));
    let call = obs.usage.reading_call().unwrap();
    assert_eq!(call.raw_fresh_input(), Some(100_000));
    assert_eq!(call.raw_cache_read(), Some(0));
    assert_eq!(call.raw_cache_write(), Some(0));
    assert_eq!(call.raw_output(), Some(500));

    // The 1M beta is signalled by a `[1m]` marker that rides only the hook
    // payload's model field — the transcript writes the bare id. The adapter
    // asserts the 1M window from the payload-resolved model (100k of 1M = 10%,
    // where the bare-id 200k default would over-read it as 50%).
    let extended = dir.path().join("extended.jsonl");
    std::fs::write(
            &extended,
            "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-4-8\",\"usage\":{\"input_tokens\":100000,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0,\"output_tokens\":500}}}\n",
        )
        .unwrap();
    let obs = hook_lifecycle(
        &ClaudeAdapter,
        "Stop",
        &json!({
            "session_id": "sess-1",
            "model": "claude-opus-4-8[1m]",
            "transcript_path": extended.to_str().unwrap(),
        }),
    );
    assert_eq!(obs.usage.context_window, Some(1_000_000));
    assert_eq!(
        obs.usage
            .reading()
            .and_then(ContextReading::occupancy_tokens),
        Some(100_000)
    );
    assert_eq!(obs.launch.model.as_deref(), Some("claude-opus-4-8[1m]"));
}

#[test]
fn price_book_resolves_native_context_capacity_without_overriding_marker() {
    let prices = crate::agents::pricing::PriceBook::from_litellm_json(
        r#"{
            "claude-opus-native": {
                "input_cost_per_token": 0.000015,
                "output_cost_per_token": 0.000075,
                "max_input_tokens": 1000000
            },
            "claude-sonnet-native": {
                "input_cost_per_token": 0.000003,
                "output_cost_per_token": 0.000015,
                "max_input_tokens": 200000
            }
        }"#,
    );

    assert_eq!(
        ClaudeAdapter.context_window_for_model("claude-opus-native", &prices),
        Some(1_000_000)
    );
    assert_eq!(
        ClaudeAdapter.context_window_for_model("claude-sonnet-native[1m]", &prices),
        Some(1_000_000),
        "the provider marker wins without requiring an exact price row"
    );
    assert_eq!(
        ClaudeAdapter.context_window_for_model("claude-unknown", &prices),
        None,
        "the definition's 200k default remains the unknown-model fallback"
    );
}

#[test]
fn stop_hook_reads_turn_error_from_the_transcript_path() {
    // End-to-end over the real file path: the statusline payload names the
    // transcript, the adapter reads its bounded tail, and the verified
    // incident shape (flagged assistant entry + turn_duration, no Stop)
    // yields the marker. A missing path or file yields None, never an error.
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("session.jsonl");
    std::fs::write(
            &transcript,
            concat!(
                "{\"type\":\"assistant\",\"isApiErrorMessage\":true,\"timestamp\":\"2026-06-04T02:56:32.919Z\",",
                "\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"API Error: Overloaded\"}]}}\n",
                "{\"type\":\"system\",\"subtype\":\"turn_duration\",\"timestamp\":\"2026-06-04T02:56:32.923Z\"}\n",
            ),
        )
        .unwrap();
    let error = ClaudeAdapter
        .decode_hook(
            "Stop",
            &json!({
                "session_id": "sess-1",
                "transcript_path": transcript.to_str().unwrap(),
            }),
            &BTreeMap::new(),
        )
        .expect("Stop decodes")
        .turn_error()
        .cloned()
        .expect("the dead turn is detected");
    assert_eq!(error.class, TurnErrorClass::PausedOverloaded);
    assert_eq!(error.label.as_deref(), Some("API Error: Overloaded"));

    assert!(
        ClaudeAdapter
            .decode_hook("Stop", &json!({ "session_id": "sess-1" }), &BTreeMap::new())
            .expect("Stop decodes")
            .turn_error()
            .cloned()
            .is_none(),
        "no transcript path, no marker"
    );
    assert!(
        ClaudeAdapter
            .decode_hook(
                "Stop",
                &json!({
                    "session_id": "sess-1",
                    "transcript_path": dir.path().join("gone.jsonl").to_str().unwrap(),
                }),
                &BTreeMap::new(),
            )
            .expect("Stop decodes")
            .turn_error()
            .cloned()
            .is_none(),
        "an unreadable transcript degrades to no marker"
    );
}

#[test]
fn statusline_push_keeps_a_model_limit_turn_paused() {
    // Every statusline push re-derives the marker from the tail, so the tail
    // must read Claude's structured `error` as `StopFailure` does or it
    // overwrites the hook's pause with a failure.
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("session.jsonl");
    std::fs::write(
        &transcript,
        concat!(
            "{\"type\":\"assistant\",\"isApiErrorMessage\":true,\"error\":\"rate_limit\",",
            "\"apiErrorStatus\":429,\"timestamp\":\"2026-09-13T08:00:00.000Z\",",
            "\"message\":{\"content\":[{\"type\":\"text\",\"text\":",
            "\"You've reached your Fable limit. Run /usage-credits to continue or switch models with /model.\"}]}}\n",
            "{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
        ),
    )
    .unwrap();

    let error = ClaudeAdapter
        .observe_context(
            "claude",
            &json!({
                "session_id": "sess-1",
                "transcript_path": transcript.to_str().unwrap(),
            }),
        )
        .and_then(|observation| observation.context.turn_error)
        .expect("the dead turn is detected");
    assert_eq!(error.class, TurnErrorClass::PausedRateLimit);
}

#[test]
fn turn_ending_denial_reaches_the_observed_context() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("session.jsonl");
    std::fs::write(
        &transcript,
        concat!(
            "{\"type\":\"user\",\"timestamp\":\"2026-11-16T07:41:37.485Z\",",
            "\"toolDenialKind\":\"automode-unavailable\",\"toolDenialEndsTurn\":true,",
            "\"permissionDecision\":{\"decision\":\"reject\",",
            "\"reasonCode\":\"classifier:auto-mode:no-verdict\"},",
            "\"message\":{\"content\":[{\"type\":\"tool_result\",\"is_error\":true,",
            "\"content\":\"Auto mode is unavailable\"}]}}\n",
            "{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
        ),
    )
    .unwrap();

    let context = ClaudeAdapter
        .observe_context(
            "claude",
            &json!({
                "session_id": "sess-1",
                "transcript_path": transcript.to_str().unwrap(),
            }),
        )
        .map(|observation| observation.context)
        .expect("observed");
    let error = context.turn_error.expect("the stopped turn is detected");
    assert_eq!(error.class, TurnErrorClass::PausedOverloaded);
    assert_eq!(error.label.as_deref(), Some("Auto mode is unavailable"));
    assert!(context.settle.is_none());
}

#[test]
fn turn_interrupted_reads_the_tail_from_the_payload_path() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("session.jsonl");
    std::fs::write(
        &transcript,
        concat!(
            "{\"type\":\"user\",\"timestamp\":\"2026-06-04T03:01:00.000Z\",",
            "\"message\":{\"content\":\"[Request interrupted by user]\"}}\n",
            "{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
        ),
    )
    .unwrap();

    assert_eq!(
        ClaudeAdapter
            .observe_context(
                "claude",
                &json!({
                    "session_id": "sess-1",
                    "transcript_path": transcript.to_str().unwrap(),
                }),
            )
            .and_then(|observation| observation.context.settle.map(|settle| settle.at)),
        Some("2026-06-04T03:01:00Z".parse::<Timestamp>().unwrap())
    );
    assert!(
        ClaudeAdapter
            .observe_context("claude", &json!({ "session_id": "sess-1" }))
            .is_some_and(|observation| observation.context.settle.is_none())
    );
}

#[test]
fn stop_failure_hook_maps_to_turn_error_marker() {
    let marker = |error: &str| {
        hook_output(
            &ClaudeAdapter,
            "StopFailure",
            &json!({
                "session_id": "sess-1",
                "error": error,
                "last_assistant_message": "You've hit your usage limit"
            }),
        )
        .turn_error()
        .cloned()
        .expect("marker")
    };

    assert_eq!(marker("rate_limit").class, TurnErrorClass::PausedRateLimit);
    assert_eq!(marker("overloaded").class, TurnErrorClass::PausedOverloaded);

    // Claude tags spend caps `rate_limit` too, and a model-scoped cap names no
    // pause phrase: the shared classifier files both as the tail does.
    let rate_limited = |text: &str| {
        hook_output(
            &ClaudeAdapter,
            "StopFailure",
            &json!({
                "session_id": "sess-1",
                "error": "rate_limit",
                "last_assistant_message": text
            }),
        )
        .turn_error()
        .cloned()
        .expect("marker")
        .class
    };
    assert_eq!(
        rate_limited("You've hit your monthly spend limit."),
        TurnErrorClass::PausedSpendLimit
    );
    assert_eq!(
        rate_limited(
            "You've reached your Fable limit. Run /usage-credits to continue or switch models with /model."
        ),
        TurnErrorClass::PausedRateLimit
    );

    let transient = hook_output(
        &ClaudeAdapter,
        "StopFailure",
        &json!({
            "session_id": "sess-1",
            "error": "api_error",
            "last_assistant_message": "API Error: Server Error"
        }),
    )
    .turn_error()
    .cloned()
    .expect("marker");
    assert_eq!(transient.class, TurnErrorClass::PausedOverloaded);
    assert_eq!(transient.label.as_deref(), Some("API Error: Server Error"));

    let failed = hook_output(
        &ClaudeAdapter,
        "StopFailure",
        &json!({
            "session_id": "sess-1",
            "error": "api_error",
            "last_assistant_message": "API Error: Bad Request"
        }),
    )
    .turn_error()
    .cloned()
    .expect("marker");
    assert_eq!(failed.class, TurnErrorClass::Failed);
    assert_eq!(failed.label.as_deref(), Some("API Error: Bad Request"));

    assert!(
        hook_output(
            &ClaudeAdapter,
            "StopFailure",
            &json!({ "session_id": "sess-1" })
        )
        .turn_error()
        .cloned()
        .is_none(),
        "missing error has no marker"
    );
    assert!(
        hook_output(
            &ClaudeAdapter,
            "Stop",
            &json!({
                "session_id": "sess-1",
                "error": "rate_limit"
            })
        )
        .turn_error()
        .cloned()
        .is_none(),
        "only StopFailure carries this marker"
    );
}

#[test]
fn console_usage_cap_fails_across_error_sources() {
    let label = concat!(
        "API Error: 400 You have reached your specified API usage limits.",
        " You will regain access on 2026-11-01 at 00:00 UTC."
    );
    let mut actual = Vec::new();
    for error in [Some("unknown"), Some("invalid_request"), None] {
        actual.push(TurnErrorClass::of_provider_error(
            super::super::statusline::api_error_verdict(error, error.map(|_| 400), Some(label)),
            Some(label),
        ));
        let tail = json!({
            "type":"assistant","isApiErrorMessage":true,
            "timestamp":"2026-10-25T08:00:00Z","error":error,"apiErrorStatus":400,
            "message":{"content":[{"type":"text","text":label}]}
        });
        actual.push(
            super::super::statusline::detect_turn_error(&tail.to_string())
                .unwrap()
                .class,
        );
    }
    for error in ["unknown", "invalid_request"] {
        actual.push(
            hook_output(
                &ClaudeAdapter,
                "StopFailure",
                &json!({
                    "session_id":"sess-1","error":error,"last_assistant_message":label
                }),
            )
            .turn_error()
            .unwrap()
            .class,
        );
    }
    assert_eq!(actual, [TurnErrorClass::Failed; 8]);
}

#[test]
fn entitlement_turn_death_is_a_typed_actionable_failure() {
    for error in ["oauth_org_not_allowed", "billing_error"] {
        let label = Some("Credit balance is too low");
        let class = TurnErrorClass::of_provider_error(
            super::super::statusline::api_error_verdict(Some(error), None, label),
            label,
        );
        assert_eq!(serde_json::to_value(class).unwrap(), json!("not_entitled"));
        assert_eq!(class.words(), "plan lapsed");
        assert!(!class.pauses_turn());
        assert!(!class.is_limit());
        let marker = hook_output(
            &ClaudeAdapter,
            "StopFailure",
            &json!({
                "session_id": "sess-1", "error": error,
                "last_assistant_message": "Credit balance is too low"
            }),
        )
        .turn_error()
        .cloned()
        .unwrap();
        assert_eq!(marker.class, class);
    }
    assert_eq!(
        TurnErrorClass::of_provider_error(
            super::super::statusline::api_error_verdict(
                Some("account_on_hold"),
                None,
                Some("Account on hold")
            ),
            Some("Account on hold")
        ),
        TurnErrorClass::Failed
    );
    assert_eq!(
        TurnErrorClass::of_provider_error(
            super::super::statusline::api_error_verdict(
                Some("rate_limit"),
                None,
                Some("Subscription access denied")
            ),
            Some("Subscription access denied")
        ),
        TurnErrorClass::PausedRateLimit
    );
}

#[test]
fn server_error_turn_death_pauses_whatever_the_label_says() {
    assert_eq!(
        TurnErrorClass::classify_label(Some("API Error")),
        TurnErrorClass::Failed
    );
    assert_eq!(
        TurnErrorClass::of_provider_error(
            super::super::statusline::api_error_verdict(
                Some("server_error"),
                None,
                Some("API Error")
            ),
            Some("API Error")
        ),
        TurnErrorClass::PausedOverloaded
    );
    let marker = hook_output(
        &ClaudeAdapter,
        "StopFailure",
        &json!({
            "session_id": "sess-1", "error": "server_error",
            "last_assistant_message": "API Error"
        }),
    )
    .turn_error()
    .cloned()
    .unwrap();
    assert_eq!(marker.class, TurnErrorClass::PausedOverloaded);
}

#[test]
fn transcript_usage_absent_reports_zero_or_unknown() {
    let dir = tempfile::tempdir().unwrap();

    // A brand-new session has a transcript with no assistant usage yet: it
    // reports an explicit zero numerator (Some(0)), not None, so the fold draws
    // an empty (0%) gauge for a just-launched idle agent instead of hiding it.
    let fresh = dir.path().join("fresh.jsonl");
    std::fs::write(
        &fresh,
        "{\"type\":\"user\",\"message\":{\"role\":\"user\"}}\n",
    )
    .unwrap();
    let obs = hook_lifecycle(
        &ClaudeAdapter,
        "SessionStart",
        &json!({ "session_id": "sess-1", "transcript_path": fresh.to_str().unwrap() }),
    );
    assert_eq!(obs.usage.reading_tokens(), Some(0));
    assert_eq!(obs.usage.context_window, None);
    // The zero is a gauge baseline for the total only. Claiming four confident
    // zeroes for the split would be asserting a fact no record carries.
    assert_eq!(obs.usage.reading_call(), None);

    // No readable transcript means unknown (None), not a false 0%.
    let obs = hook_lifecycle(
        &ClaudeAdapter,
        "SessionStart",
        &json!({ "session_id": "sess-1", "transcript_path": "/nonexistent/session.jsonl" }),
    );
    assert_eq!(obs.usage.reading(), None);
    assert_eq!(obs.usage.context_window, None);

    // Transcript reads are keyed by the agent's own session identity: a path
    // with no session id stays unknown even when the file carries usage.
    let usage = dir.path().join("usage.jsonl");
    std::fs::write(
        &usage,
        "{\"message\":{\"model\":\"claude-opus-4-7\",\"usage\":\
             {\"input_tokens\":100000,\"output_tokens\":500}}}\n",
    )
    .unwrap();
    let obs = hook_lifecycle(
        &ClaudeAdapter,
        "SessionStart",
        &json!({ "transcript_path": usage.to_str().unwrap() }),
    );
    assert_eq!(obs.usage.reading(), None);
    assert_eq!(obs.usage.context_window, None);
}

#[test]
fn compact_boundary_supplies_the_post_compaction_total() {
    const USAGE: &str = r#"{"type":"assistant","message":{"model":"claude-opus-4-8","usage":{"input_tokens":5000,"cache_read_input_tokens":80000,"output_tokens":900}}}"#;
    const BOUNDARY: &str = r#"{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"manual","preTokens":86367,"postTokens":5717}}"#;
    const BARE_BOUNDARY: &str =
        r#"{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"auto"}}"#;
    let dir = tempfile::tempdir().unwrap();
    let usage_of = |records: &[&str]| {
        let path = dir.path().join("session.jsonl");
        std::fs::write(&path, records.join("\n") + "\n").unwrap();
        hook_lifecycle(
            &ClaudeAdapter,
            "PostCompact",
            &json!({ "session_id": "sess-1", "transcript_path": path.to_str().unwrap() }),
        )
        .usage
    };

    // The usage record before the boundary was measured before the compaction.
    let compacted = usage_of(&[USAGE, BOUNDARY]);
    assert_eq!(compacted.reading_tokens(), Some(5_717));
    assert_eq!(compacted.reading_call(), None);

    let next_call = usage_of(&[BOUNDARY, USAGE]);
    assert_eq!(
        next_call
            .reading()
            .and_then(ContextReading::occupancy_tokens),
        Some(85_000)
    );
    assert_eq!(
        next_call.reading_call().and_then(|c| c.raw_fresh_input()),
        Some(5_000)
    );

    let unsized_boundary = usage_of(&[USAGE, BARE_BOUNDARY]);
    assert_eq!(unsized_boundary.reading(), None);
}

#[test]
fn subagent_usage_comes_from_the_child_transcript_not_the_parents() {
    // A SubagentStop payload names both transcripts. Reading the parent's would
    // stamp the parent's model and token total onto the child's row, which is
    // how a cheap Haiku child inherits its Opus parent's figures.
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("parent.jsonl");
    std::fs::write(
        &parent,
        "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-4-8\",\"usage\":\
             {\"input_tokens\":900000,\"output_tokens\":1000}}}\n",
    )
    .unwrap();
    let child = dir.path().join("child.jsonl");
    std::fs::write(
        &child,
        "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-haiku-4-5\",\"usage\":\
             {\"input_tokens\":10,\"cache_read_input_tokens\":40,\"output_tokens\":7}}}\n",
    )
    .unwrap();
    let obs = hook_lifecycle(
        &ClaudeAdapter,
        "SubagentStop",
        &json!({
            "session_id": "parent-sess",
            "agent_id": "child-sess",
            "agent_type": "Explore",
            "transcript_path": parent.to_str().unwrap(),
            "agent_transcript_path": child.to_str().unwrap(),
        }),
    );
    // The child transcript's call spans one request, so a child carries the
    // call split and no cumulative run total.
    assert_eq!(obs.usage.run_total_tokens, None);
    let call = obs.usage.reading_call().unwrap();
    assert_eq!(call.raw_fresh_input(), Some(10));
    assert_eq!(call.raw_cache_read(), Some(40));
    assert_eq!(call.raw_output(), Some(7));
    assert_eq!(obs.launch.model.as_deref(), Some("claude-haiku-4-5"));
}

#[test]
fn subagent_without_its_own_transcript_reports_unknown_usage() {
    // No child transcript means unknown, never the parent's figures borrowed.
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("parent-only.jsonl");
    std::fs::write(
        &parent,
        "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-4-8\",\"usage\":\
             {\"input_tokens\":900000,\"output_tokens\":1000}}}\n",
    )
    .unwrap();
    let obs = hook_lifecycle(
        &ClaudeAdapter,
        "SubagentStart",
        &json!({
            "session_id": "parent-sess",
            "agent_id": "child-sess",
            "agent_type": "Explore",
            "transcript_path": parent.to_str().unwrap(),
        }),
    );
    assert_eq!(obs.usage.reading(), None);
    assert_eq!(obs.launch.model.as_deref(), None);
}

#[test]
fn transcript_tail_splits_a_cache_heavy_turn() {
    // The steady state of a warm session: almost all context is cache reads,
    // and `input_tokens` is a couple of fresh tokens. Reporting only the sum
    // makes a 250k-token card look like a runaway agent; the split shows the
    // window is cache reuse, which is the figure a human acts on.
    let dir = tempfile::tempdir().unwrap();
    let warm = dir.path().join("warm.jsonl");
    std::fs::write(
        &warm,
        "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-4-8\",\"usage\":\
             {\"input_tokens\":2,\"cache_read_input_tokens\":226584,\
              \"cache_creation_input_tokens\":7853,\"output_tokens\":491}}}\n",
    )
    .unwrap();
    let obs = hook_lifecycle(
        &ClaudeAdapter,
        "Stop",
        &json!({ "session_id": "sess-1", "transcript_path": warm.to_str().unwrap() }),
    );
    let call = obs.usage.reading_call().unwrap();
    assert_eq!(call.raw_fresh_input(), Some(2));
    assert_eq!(call.raw_cache_read(), Some(226_584));
    assert_eq!(call.raw_cache_write(), Some(7_853));
    assert_eq!(call.raw_output(), Some(491));
    assert_eq!(
        obs.usage
            .reading()
            .and_then(ContextReading::occupancy_tokens),
        Some(2 + 226_584 + 7_853)
    );
}

#[test]
fn observe_context_sets_turn_error_observed_only_when_transcript_is_readable() {
    let dir = tempfile::tempdir().unwrap();
    let clean = dir.path().join("clean.jsonl");
    std::fs::write(
        &clean,
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"ok\"}]}}\n",
    )
    .unwrap();

    let readable = ClaudeAdapter
        .observe_context(
            "claude",
            &json!({
                "session_id": "sess-1",
                "transcript_path": clean.to_str().unwrap(),
            }),
        )
        .unwrap();
    assert!(
        readable.turn_error_observed,
        "a readable Claude transcript tail marks the turn-error observation authoritative"
    );
    assert!(readable.context.turn_error.is_none());

    let unreadable = ClaudeAdapter
        .observe_context(
            "claude",
            &json!({
                "session_id": "sess-1",
                "transcript_path": dir.path().join("missing.jsonl").to_str().unwrap(),
            }),
        )
        .unwrap();
    assert!(
        !unreadable.turn_error_observed,
        "an unreadable Claude transcript tail must keep any stored turn-error marker"
    );
    assert!(unreadable.context.turn_error.is_none());
}

#[test]
fn transcript_usage_filters_sidechains_saturates_sums_and_reads_child_sidechain() {
    let tail = [
        r#"{"type":"assistant","message":{"model":"claude-opus-4-8","usage":{"input_tokens":100,"cache_read_input_tokens":200,"output_tokens":30}}}"#,
        r#"{"type":"assistant","isSidechain":true,"message":{"model":"claude-haiku-4-5","usage":{"input_tokens":1,"output_tokens":2}}}"#,
        r#"{"type":"assistant","agentId":"child-1","message":{"model":"claude-haiku-4-5","usage":{"input_tokens":3,"output_tokens":4}}}"#,
        r#"{"type":"system","isSidechain":true,"subtype":"compact_boundary","compactMetadata":{"postTokens":5}}"#,
        r#"{"type":"system","agentId":"child-1","subtype":"compact_boundary","compactMetadata":{"postTokens":6}}"#,
    ]
    .join("\n");
    let u = usage_from_transcript_tail(&tail, None, true);
    assert_eq!(
        u.reading,
        TranscriptReading::Call(CallSplit::new(Some(100), Some(0), Some(200), Some(30)))
    );
    assert_eq!(u.model.as_deref(), Some("claude-opus-4-8"));

    let max = format!(
        r#"{{"type":"assistant","message":{{"model":"claude-opus-4-8","usage":{{"input_tokens":{},"cache_read_input_tokens":10,"output_tokens":5}}}}}}"#,
        u64::MAX
    );
    let s = usage_from_transcript_tail(&max, None, true);
    assert_eq!(s.reading, TranscriptReading::Call(None));
    assert_eq!(s.model.as_deref(), Some("claude-opus-4-8"));

    let dir = tempfile::tempdir().unwrap();
    let child = dir.path().join("agent-c1.jsonl");
    std::fs::write(
        &child,
        [
            r#"{"type":"assistant","isSidechain":true,"agentId":"c1","message":{"model":"claude-haiku-4-5","usage":{"input_tokens":11,"cache_read_input_tokens":44,"output_tokens":7}}}"#,
            r#"{"type":"assistant","isSidechain":true,"agentId":"c2","message":{"model":"claude-sonnet-4-6","usage":{"input_tokens":999,"output_tokens":999}}}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    let obs = hook_lifecycle(
        &ClaudeAdapter,
        "SubagentStop",
        &json!({"session_id": "p", "agent_id": "c1", "agent_type": "Explore", "agent_transcript_path": child.to_str().unwrap()}),
    );
    let call = obs.usage.reading_call().unwrap();
    assert_eq!(
        (call.raw_fresh_input(), call.raw_cache_read()),
        (Some(11), Some(44))
    );
    assert_eq!(
        (call.raw_output(), obs.launch.model.as_deref()),
        (Some(7), Some("claude-haiku-4-5"))
    );
}

#[test]
fn output_only_statusline_and_transcript_rows_do_not_become_measured_calls() {
    let statusline = ClaudeAdapter
        .observe_context(
            "claude",
            &json!({
                "session_id": "s-out-only",
                "version": "2.1.335",
                "context_window": {
                    "context_window_size": 200_000,
                    "used_percentage": 35.0,
                    "current_usage": {
                        "input_tokens": 0,
                        "cache_creation_input_tokens": 0,
                        "cache_read_input_tokens": 0,
                        "output_tokens": 25
                    }
                }
            }),
        )
        .unwrap();
    let reading = statusline
        .context
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.reading())
        .expect("used_percentage fallback reading");
    assert_eq!(reading.occupancy_percent(), Some(35.0));
    assert_eq!(reading.call(), None);

    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("out-only-tail.jsonl");
    std::fs::write(
        &transcript,
        concat!(
            r#"{"type":"assistant","message":{"model":"claude-opus-4-8","usage":{"input_tokens":100,"cache_read_input_tokens":200,"output_tokens":10}}}"#,
            "\n",
            r#"{"type":"assistant","message":{"model":"claude-opus-4-8","usage":{"input_tokens":0,"output_tokens":25}}}"#,
            "\n"
        ),
    )
    .unwrap();
    let obs = hook_lifecycle(
        &ClaudeAdapter,
        "Stop",
        &json!({
            "session_id": "s-tail",
            "transcript_path": transcript.to_str().unwrap()
        }),
    );
    let call = obs.usage.reading_call().expect("earlier valid call");
    assert_eq!(call.input_tokens(), 300);
}

#[test]
fn root_stop_over_overflowing_usage_stamps_model_and_default_usage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("overflow.jsonl");
    let earlier = json!({
        "type": "assistant",
        "message": {
            "model": "claude-sonnet-4-6",
            "usage": { "input_tokens": 100, "output_tokens": 10 }
        }
    });
    let overflow = json!({
        "type": "assistant",
        "message": {
            "model": "claude-opus-4-8",
            "usage": {
                "input_tokens": u64::MAX,
                "cache_read_input_tokens": 10,
                "output_tokens": 5
            }
        }
    });
    std::fs::write(&path, format!("{earlier}\n{overflow}\n")).unwrap();
    let obs = hook_lifecycle(
        &ClaudeAdapter,
        "Stop",
        &json!({ "session_id": "sess-1", "transcript_path": path.to_str().unwrap() }),
    );
    assert_eq!(obs.launch.model.as_deref(), Some("claude-opus-4-8"));
    assert_eq!(obs.usage, crate::agents::AgentUsageSummary::default());
}

#[test]
fn subagent_compact_boundary_is_default_and_unsized_root_boundary_clears() {
    let dir = tempfile::tempdir().unwrap();
    let child_sized = dir.path().join("child-sized.jsonl");
    std::fs::write(
        &child_sized,
        concat!(
            r#"{"type":"assistant","isSidechain":true,"agentId":"child-1","message":{"model":"claude-haiku-4-5","usage":{"input_tokens":10,"output_tokens":2}}}"#,
            "\n",
            r#"{"type":"system","isSidechain":true,"agentId":"child-1","subtype":"compact_boundary","compactMetadata":{"postTokens":5717}}"#,
            "\n",
        ),
    )
    .unwrap();
    let child_obs = hook_lifecycle(
        &ClaudeAdapter,
        "SubagentStop",
        &json!({
            "session_id": "parent-sess",
            "agent_id": "child-1",
            "agent_type": "Explore",
            "agent_transcript_path": child_sized.to_str().unwrap(),
        }),
    );
    assert_eq!(child_obs.usage, crate::agents::AgentUsageSummary::default());

    let child_unsized = dir.path().join("child-unsized.jsonl");
    std::fs::write(
        &child_unsized,
        r#"{"type":"system","isSidechain":true,"agentId":"child-1","subtype":"compact_boundary","compactMetadata":{"trigger":"auto"}}"#,
    )
    .unwrap();
    let child_unsized_obs = hook_lifecycle(
        &ClaudeAdapter,
        "SubagentStop",
        &json!({
            "session_id": "parent-sess",
            "agent_id": "child-1",
            "agent_type": "Explore",
            "agent_transcript_path": child_unsized.to_str().unwrap(),
        }),
    );
    assert_eq!(
        child_unsized_obs.usage,
        crate::agents::AgentUsageSummary::default()
    );

    let root_unsized = dir.path().join("root-unsized.jsonl");
    std::fs::write(
        &root_unsized,
        concat!(
            r#"{"type":"assistant","message":{"model":"claude-opus-4-8","usage":{"input_tokens":5000,"output_tokens":900}}}"#,
            "\n",
            r#"{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"auto"}}"#,
            "\n",
        ),
    )
    .unwrap();
    let root_obs = hook_lifecycle(
        &ClaudeAdapter,
        "PostCompact",
        &json!({
            "session_id": "sess-1",
            "transcript_path": root_unsized.to_str().unwrap(),
        }),
    );
    assert_eq!(root_obs.usage, crate::agents::AgentUsageSummary::cleared());
}
