use super::*;
use crate::agents::context::WindowSource;
use crate::agents::{
    AgentCost, AgentCurrentUsage, AgentRateLimits, AgentSessionUsage, AgentTokenUsage,
    AgentTurnError, FieldPatch, LocalContextPatch, LocalContextRefresh, LocalSpendFold,
    LocalTokenPatch, RateLimitWindow, TranscriptStat, TurnErrorClass, TurnSettle,
    TurnSettleOutcome,
};

#[test]
fn droid_local_merge_replaces_current_call_and_keeps_session_usage_monotonic() {
    let (_dir, runtime) = runtime();
    let observed_at = observed_at();
    let mut prior =
        AgentContextRecord::new("droid", "sess-1", AgentContext::new("droid", observed_at));
    prior.context.model_id = Some("deepseek-v4-pro".to_owned());
    prior.context.model_display_name = Some("DeepSeek V4 Pro".to_owned());
    prior.context.cost = Some(AgentCost {
        total_cost_usd: Some(1.25),
        ..AgentCost::default()
    });
    prior.context.tokens = Some(
        AgentTokenUsage::from_reading(
            crate::agents::context::reading::ContextReading::from_call(
                call_split(10, 2, 3, 40),
                observed_at,
            )
            .with_companion_percent(42.0),
        )
        .with_context_window(Some(128_000))
        .with_session_usage(Some(AgentSessionUsage {
            input_tokens: Some(100),
            output_tokens: Some(20),
            cache_creation_input_tokens: Some(30),
            cache_read_input_tokens: Some(400),
            thinking_tokens: Some(5),
        })),
    );
    let refresh = LocalContextRefresh {
        model_context_limits_key: None,
        context: LocalContextPatch {
            model_id: FieldPatch::Set("deepseek-v4-pro".to_owned()),
            model_display_name: FieldPatch::Set("DeepSeek V4 Pro".to_owned()),
            effort: FieldPatch::Set("high".to_owned()),
            tokens: LocalTokenPatch::ReplaceCurrentPreservingSession(Some(
                AgentTokenUsage::default()
                    .with_context_window(Some(200_000))
                    .with_session_usage(Some(AgentSessionUsage {
                        input_tokens: Some(90),
                        output_tokens: Some(25),
                        cache_creation_input_tokens: None,
                        cache_read_input_tokens: Some(390),
                        thinking_tokens: Some(7),
                    })),
            )),
            cost: FieldPatch::Clear,
            settle: FieldPatch::Set(TurnSettle::new(
                Timestamp::from_second(1_700_000_001).unwrap(),
                TurnSettleOutcome::NativeWait,
            )),
            ..LocalContextPatch::authoritative_current()
        },
        transcript_path: Some("/tmp/sess-1.settings.json".to_owned()),
        transcript_stat: Some(stat()),
        spend_fold: FieldPatch::Keep,
    };
    write_record(&runtime, &prior).unwrap();

    merge_local_context(&runtime, spec("droid"), "sess-1", refresh, observed_at).unwrap();
    let merged = read_one(&runtime, "droid", "sess-1").unwrap();
    let tokens = merged.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.context_window_size, Some(200_000));
    assert_eq!(tokens.reading(), None);
    assert_eq!(
        merged.context.settle,
        Some(TurnSettle::new(
            Timestamp::from_second(1_700_000_001).unwrap(),
            TurnSettleOutcome::NativeWait,
        ))
    );
    let session = tokens.session_usage.as_ref().unwrap();
    assert_eq!(session.input_tokens, Some(100));
    assert_eq!(session.output_tokens, Some(25));
    assert_eq!(session.cache_creation_input_tokens, Some(30));
    assert_eq!(session.cache_read_input_tokens, Some(400));
    assert_eq!(session.thinking_tokens, Some(7));
    assert!(
        merged.context.cost.is_none(),
        "missing exact pricing clears the prior cost"
    );

    let unresolved_model = LocalContextRefresh {
        model_context_limits_key: None,
        context: LocalContextPatch {
            model_id: FieldPatch::Clear,
            model_display_name: FieldPatch::Set("Other Model".to_owned()),
            tokens: LocalTokenPatch::ReplaceCurrentPreservingSession(None),
            cost: FieldPatch::Clear,
            ..LocalContextPatch::authoritative_current()
        },
        transcript_path: Some("/tmp/sess-1.settings.json".to_owned()),
        transcript_stat: Some(stat()),
        spend_fold: FieldPatch::Keep,
    };
    merge_local_context(
        &runtime,
        spec("droid"),
        "sess-1",
        unresolved_model,
        observed_at,
    )
    .unwrap();
    let unresolved = read_one(&runtime, "droid", "sess-1").unwrap();
    let tokens = unresolved.context.tokens.unwrap();
    assert_eq!(tokens.context_window_size, None);
    assert_eq!(tokens.reading(), None);
    assert!(tokens.session_usage.is_some());
    assert!(unresolved.context.settle.is_none());
}

struct MergeCase {
    name: &'static str,
    prior: fn(Timestamp) -> AgentContextRecord,
    refresh: fn() -> LocalContextRefresh,
    assert: fn(&AgentContextRecord, Timestamp, Timestamp),
}

#[test]
fn merge_local_context_preserves_prior_fields_by_case() {
    for case in [
        MergeCase {
            name: "local fast reading replaces prior and Keep preserves it",
            prior: |at| {
                let mut prior = prior_effort(at);
                prior.context.fast = Some(true);
                prior
            },
            refresh: || {
                let mut refresh = unknown_effort_refresh();
                refresh.context.fast = FieldPatch::Set(false);
                refresh
            },
            assert: |record, _, _| assert_eq!(record.context.fast, Some(false)),
        },
        MergeCase {
            name: "unknown local fast reading keeps prior reading",
            prior: |at| {
                let mut prior = prior_effort(at);
                prior.context.fast = Some(true);
                prior
            },
            refresh: unknown_effort_refresh,
            assert: |record, _, _| assert_eq!(record.context.fast, Some(true)),
        },
        MergeCase {
            name: "app-server fields survive local transcript refresh",
            prior: prior_app_server_fields,
            refresh: full_local_refresh,
            assert: assert_app_server_fields,
        },
        MergeCase {
            name: "unpriced refresh keeps prior cumulative cost",
            prior: prior_cost,
            refresh: unpriced_refresh,
            assert: assert_prior_cost,
        },
        MergeCase {
            name: "unknown local tokens keep prior meter",
            prior: prior_tokens,
            refresh: unknown_tokens_refresh,
            assert: assert_prior_tokens,
        },
        MergeCase {
            name: "unknown local effort keeps prior effort",
            prior: prior_effort,
            refresh: unknown_effort_refresh,
            assert: assert_prior_effort,
        },
        MergeCase {
            name: "window-only Kimi refresh keeps established usage",
            prior: prior_established_kimi_usage,
            refresh: window_only_kimi_refresh,
            assert: assert_established_kimi_usage,
        },
        MergeCase {
            name: "cached exact Kimi window beats default fallback",
            prior: prior_exact_kimi_window,
            refresh: fallback_window_refresh,
            assert: assert_exact_window,
        },
        MergeCase {
            name: "spend fold derives session usage on local merge",
            prior: |at| {
                AgentContextRecord::new(
                    "antigravity",
                    "sess-1",
                    AgentContext::new("antigravity", at),
                )
            },
            refresh: || {
                let mut spend_fold = LocalSpendFold::default();
                spend_fold.input = 1_200;
                spend_fold.output = 34;
                spend_fold.cache_read = 300;
                LocalContextRefresh {
                    spend_fold: FieldPatch::Set(spend_fold),
                    ..LocalContextRefresh::default()
                }
            },
            assert: |record, _, _| {
                assert_eq!(
                    record
                        .context
                        .tokens
                        .as_ref()
                        .and_then(|tokens| tokens.session_usage.as_ref()),
                    Some(&AgentSessionUsage {
                        input_tokens: Some(1_200),
                        output_tokens: Some(34),
                        cache_creation_input_tokens: Some(0),
                        cache_read_input_tokens: Some(300),
                        thinking_tokens: None,
                    })
                );
            },
        },
    ] {
        let (_dir, runtime) = runtime();
        let prior_at = Timestamp::from_second(1_700_000_000).unwrap();
        let local_at = Timestamp::from_second(1_700_000_030).unwrap();
        let prior = (case.prior)(prior_at);
        let kind = prior.kind.as_str();
        write_record(&runtime, &prior).unwrap();

        merge_local_context(&runtime, spec(kind), "sess-1", (case.refresh)(), local_at).unwrap();

        let merged = read_one(&runtime, kind, "sess-1").unwrap();
        assert_eq!(merged.agent_id.as_str(), "sess-1", "{}", case.name);
        (case.assert)(&merged, prior_at, local_at);
    }
}

#[test]
fn stale_provider_observation_updates_latest_locked_record() {
    let (_dir, runtime) = runtime();
    let provider_at = Timestamp::from_second(1_700_000_000).unwrap();
    assert!(
        update_record(
            &runtime,
            "codex",
            "sess-1",
            provider_at,
            |record, existed| {
                assert!(!existed);
                record.context.session_name = Some("Initial provider name".to_owned());
                record.rate_limits_observed_at = Some(provider_at);
                true
            },
        )
        .unwrap()
    );

    let local_at = Timestamp::from_second(1_700_000_100).unwrap();
    let mut refresh = full_local_refresh();
    let mut spend_fold = LocalSpendFold::default();
    spend_fold.cursor = crate::agents::spending::SpendCursor::new(42);
    spend_fold.total_usd = 0.12;
    refresh.spend_fold = FieldPatch::Set(spend_fold);
    merge_local_context(&runtime, spec("codex"), "sess-1", refresh, local_at).unwrap();
    let opener = crate::ids::MessageId::parse("msg_0123456789abcdef").unwrap();
    merge_turn_opened_by(&runtime, "codex", "sess-1", vec![opener.clone()]).unwrap();

    assert!(
        update_record(
            &runtime,
            "codex",
            "sess-1",
            provider_at,
            |record, existed| {
                assert!(existed);
                record.context.session_name = Some("Refined provider name".to_owned());
                record.context.observed_at = provider_at;
                record.rate_limits_observed_at = Some(provider_at);
                true
            },
        )
        .unwrap()
    );

    let merged = read_one(&runtime, "codex", "sess-1").unwrap();
    assert_eq!(
        merged.context.session_name.as_deref(),
        Some("Refined provider name")
    );
    assert_eq!(used_pct(&merged), Some(40));
    assert_eq!(total_cost(&merged), Some(0.12));
    assert_eq!(merged.context.turn_opened_by, vec![opener]);
    assert_eq!(
        merged.transcript_path.as_deref(),
        Some("/tmp/rollout.jsonl")
    );
    assert_eq!(merged.transcript_stat, Some(stat()));
    assert_eq!(merged.spend_fold.unwrap().total_usd, 0.12);
    assert_eq!(merged.rate_limits_observed_at, Some(provider_at));
    assert_eq!(merged.context.observed_at, provider_at);
}

#[test]
fn foldless_local_refresh_preserves_prior_spend_fold() {
    let (_dir, runtime) = runtime();
    let observed_at = observed_at();
    let mut prior = codex_record(observed_at);
    let mut spend_fold = LocalSpendFold::default();
    spend_fold.cursor = crate::agents::spending::SpendCursor::with_state(
        42,
        &serde_json::json!({"pending_tool_calls":{"Read":2},"previous_totals":{"input":100}}),
    );
    spend_fold.total_usd = 1.25;
    prior.spend_fold = Some(spend_fold);
    write_record(&runtime, &prior).unwrap();

    merge_local_context(
        &runtime,
        spec("codex"),
        "sess-1",
        unpriced_refresh(),
        observed_at,
    )
    .unwrap();

    let merged = read_one(&runtime, "codex", "sess-1").unwrap();
    assert_eq!(merged.spend_fold, prior.spend_fold);
    assert_eq!(
        merged
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.session_usage.as_ref()),
        None
    );
}

#[test]
fn local_session_preview_updates_only_when_the_refresh_has_one() {
    let (_dir, runtime) = runtime();
    let observed_at = observed_at();
    let mut prior = codex_record(observed_at);
    prior.context.session_preview = Some("Old title".to_owned());
    write_record(&runtime, &prior).unwrap();

    let mut refresh = unpriced_refresh();
    refresh.context.session_preview = FieldPatch::Set("New title".to_owned());
    merge_local_context(&runtime, spec("codex"), "sess-1", refresh, observed_at).unwrap();
    assert_eq!(
        read_one(&runtime, "codex", "sess-1")
            .unwrap()
            .context
            .session_preview
            .as_deref(),
        Some("New title")
    );

    merge_local_context(
        &runtime,
        spec("codex"),
        "sess-1",
        unpriced_refresh(),
        observed_at,
    )
    .unwrap();
    assert_eq!(
        read_one(&runtime, "codex", "sess-1")
            .unwrap()
            .context
            .session_preview
            .as_deref(),
        Some("New title")
    );
}

#[test]
fn name_only_local_refresh_preserves_transcript_gate() {
    let (_dir, runtime) = runtime();
    let observed_at = observed_at();
    let mut prior = codex_record(observed_at);
    prior.transcript_path = Some("/tmp/rollout.jsonl".to_owned());
    prior.transcript_stat = Some(stat());
    write_record(&runtime, &prior).unwrap();

    let mut refresh = LocalContextRefresh::default();
    refresh.context.session_name = FieldPatch::Set("Generated title".to_owned());
    refresh.transcript_path.clone_from(&prior.transcript_path);
    refresh.transcript_stat = prior.transcript_stat;
    merge_local_context(&runtime, spec("codex"), "sess-1", refresh, observed_at).unwrap();

    let merged = read_one(&runtime, "codex", "sess-1").unwrap();
    assert_eq!(
        merged.context.session_name.as_deref(),
        Some("Generated title")
    );
    assert_eq!(merged.transcript_path, prior.transcript_path);
    assert_eq!(merged.transcript_stat, prior.transcript_stat);
}

#[test]
fn codex_local_refresh_overwrites_turn_error_marker() {
    let (_dir, runtime) = runtime();
    let observed_at = Timestamp::from_second(1_700_000_000).unwrap();
    let prior_marker = turn_error(TurnErrorClass::PausedRateLimit, "old limit", 1_700_000_000);
    let mut next_marker = turn_error(
        TurnErrorClass::Unknown,
        "turn ended with no final message",
        1_700_000_030,
    );
    next_marker.ended_turn = true;
    let mut prior = codex_record(observed_at);
    prior.context.turn_error = Some(prior_marker);
    write_record(&runtime, &prior).unwrap();

    let mut refresh = unpriced_refresh();
    refresh.context.turn_error = FieldPatch::Set(next_marker.clone());
    merge_local_context(&runtime, spec("codex"), "sess-1", refresh, observed_at).unwrap();
    let merged = read_one(&runtime, "codex", "sess-1").unwrap();
    next_marker.model = Some("gpt-5".to_owned());
    assert_eq!(merged.context.turn_error, Some(next_marker));

    let mut clear = unpriced_refresh();
    clear.context.turn_error = FieldPatch::Clear;
    merge_local_context(&runtime, spec("codex"), "sess-1", clear, observed_at).unwrap();
    let merged = read_one(&runtime, "codex", "sess-1").unwrap();
    assert_eq!(
        merged.context.turn_error, None,
        "Codex detector clears stale turn errors when the tail advances"
    );
}

#[test]
fn local_refresh_overwrites_turn_settle_markers() {
    let (_dir, runtime) = runtime();
    let observed_at = Timestamp::from_second(1_700_000_000).unwrap();
    let old = Timestamp::from_second(1_700_000_000).unwrap();
    let new = Timestamp::from_second(1_700_000_030).unwrap();
    let mut prior = codex_record(observed_at);
    prior.context.settle = Some(TurnSettle::new(old, TurnSettleOutcome::PlanProposed));
    write_record(&runtime, &prior).unwrap();

    let mut refresh = unpriced_refresh();
    refresh.context.settle = FieldPatch::Set(TurnSettle::new(new, TurnSettleOutcome::Interrupted));
    merge_local_context(&runtime, spec("codex"), "sess-1", refresh, observed_at).unwrap();
    let merged = read_one(&runtime, "codex", "sess-1").unwrap();
    assert_eq!(
        merged.context.settle,
        Some(TurnSettle::new(new, TurnSettleOutcome::Interrupted))
    );

    merge_local_context(
        &runtime,
        spec("codex"),
        "sess-1",
        unpriced_refresh(),
        observed_at,
    )
    .unwrap();
    let merged = read_one(&runtime, "codex", "sess-1").unwrap();
    assert_eq!(
        merged.context.settle, None,
        "local detector clears stale settle markers when the tail advances"
    );
}

#[test]
fn non_codex_local_refresh_preserves_turn_error_marker() {
    let (_dir, runtime) = runtime();
    let observed_at = Timestamp::from_second(1_700_000_000).unwrap();
    let marker = turn_error(
        TurnErrorClass::PausedOverloaded,
        "provider parked",
        1_700_000_000,
    );
    let mut prior = AgentContextRecord::new("pi", "sess-1", ctx(observed_at));
    prior.context.source = "pi".to_owned();
    prior.context.turn_error = Some(marker.clone());
    write_record(&runtime, &prior).unwrap();

    let mut refresh = unpriced_refresh();
    refresh.context.turn_error = FieldPatch::Keep;
    merge_local_context(&runtime, spec("pi"), "sess-1", refresh, observed_at).unwrap();

    let merged = read_one(&runtime, "pi", "sess-1").unwrap();
    assert_eq!(merged.context.turn_error, Some(marker));
}

/// A refresh that only advances markers never puts an older one back over a
/// newer stored marker (a `StopFailure` stamped at decode, say), and still
/// lands a newer one.
#[test]
fn an_advancing_local_refresh_never_moves_a_marker_backwards() {
    let (_dir, runtime) = runtime();
    let observed_at = Timestamp::from_second(1_700_000_000).unwrap();
    let stored_error = turn_error(
        TurnErrorClass::PausedOverloaded,
        "stop failure",
        1_700_000_020,
    );
    let stored_settle = TurnSettle::new(
        Timestamp::from_second(1_700_000_020).unwrap(),
        TurnSettleOutcome::Interrupted,
    );
    let mut prior = AgentContextRecord::new("claude", "sess-1", ctx(observed_at));
    prior.context.turn_error = Some(stored_error.clone());
    prior.context.settle = Some(stored_settle);
    write_record(&runtime, &prior).unwrap();

    let advancing = |error_at: i64, settle_at: i64| {
        let mut refresh = unpriced_refresh();
        refresh.context.markers_advance = true;
        refresh.context.turn_error = FieldPatch::Set(turn_error(
            TurnErrorClass::PausedOverloaded,
            "scan",
            error_at,
        ));
        refresh.context.settle = FieldPatch::Set(TurnSettle::new(
            Timestamp::from_second(settle_at).unwrap(),
            TurnSettleOutcome::Interrupted,
        ));
        refresh
    };
    for at in [1_700_000_010, 1_700_000_020] {
        merge_local_context(
            &runtime,
            spec("claude"),
            "sess-1",
            advancing(at, at),
            observed_at,
        )
        .unwrap();
        let merged = read_one(&runtime, "claude", "sess-1").unwrap();
        assert_eq!(
            merged.context.turn_error.as_ref(),
            Some(&stored_error),
            "{at}"
        );
        assert_eq!(merged.context.settle, Some(stored_settle), "{at}");
    }
    merge_local_context(
        &runtime,
        spec("claude"),
        "sess-1",
        advancing(1_700_000_030, 1_700_000_031),
        observed_at,
    )
    .unwrap();
    let merged = read_one(&runtime, "claude", "sess-1").unwrap();
    assert_eq!(
        merged.context.turn_error.map(|error| error.at),
        Timestamp::from_second(1_700_000_030).ok()
    );
    assert_eq!(
        merged.context.settle.map(|settle| settle.at),
        Timestamp::from_second(1_700_000_031).ok()
    );
}

#[test]
fn merge_turn_error_skips_identical_marker() {
    let (_dir, runtime) = runtime();
    let marker = AgentTurnError {
        model: None,
        ended_turn: false,
        class: TurnErrorClass::PausedRateLimit,
        at: Timestamp::from_second(1_700_000_000).unwrap(),
        label: Some("You've hit your usage limit".to_owned()),
        refill_at: None,
    };

    assert!(
        merge_turn_error(&runtime, "codex", "sess-1", marker.clone()).unwrap(),
        "first marker write updates the sidecar"
    );
    let first = read_one(&runtime, "codex", "sess-1").unwrap();

    assert!(
        !merge_turn_error(&runtime, "codex", "sess-1", marker).unwrap(),
        "same marker is already present and should not rewrite"
    );
    let second = read_one(&runtime, "codex", "sess-1").unwrap();
    assert_eq!(second, first);
}

#[test]
fn merge_turn_error_stamps_the_marker_with_the_sidecars_model_once() {
    let (_dir, runtime) = runtime();
    let observed = |model: &str| AgentContext {
        model_id: Some(model.to_owned()),
        ..AgentContext::new("claude", observed_at())
    };
    let marker = turn_error(
        TurnErrorClass::PausedRateLimit,
        "You've hit your limit",
        100,
    );
    let stamp = || {
        read_one(&runtime, "claude", "sess-1")
            .unwrap()
            .context
            .turn_error
            .and_then(|error| error.model)
    };

    merge_observed(&runtime, "claude", "sess-1", observed("claude-fable-5-2")).unwrap();
    assert!(merge_turn_error(&runtime, "claude", "sess-1", marker.clone()).unwrap());
    assert_eq!(stamp().as_deref(), Some("claude-fable-5-2"));
    merge_observed(&runtime, "claude", "sess-1", observed("claude-opus-5-5")).unwrap();
    assert!(
        !merge_turn_error(&runtime, "claude", "sess-1", marker).unwrap(),
        "the same unstamped marker again writes nothing"
    );
    assert_eq!(stamp().as_deref(), Some("claude-fable-5-2"));
    let later = turn_error(
        TurnErrorClass::PausedRateLimit,
        "You've hit your limit",
        200,
    );
    assert!(merge_turn_error(&runtime, "claude", "sess-1", later).unwrap());
    assert_eq!(stamp().as_deref(), Some("claude-opus-5-5"));
}

fn turn_error(class: TurnErrorClass, label: &str, at: i64) -> AgentTurnError {
    AgentTurnError {
        model: None,
        ended_turn: false,
        class,
        at: Timestamp::from_second(at).unwrap(),
        label: Some(label.to_owned()),
        refill_at: None,
    }
}

#[test]
fn observed_context_merge_preserves_fields_cost_coverage_and_monotonicity() {
    let (_dir, runtime) = runtime();

    assert!(merge_observed(&runtime, "pi", "sess-1", observed_context()).unwrap());
    let first = read_one(&runtime, "pi", "sess-1").unwrap();
    assert_eq!(first.context.model_id.as_deref(), Some("gpt-5.5"));
    assert_eq!(
        first.context.session_name.as_deref(),
        Some("fixture session")
    );
    assert_eq!(
        first.context.model_display_name.as_deref(),
        Some("Fixture 5.5")
    );
    assert_eq!(first.context.agent_version.as_deref(), Some("1.2.3"));
    assert_eq!(first.context.effort.as_deref(), Some("high"));
    assert_eq!(total_cost(&first), Some(0.5));
    assert_eq!(
        first.context.cost.as_ref().map(|cost| cost.coverage),
        Some(crate::agents::CostCoverage::CurrentUsage)
    );
    assert_eq!(
        first
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.reading_call())
            .and_then(|usage| usage.raw_cache_read()),
        Some(30)
    );
    assert_eq!(
        first
            .context
            .rate_limits
            .as_ref()
            .map(|limits| limits.windows.len()),
        Some(1)
    );

    assert!(
        !merge_observed(&runtime, "pi", "sess-1", observed_context()).unwrap(),
        "an identical envelope is a no-op"
    );
    let after_repeat = read_one(&runtime, "pi", "sess-1").unwrap();
    assert_eq!(after_repeat, first);

    let mut lower_cost = observed_context();
    lower_cost.model_id = None;
    lower_cost.effort = None;
    lower_cost.tokens = None;
    lower_cost.rate_limits = None;
    lower_cost.cost = Some(cost(0.25));
    assert!(
        !merge_observed(&runtime, "pi", "sess-1", lower_cost).unwrap(),
        "a resume-reset extension accumulator must not lower displayed cost"
    );
    let after_lower = read_one(&runtime, "pi", "sess-1").unwrap();
    assert_eq!(after_lower, first);

    let mut partial_tokens = observed_context();
    partial_tokens.cost = None;
    partial_tokens.rate_limits = None;
    partial_tokens.tokens = Some(AgentTokenUsage::default().with_context_window(Some(300_000)));
    assert!(merge_observed(&runtime, "pi", "sess-1", partial_tokens).unwrap());
    let merged = read_one(&runtime, "pi", "sess-1").unwrap();
    let tokens = merged.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.context_window_size, Some(300_000));
    assert_eq!(tokens.reading_percent(), Some(42));
    assert_eq!(
        tokens
            .reading_call()
            .and_then(|usage| usage.raw_fresh_input()),
        Some(10),
        "missing token subfields preserve the last known values"
    );
}

#[test]
fn an_observed_cost_without_dollars_keeps_its_other_figures() {
    let unpriced = AgentCost {
        total_duration_ms: Some(1_000),
        total_lines_added: Some(7),
        ..AgentCost::default()
    };
    let priced = AgentCost {
        coverage: crate::agents::CostCoverage::CurrentUsage,
        ..cost(1.25)
    };
    for (prior, incoming, expected) in [
        (None, unpriced.clone(), Some(unpriced.clone())),
        (
            Some(priced.clone()),
            unpriced.clone(),
            Some(AgentCost {
                total_duration_ms: Some(1_000),
                total_lines_added: Some(7),
                ..priced.clone()
            }),
        ),
        (None, AgentCost::default(), None),
        (Some(priced.clone()), AgentCost::default(), Some(priced)),
    ] {
        let (_dir, runtime) = runtime();
        let mut first = observed_context();
        first.cost = prior.clone();
        merge_observed(&runtime, "plugin", "sess-1", first.clone()).unwrap();
        first.cost = Some(incoming);
        assert_eq!(
            merge_observed(&runtime, "plugin", "sess-1", first).unwrap(),
            prior != expected
        );
        assert_eq!(
            read_one(&runtime, "plugin", "sess-1").unwrap().context.cost,
            expected
        );
    }
}

#[test]
fn observed_provider_switch_clears_windows_unless_the_same_observation_replaces_them() {
    for (provider, carries_windows) in [
        (Some("anthropic"), false),
        (Some("anthropic"), true),
        (Some("openai-codex"), false),
        (None, false),
    ] {
        let (_dir, runtime) = runtime();
        let mut prior = observed_context();
        prior.sub_provider = Some("openai-codex".to_owned());
        let windows = prior.rate_limits.clone();
        merge_observed(&runtime, "pi", "sess-1", prior).unwrap();
        let next_at = Timestamp::from_second(1_700_000_100).unwrap();
        let changed_provider = provider == Some("anthropic");
        let next = AgentContext {
            sub_provider: provider.map(str::to_owned),
            rate_limits: carries_windows.then(|| windows.clone()).flatten(),
            ..AgentContext::new("pi", next_at)
        };
        assert_eq!(
            merge_observed(&runtime, "pi", "sess-1", next).unwrap(),
            changed_provider,
        );
        let merged = read_one(&runtime, "pi", "sess-1").unwrap();
        let clears_windows = changed_provider && !carries_windows;
        assert_eq!(
            merged.context.rate_limits,
            if clears_windows { None } else { windows },
            "provider {provider:?}, carries windows {carries_windows}",
        );
        assert_eq!(
            merged.context.sub_provider.as_deref(),
            provider.or(Some("openai-codex")),
        );
        assert_eq!(
            merged.rate_limits_observed_at,
            if clears_windows {
                None
            } else if changed_provider {
                Some(next_at)
            } else {
                Some(observed_at())
            },
        );
    }
}

#[test]
fn observed_fast_reading_merges_enabled_disabled_and_unknown() {
    let (_dir, runtime) = runtime();
    for fast in [Some(true), Some(false), None] {
        let context = AgentContext {
            fast,
            ..AgentContext::new("plugin", observed_at())
        };
        assert_eq!(
            merge_observed(&runtime, "plugin", "sess-1", context).unwrap(),
            fast.is_some()
        );
        assert_eq!(
            read_one(&runtime, "plugin", "sess-1").unwrap().context.fast,
            Some(fast.unwrap_or(false))
        );
    }
}

#[test]
fn context_merge_accepts_model_and_effort_only_enrichment() {
    let (_dir, runtime) = runtime();
    let mut model_context = AgentContext::new("pi", observed_at());
    model_context.model_id = Some("gpt-5.5".to_owned());
    let mut effort_context = AgentContext::new("pi", observed_at());
    effort_context.effort = Some("high".to_owned());

    assert!(merge_observed(&runtime, "pi", "sess-1", model_context).unwrap());
    assert!(merge_observed(&runtime, "pi", "sess-1", effort_context).unwrap());
    let merged = read_one(&runtime, "pi", "sess-1").unwrap();
    assert_eq!(merged.context.model_id.as_deref(), Some("gpt-5.5"));
    assert_eq!(merged.context.effort.as_deref(), Some("high"));
}

#[test]
fn observed_context_merge_replaces_authoritative_scalar_including_zero() {
    let (_dir, runtime) = runtime();
    let observed = |current_context_tokens| {
        let mut context = AgentContext::new("pi", observed_at());
        context.tokens = Some(
            AgentTokenUsage::from_tokens(current_context_tokens).with_observed_at(observed_at()),
        );
        context
    };

    assert!(merge_observed(&runtime, "pi", "sess-1", observed(42)).unwrap());
    assert!(merge_observed(&runtime, "pi", "sess-1", observed(0)).unwrap());
    assert_eq!(
        read_one(&runtime, "pi", "sess-1")
            .unwrap()
            .context
            .tokens
            .unwrap()
            .reading_tokens(),
        Some(0)
    );
}

fn codex_record(observed_at: Timestamp) -> AgentContextRecord {
    let mut context = ctx(observed_at);
    context.source = "codex".to_owned();
    AgentContextRecord::new("codex", "sess-1", context)
}

fn prior_app_server_fields(observed_at: Timestamp) -> AgentContextRecord {
    let mut record = codex_record(observed_at);
    record.context.model_id = Some("gpt-5".to_owned());
    record.context.model_display_name = Some("GPT-5".to_owned());
    record.context.rate_limits = Some(AgentRateLimits {
        windows: vec![RateLimitWindow {
            used_percentage: Some(12),
            resets_at: None,
            duration_mins: Some(300),
            ..Default::default()
        }],
    });
    record.rate_limits_observed_at = Some(observed_at);
    record
}

fn prior_cost(observed_at: Timestamp) -> AgentContextRecord {
    let mut record = codex_record(observed_at);
    record.context.cost = Some(cost(0.42));
    record
}

fn prior_tokens(observed_at: Timestamp) -> AgentContextRecord {
    let mut record = codex_record(observed_at);
    record.context.tokens = Some(tokens(1_000, 10, None));
    record
}

fn prior_effort(observed_at: Timestamp) -> AgentContextRecord {
    let mut record = codex_record(observed_at);
    record.context.effort = Some("xhigh".to_owned());
    record
}

fn prior_established_kimi_usage(observed_at: Timestamp) -> AgentContextRecord {
    let mut record =
        AgentContextRecord::new("kimi", "sess-1", AgentContext::new("kimi", observed_at));
    record.context.tokens = Some(tokens(
        258_400,
        50,
        Some(current_usage(9_200, 800, 0, 120_000)),
    ));
    record
}

fn prior_exact_kimi_window(observed_at: Timestamp) -> AgentContextRecord {
    let mut record =
        AgentContextRecord::new("kimi", "sess-1", AgentContext::new("kimi", observed_at));
    record.context.model_id = Some("kimi-k2.5".to_owned());
    record.context.tokens = Some(tokens(258_400, 50, None));
    record
}

fn full_local_refresh() -> LocalContextRefresh {
    LocalContextRefresh {
        model_context_limits_key: None,
        context: LocalContextPatch {
            model_id: FieldPatch::Set("gpt-5.5".to_owned()),
            effort: FieldPatch::Set("xhigh".to_owned()),
            tokens: LocalTokenPatch::PreserveEstablished(Some(tokens(
                1_000,
                40,
                Some(AgentCurrentUsage {
                    input_tokens: Some(30),
                    output_tokens: Some(4),
                    cache_creation_input_tokens: None,
                    cache_read_input_tokens: Some(10),
                }),
            ))),
            cost: FieldPatch::Set(cost(0.12)),
            turn_error: FieldPatch::Clear,
            ..LocalContextPatch::authoritative_current()
        },
        transcript_path: Some("/tmp/rollout.jsonl".to_owned()),
        transcript_stat: Some(stat()),
        spend_fold: FieldPatch::Keep,
    }
}

fn unpriced_refresh() -> LocalContextRefresh {
    LocalContextRefresh {
        model_context_limits_key: None,
        context: LocalContextPatch {
            model_id: FieldPatch::Set("gpt-5".to_owned()),
            effort: FieldPatch::Set("high".to_owned()),
            tokens: LocalTokenPatch::PreserveEstablished(Some(tokens(1_000, 10, None))),
            turn_error: FieldPatch::Clear,
            ..LocalContextPatch::authoritative_current()
        },
        transcript_path: Some("/tmp/rollout.jsonl".to_owned()),
        transcript_stat: Some(stat()),
        spend_fold: FieldPatch::Keep,
    }
}

fn unknown_tokens_refresh() -> LocalContextRefresh {
    let mut refresh = unpriced_refresh();
    refresh.context.tokens = LocalTokenPatch::PreserveEstablished(None);
    refresh
}

fn unknown_effort_refresh() -> LocalContextRefresh {
    let mut refresh = unpriced_refresh();
    refresh.context.effort = FieldPatch::Keep;
    refresh
}

fn window_only_kimi_refresh() -> LocalContextRefresh {
    LocalContextRefresh {
        model_context_limits_key: None,
        context: LocalContextPatch {
            effort: FieldPatch::Set("high".to_owned()),
            tokens: LocalTokenPatch::PreserveEstablished(Some(
                AgentTokenUsage::default().with_context_window(Some(kimi_default_window())),
            )),
            turn_error: FieldPatch::Clear,
            ..LocalContextPatch::authoritative_current()
        },
        transcript_path: Some("/tmp/rollout.jsonl".to_owned()),
        transcript_stat: Some(stat()),
        spend_fold: FieldPatch::Keep,
    }
}

fn fallback_window_refresh() -> LocalContextRefresh {
    LocalContextRefresh {
        model_context_limits_key: None,
        context: LocalContextPatch {
            effort: FieldPatch::Set("high".to_owned()),
            tokens: LocalTokenPatch::PreserveEstablished(Some(tokens(
                kimi_default_window(),
                10,
                None,
            ))),
            turn_error: FieldPatch::Clear,
            ..LocalContextPatch::authoritative_current()
        },
        transcript_path: Some("/tmp/rollout.jsonl".to_owned()),
        transcript_stat: Some(stat()),
        spend_fold: FieldPatch::Keep,
    }
}

fn spec(kind: &str) -> &'static crate::agents::AgentSpec {
    crate::agents::spec_by_kind(kind).expect("fixture adapter is registered")
}

/// Kimi's fallback when no configured model window is available to its refresh.
fn kimi_default_window() -> u64 {
    crate::agents::spec_by_kind("kimi")
        .and_then(|definition| definition.default_context_window)
        .expect("kimi definition declares a default context window")
}

fn assert_app_server_fields(merged: &AgentContextRecord, prior_at: Timestamp, local_at: Timestamp) {
    assert_eq!(merged.context.model_id.as_deref(), Some("gpt-5.5"));
    assert_eq!(merged.context.effort.as_deref(), Some("xhigh"));
    assert_eq!(merged.context.model_display_name.as_deref(), Some("GPT-5"));
    assert_eq!(
        merged
            .context
            .rate_limits
            .as_ref()
            .and_then(|limits| limits.windows.first())
            .and_then(|window| window.used_percentage),
        Some(12),
        "app-server rate limits survive a local refresh",
    );
    assert_eq!(merged.rate_limits_observed_at, Some(prior_at));
    assert_eq!(merged.context.observed_at, local_at);
    assert_eq!(used_pct(merged), Some(40));
    assert_eq!(total_cost(merged), Some(0.12));
    assert_eq!(
        merged.transcript_path.as_deref(),
        Some("/tmp/rollout.jsonl")
    );
}

fn assert_prior_cost(merged: &AgentContextRecord, _: Timestamp, _: Timestamp) {
    assert_eq!(
        total_cost(merged),
        Some(0.42),
        "an unpriced refresh keeps the last known cumulative session cost",
    );
    assert_eq!(
        used_pct(merged),
        Some(10),
        "window tokens still update independently of cost pricing",
    );
}

fn assert_prior_tokens(merged: &AgentContextRecord, _: Timestamp, _: Timestamp) {
    assert_eq!(
        used_pct(merged),
        Some(10),
        "unknown local tokens keep the established sidebar meter",
    );
}

fn assert_prior_effort(merged: &AgentContextRecord, _: Timestamp, _: Timestamp) {
    assert_eq!(
        merged.context.effort.as_deref(),
        Some("xhigh"),
        "missing rollout effort preserves the last observed effort",
    );
}

fn assert_established_kimi_usage(merged: &AgentContextRecord, _: Timestamp, _: Timestamp) {
    let tokens = merged.context.tokens.as_ref().unwrap();
    assert_eq!(
        tokens
            .reading_call()
            .and_then(|usage| usage.raw_cache_read()),
        Some(120_000),
        "a fresh zero placeholder must not blink an established Kimi meter to empty",
    );
    assert_eq!(
        tokens.context_window_size,
        Some(258_400),
        "the established exact window stays paired with the preserved usage",
    );
    assert_eq!(
        merged.transcript_stat,
        Some(stat()),
        "the stat gate still advances past the incomplete read",
    );
}

fn assert_exact_window(merged: &AgentContextRecord, _: Timestamp, _: Timestamp) {
    let tokens = merged.context.tokens.as_ref().unwrap();
    assert_eq!(
        tokens.context_window_size,
        Some(258_400),
        "an exact configured window cached in the sidecar beats a later fallback",
    );
    assert_eq!(
        tokens.reading_percent(),
        Some(10),
        "fresh usage still updates while only the fallback window is replaced",
    );
}

fn call_split(
    input_tokens: u64,
    output_tokens: u64,
    cache_creation_input_tokens: u64,
    cache_read_input_tokens: u64,
) -> crate::agents::context::reading::CallSplit {
    crate::agents::context::reading::CallSplit::new(
        Some(input_tokens),
        Some(cache_creation_input_tokens),
        Some(cache_read_input_tokens),
        Some(output_tokens),
    )
    .unwrap()
}

fn tokens(
    context_window_size: u64,
    used_percentage: u8,
    current_usage: Option<AgentCurrentUsage>,
) -> AgentTokenUsage {
    use crate::agents::context::reading::{CallSplit, ContextReading, Occupancy, OccupancyMeasure};

    let reading = match current_usage.and_then(|usage| {
        CallSplit::new(
            usage.input_tokens,
            usage.cache_creation_input_tokens,
            usage.cache_read_input_tokens,
            usage.output_tokens,
        )
    }) {
        Some(call) => ContextReading::from_call(call, Timestamp::UNIX_EPOCH)
            .with_companion_percent(f64::from(used_percentage)),
        None => ContextReading::occupancy_only(
            Occupancy::percent(f64::from(used_percentage.min(100))).expect("clamped percent"),
            OccupancyMeasure::ProviderFigure,
            Timestamp::UNIX_EPOCH,
        ),
    };
    AgentTokenUsage::from_reading(reading).with_context_window(Some(context_window_size))
}

fn current_usage(
    input_tokens: u64,
    output_tokens: u64,
    cache_creation_input_tokens: u64,
    cache_read_input_tokens: u64,
) -> AgentCurrentUsage {
    AgentCurrentUsage {
        input_tokens: Some(input_tokens),
        output_tokens: Some(output_tokens),
        cache_creation_input_tokens: Some(cache_creation_input_tokens),
        cache_read_input_tokens: Some(cache_read_input_tokens),
    }
}

fn cost(total_cost_usd: f64) -> AgentCost {
    AgentCost {
        total_cost_usd: Some(total_cost_usd),
        ..AgentCost::default()
    }
}

fn stat() -> TranscriptStat {
    TranscriptStat {
        mtime_secs: 123,
        mtime_nanos: 456,
        len: 789,
        companion: None,
    }
}

fn used_pct(record: &AgentContextRecord) -> Option<u8> {
    record
        .context
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.reading_percent())
}

fn total_cost(record: &AgentContextRecord) -> Option<f64> {
    record
        .context
        .cost
        .as_ref()
        .and_then(|cost| cost.total_cost_usd)
}

fn observed_at() -> Timestamp {
    Timestamp::from_second(1_700_000_000).unwrap()
}

fn observed_context() -> AgentContext {
    AgentContext {
        model_context_limits: None,
        last_cache_write: None,
        recorded_request_at: None,
        unstopped_rest_at: None,
        post_compaction_estimate: None,
        source: "pi".to_owned(),
        session_name: Some("fixture session".to_owned()),
        session_preview: None,
        model_id: Some("gpt-5.5".to_owned()),
        model_display_name: Some("Fixture 5.5".to_owned()),
        model_provider: None,
        sub_provider: None,
        effort: Some("high".to_owned()),
        fast: None,
        permission_mode: None,
        request_retry: None,
        thinking_enabled: None,
        output_style: None,
        vim_mode: None,
        agent_version: Some("1.2.3".to_owned()),
        exceeds_200k_tokens: None,
        cost: Some(AgentCost {
            coverage: crate::agents::CostCoverage::CurrentUsage,
            ..cost(0.5)
        }),
        tokens: Some(
            AgentTokenUsage::from_reading(
                crate::agents::context::reading::ContextReading::from_call(
                    call_split(10, 2, 4, 30),
                    observed_at(),
                )
                .with_companion_percent(42.0),
            )
            .with_context_window(Some(272_000)),
        ),
        rate_limits: Some(AgentRateLimits {
            windows: vec![RateLimitWindow {
                used_percentage: Some(72),
                resets_at: None,
                duration_mins: Some(300),
                observed_at: Some(observed_at()),
                source: WindowSource::BestEffort,
                ..Default::default()
            }],
        }),
        pr: None,
        account: None,
        turn_opened_by: Vec::new(),
        turn_error: None,
        settle: None,
        permission_settle: None,
        wait_observed_at: None,
        wait_released_at: None,
        observed_at: observed_at(),
    }
}

type SidecarWrite = fn(&RuntimePaths, &str, &str);
type TimedSidecarWrite = fn(&RuntimePaths, &str, &str, Timestamp);

fn ts(seconds: i64) -> Timestamp {
    Timestamp::from_second(seconds).unwrap()
}

#[track_caller]
fn stored_wait_released_at(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
) -> Option<Timestamp> {
    read_one(runtime, kind, agent_id)
        .expect("sidecar record should exist")
        .context
        .wait_released_at
}

fn local_settle_refresh(patch: FieldPatch<TurnSettle>) -> LocalContextRefresh {
    LocalContextRefresh {
        context: LocalContextPatch {
            settle: patch,
            ..LocalContextPatch::authoritative_current()
        },
        ..LocalContextRefresh::default()
    }
}

#[test]
fn wait_released_at_omits_when_empty_and_decodes_older_records() {
    let legacy = serde_json::to_value(AgentContext::new("droid", ts(100))).unwrap();
    assert!(
        legacy.get("wait_released_at").is_none(),
        "empty wait_released_at must be omitted from JSON"
    );
    let decoded: AgentContext = serde_json::from_value(legacy).unwrap();
    assert_eq!(decoded.wait_released_at, None);

    let populated = AgentContext {
        wait_released_at: Some(ts(300)),
        ..AgentContext::new("droid", ts(300))
    };
    let wire = serde_json::to_value(&populated).unwrap();
    assert_eq!(
        serde_json::from_value::<AgentContext>(wire)
            .unwrap()
            .wait_released_at,
        Some(ts(300))
    );
}

#[test]
fn waiting_settle_release_stamps_observation_time_across_write_shapes() {
    let cases: [(&str, &str, TurnSettleOutcome, Timestamp, TimedSidecarWrite); 5] = [
        (
            "local_patch_clear",
            "droid",
            TurnSettleOutcome::NativeWait,
            ts(300),
            |rt, kind, id, at| {
                merge_local_context(
                    rt,
                    spec(kind),
                    id,
                    local_settle_refresh(FieldPatch::Clear),
                    at,
                )
                .unwrap();
            },
        ),
        (
            "whole_record_drop",
            "antigravity",
            TurnSettleOutcome::NativeWait,
            ts(310),
            |rt, kind, id, at| {
                write(rt, kind, id, &AgentContext::new(kind, at), None, false).unwrap();
            },
        ),
        (
            "local_patch_replaced_non_waiting",
            "codex",
            TurnSettleOutcome::PlanProposed,
            ts(320),
            |rt, kind, id, at| {
                let patch =
                    FieldPatch::Set(TurnSettle::new(ts(250), TurnSettleOutcome::Interrupted));
                merge_local_context(rt, spec(kind), id, local_settle_refresh(patch), at).unwrap();
            },
        ),
        (
            "observed_merge_replaced_non_waiting",
            "codex",
            TurnSettleOutcome::NativeWait,
            ts(330),
            |rt, kind, id, at| {
                merge_observed(
                    rt,
                    kind,
                    id,
                    AgentContext {
                        settle: Some(TurnSettle::new(ts(210), TurnSettleOutcome::Interrupted)),
                        ..AgentContext::new(kind, at)
                    },
                )
                .unwrap();
            },
        ),
        (
            "custom_update_record_clear",
            "codex",
            TurnSettleOutcome::NativeWait,
            ts(340),
            |rt, kind, id, at| {
                update_record(rt, kind, id, at, |record, _| {
                    record.context.settle = None;
                    record.context.observed_at = at;
                    true
                })
                .unwrap();
            },
        ),
    ];

    let actual: Vec<(&str, Option<Timestamp>)> = cases
        .iter()
        .map(|&(name, kind, outcome, release_at, release)| {
            let (_dir, rt) = runtime();
            let waiting = local_settle_refresh(FieldPatch::Set(TurnSettle::new(ts(100), outcome)));
            merge_local_context(&rt, spec(kind), name, waiting, ts(100)).unwrap();
            release(&rt, kind, name, release_at);
            (name, stored_wait_released_at(&rt, kind, name))
        })
        .collect();
    let expected: Vec<(&str, Option<Timestamp>)> = cases
        .iter()
        .map(|&(name, _, _, release_at, _)| (name, Some(release_at)))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn non_release_writes_leave_wait_released_at_unset() {
    let cases: [(&str, &str, SidecarWrite); 4] = [
        ("no_prior_record_clear", "droid", |rt, kind, id| {
            merge_local_context(
                rt,
                spec(kind),
                id,
                local_settle_refresh(FieldPatch::Clear),
                ts(200),
            )
            .unwrap();
        }),
        ("non_waiting_settle_cleared", "codex", |rt, kind, id| {
            let complete = local_settle_refresh(FieldPatch::Set(TurnSettle::new(
                ts(100),
                TurnSettleOutcome::Complete,
            )));
            merge_local_context(rt, spec(kind), id, complete, ts(100)).unwrap();
            merge_local_context(
                rt,
                spec(kind),
                id,
                local_settle_refresh(FieldPatch::Clear),
                ts(200),
            )
            .unwrap();
        }),
        ("local_wait_refreshed_in_place", "droid", |rt, kind, id| {
            for at in [100, 150] {
                let wait = local_settle_refresh(FieldPatch::Set(TurnSettle::new(
                    ts(at),
                    TurnSettleOutcome::NativeWait,
                )));
                merge_local_context(rt, spec(kind), id, wait, ts(at)).unwrap();
            }
        }),
        (
            "whole_record_wait_refreshed_in_place",
            "antigravity",
            |rt, kind, id| {
                for at in [100, 150] {
                    let ctx = AgentContext {
                        settle: Some(TurnSettle::new(ts(at), TurnSettleOutcome::NativeWait)),
                        ..AgentContext::new(kind, ts(at))
                    };
                    write(rt, kind, id, &ctx, None, false).unwrap();
                }
            },
        ),
    ];

    let actual: Vec<(&str, Option<Timestamp>)> = cases
        .iter()
        .map(|&(name, kind, run)| {
            let (_dir, rt) = runtime();
            run(&rt, kind, name);
            (name, stored_wait_released_at(&rt, kind, name))
        })
        .collect();
    let expected: Vec<(&str, Option<Timestamp>)> =
        cases.iter().map(|&(name, _, _)| (name, None)).collect();
    assert_eq!(actual, expected);
}

#[test]
fn later_writes_preserve_wait_released_at_across_write_shapes() {
    let cases: [(&str, &str, TimedSidecarWrite); 4] = [
        ("local_patch_clear", "droid", |rt, kind, id, at| {
            merge_local_context(
                rt,
                spec(kind),
                id,
                local_settle_refresh(FieldPatch::Clear),
                at,
            )
            .unwrap();
        }),
        ("whole_record_push", "antigravity", |rt, kind, id, at| {
            write(rt, kind, id, &AgentContext::new(kind, at), None, false).unwrap();
        }),
        ("observed_merge", "codex", |rt, kind, id, at| {
            merge_observed(
                rt,
                kind,
                id,
                AgentContext {
                    session_name: Some("updated".to_owned()),
                    ..AgentContext::new(kind, at)
                },
            )
            .unwrap();
        }),
        ("custom_update_record", "codex", |rt, kind, id, at| {
            update_record(rt, kind, id, at, |record, _| {
                record.context.observed_at = at;
                true
            })
            .unwrap();
        }),
    ];

    let actual: Vec<(&str, Option<Timestamp>)> = cases
        .iter()
        .map(|&(name, kind, follow_up)| {
            let (_dir, rt) = runtime();
            let waiting = local_settle_refresh(FieldPatch::Set(TurnSettle::new(
                ts(100),
                TurnSettleOutcome::NativeWait,
            )));
            merge_local_context(&rt, spec(kind), name, waiting, ts(100)).unwrap();
            merge_local_context(
                &rt,
                spec(kind),
                name,
                local_settle_refresh(FieldPatch::Clear),
                ts(300),
            )
            .unwrap();
            follow_up(&rt, kind, name, ts(450));
            (name, stored_wait_released_at(&rt, kind, name))
        })
        .collect();
    let expected: Vec<(&str, Option<Timestamp>)> = cases
        .iter()
        .map(|&(name, _, _)| (name, Some(ts(300))))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn helper_and_producer_read_the_same_wait_released_at() {
    let (_dir, rt) = runtime();
    let waiting = local_settle_refresh(FieldPatch::Set(TurnSettle::new(
        ts(100),
        TurnSettleOutcome::NativeWait,
    )));
    merge_local_context(&rt, spec("droid"), "local-wait", waiting, ts(100)).unwrap();
    merge_local_context(
        &rt,
        spec("droid"),
        "local-wait",
        local_settle_refresh(FieldPatch::Clear),
        ts(300),
    )
    .unwrap();

    let mut row = crate::agents::AgentState::stub("droid", "local-wait", AgentStatus::Running);
    attach_rest_certificates(&rt, std::iter::once(&mut row));
    let from_producer = read_for_keys_with_holds(&rt, [("droid", "local-wait", false)])
        .into_iter()
        .find(|record| record.agent_id.as_str() == "local-wait")
        .expect("producer read should include the session")
        .context
        .wait_released_at;
    let from_held_producer = read_for_keys_with_holds(&rt, [("droid", "local-wait", true)])
        .into_iter()
        .find(|record| record.agent_id.as_str() == "local-wait")
        .expect("deferred producer read should hold the session")
        .context
        .wait_released_at;
    assert_eq!(row.context.unwrap().wait_released_at, Some(ts(300)));
    assert_eq!(from_producer, Some(ts(300)));
    assert_eq!(from_held_producer, Some(ts(300)));
}

#[test]
fn record_wait_release_creates_minimal_sidecar_and_is_monotonic_without_changing_other_fields() {
    let (_dir, rt) = runtime();
    assert!(
        record_wait_release(&rt, "kiro", "fresh-session", ts(300)).unwrap(),
        "missing sidecar should be created with the release stamp"
    );
    let created = read_one(&rt, "kiro", "fresh-session").expect("minimal sidecar written");
    assert_eq!(created.context.source, "kiro");
    assert_eq!(created.context.observed_at, ts(300));
    assert_eq!(created.context.wait_released_at, Some(ts(300)));
    assert!(created.context.model_id.is_none());
    assert!(created.context.rate_limits.is_none());

    // A later full statusline write preserves the release stamp and still
    // floors first best-effort windows at `owner_started_at`.
    let statusline = AgentContext {
        model_id: Some("claude-4".to_owned()),
        rate_limits: Some(AgentRateLimits {
            windows: vec![RateLimitWindow {
                used_percentage: Some(40),
                resets_at: None,
                duration_mins: Some(300),
                observed_at: None,
                source: WindowSource::BestEffort,
                ..Default::default()
            }],
        }),
        ..AgentContext::new("kiro", ts(360))
    };
    write(
        &rt,
        "kiro",
        "fresh-session",
        &statusline,
        Some(ts(100)),
        false,
    )
    .unwrap();
    let merged = read_one(&rt, "kiro", "fresh-session").expect("sidecar after statusline");
    assert_eq!(merged.context.wait_released_at, Some(ts(300)));
    assert_eq!(merged.context.model_id.as_deref(), Some("claude-4"));
    assert_eq!(
        merged.context.rate_limits.unwrap().windows[0].observed_at,
        Some(ts(100))
    );

    // On an existing sidecar, `record_wait_release` changes only
    // `wait_released_at`, never touches `observed_at` or other fields, and
    // skips writes for equal or earlier stamps.
    let (_dir2, rt2) = runtime();
    let rich = AgentContext {
        model_id: Some("gpt-5".to_owned()),
        cost: Some(AgentCost {
            total_cost_usd: Some(2.5),
            ..Default::default()
        }),
        ..AgentContext::new("kiro", ts(100))
    };
    write(&rt2, "kiro", "existing", &rich, None, false).unwrap();
    let before = read_one(&rt2, "kiro", "existing").expect("pre-existing sidecar");

    assert!(record_wait_release(&rt2, "kiro", "existing", ts(300)).unwrap());
    let after = read_one(&rt2, "kiro", "existing").expect("updated sidecar");
    let mut expected = before.clone();
    expected.context.wait_released_at = Some(ts(300));
    assert_eq!(after, expected);

    let sidecar_path = path_for(&rt2, "kiro", "existing");
    let stamp_at_300 = crate::disk::parse_cache::FileStamp::from_metadata(
        &std::fs::metadata(&sidecar_path).unwrap(),
    );
    let bytes_at_300 = std::fs::read(&sidecar_path).unwrap();

    assert!(
        !record_wait_release(&rt2, "kiro", "existing", ts(250)).unwrap(),
        "an earlier release must not overwrite a newer stamp"
    );
    assert!(
        !record_wait_release(&rt2, "kiro", "existing", ts(300)).unwrap(),
        "an equal release must not rewrite the sidecar"
    );
    assert_eq!(
        crate::disk::parse_cache::FileStamp::from_metadata(
            &std::fs::metadata(&sidecar_path).unwrap()
        ),
        stamp_at_300
    );
    assert_eq!(std::fs::read(&sidecar_path).unwrap(), bytes_at_300);

    assert!(record_wait_release(&rt2, "kiro", "existing", ts(400)).unwrap());
    let advanced = read_one(&rt2, "kiro", "existing").expect("advanced sidecar");
    expected.context.wait_released_at = Some(ts(400));
    assert_eq!(advanced, expected);

    // Rule 3: release clears wait_observed_at in the same write, even when
    // wait_released_at is already at or after released_at.
    assert!(record_wait_observed(&rt2, "kiro", "existing", Some(ts(410)), ts(410)).unwrap());
    assert!(
        record_wait_release(&rt2, "kiro", "existing", ts(350)).unwrap(),
        "clearing wait_observed_at under an already-newer wait_released_at must still write"
    );
    let cleared = read_one(&rt2, "kiro", "existing").expect("sidecar after clear");
    assert_eq!(cleared.context.wait_observed_at, None);
    assert_eq!(cleared.context.wait_released_at, Some(ts(400)));
}

#[test]
fn wait_observed_at_omits_when_empty_and_decodes_older_records() {
    let legacy = serde_json::to_value(AgentContext::new("kiro", ts(100))).unwrap();
    assert!(
        legacy.get("wait_observed_at").is_none(),
        "empty wait_observed_at must be omitted from JSON"
    );
    let decoded: AgentContext = serde_json::from_value(legacy).unwrap();
    assert_eq!(decoded.wait_observed_at, None);

    let populated = AgentContext {
        wait_observed_at: Some(ts(250)),
        ..AgentContext::new("kiro", ts(250))
    };
    let wire = serde_json::to_value(&populated).unwrap();
    assert_eq!(
        serde_json::from_value::<AgentContext>(wire)
            .unwrap()
            .wait_observed_at,
        Some(ts(250))
    );
}

#[test]
fn record_wait_observed_sets_updates_noops_and_clears_without_touching_other_fields() {
    let (_dir, rt) = runtime();

    // Clearing a missing sidecar is a no-op and creates nothing.
    assert!(!record_wait_observed(&rt, "kiro", "fresh", None, ts(200)).unwrap());
    assert!(read_one(&rt, "kiro", "fresh").is_none());

    // Setting creates a minimal sidecar; repeating the same stamp is a byte-identical no-op.
    assert!(record_wait_observed(&rt, "kiro", "fresh", Some(ts(200)), ts(200)).unwrap());
    let created = read_one(&rt, "kiro", "fresh").expect("minimal sidecar written");
    assert_eq!(created.context.source, "kiro");
    assert_eq!(created.context.observed_at, ts(200));
    assert_eq!(created.context.wait_observed_at, Some(ts(200)));
    assert_eq!(created.context.wait_released_at, None);

    let path = path_for(&rt, "kiro", "fresh");
    let stamp =
        crate::disk::parse_cache::FileStamp::from_metadata(&std::fs::metadata(&path).unwrap());
    let bytes = std::fs::read(&path).unwrap();
    assert!(!record_wait_observed(&rt, "kiro", "fresh", Some(ts(200)), ts(210)).unwrap());
    assert_eq!(
        crate::disk::parse_cache::FileStamp::from_metadata(&std::fs::metadata(&path).unwrap()),
        stamp
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    // Updating changes only wait_observed_at on an existing rich sidecar.
    let (_dir2, rt2) = runtime();
    let rich = AgentContext {
        model_id: Some("gpt-5".to_owned()),
        wait_released_at: Some(ts(150)),
        ..AgentContext::new("kiro", ts(100))
    };
    let mut seed = AgentContextRecord::new("kiro", "existing", rich);
    seed.context.wait_released_at = Some(ts(150));
    write_record(&rt2, &seed).unwrap();
    let before = read_one(&rt2, "kiro", "existing").unwrap();

    // Rule 1 exception: a pass at or before wait_released_at leaves wait_observed_at
    // untouched (both via cache and locked write), and a later pass records it even
    // when the observation's own timestamp predates wait_released_at.
    let existing_path = path_for(&rt2, "kiro", "existing");
    let existing_stamp = crate::disk::parse_cache::FileStamp::from_metadata(
        &std::fs::metadata(&existing_path).unwrap(),
    );
    let existing_bytes = std::fs::read(&existing_path).unwrap();
    for pass_at in [ts(140), ts(150)] {
        assert!(
            !record_wait_observed(&rt2, "kiro", "existing", Some(ts(120)), pass_at).unwrap(),
            "pass at {pass_at} must not record wait_observed_at when wait_released_at is 150"
        );
    }
    assert_eq!(
        crate::disk::parse_cache::FileStamp::from_metadata(
            &std::fs::metadata(&existing_path).unwrap(),
        ),
        existing_stamp
    );
    assert_eq!(std::fs::read(&existing_path).unwrap(), existing_bytes);
    assert_eq!(read_one(&rt2, "kiro", "existing").unwrap(), before);

    assert!(record_wait_observed(&rt2, "kiro", "existing", Some(ts(120)), ts(151)).unwrap());
    let after_set = read_one(&rt2, "kiro", "existing").unwrap();
    let mut expected = before.clone();
    expected.context.wait_observed_at = Some(ts(120));
    assert_eq!(after_set, expected);

    // Clearing removes only wait_observed_at and leaves wait_released_at untouched.
    assert!(record_wait_observed(&rt2, "kiro", "existing", None, ts(160)).unwrap());
    let after_clear = read_one(&rt2, "kiro", "existing").unwrap();
    assert_eq!(after_clear, before);
    assert!(!record_wait_observed(&rt2, "kiro", "existing", None, ts(160)).unwrap());
}

#[test]
fn waiting_settle_release_clears_wait_observed_at_across_write_shapes() {
    let cases: [(&str, &str, TurnSettleOutcome, Timestamp, TimedSidecarWrite); 6] = [
        (
            "local_patch_clear",
            "droid",
            TurnSettleOutcome::NativeWait,
            ts(300),
            |rt, kind, id, at| {
                merge_local_context(
                    rt,
                    spec(kind),
                    id,
                    local_settle_refresh(FieldPatch::Clear),
                    at,
                )
                .unwrap();
            },
        ),
        (
            "whole_record_drop",
            "antigravity",
            TurnSettleOutcome::NativeWait,
            ts(310),
            |rt, kind, id, at| {
                write(rt, kind, id, &AgentContext::new(kind, at), None, false).unwrap();
            },
        ),
        (
            "local_patch_replaced_non_waiting",
            "codex",
            TurnSettleOutcome::PlanProposed,
            ts(320),
            |rt, kind, id, at| {
                let patch =
                    FieldPatch::Set(TurnSettle::new(ts(250), TurnSettleOutcome::Interrupted));
                merge_local_context(rt, spec(kind), id, local_settle_refresh(patch), at).unwrap();
            },
        ),
        (
            "observed_merge_replaced_non_waiting",
            "codex",
            TurnSettleOutcome::NativeWait,
            ts(330),
            |rt, kind, id, at| {
                merge_observed(
                    rt,
                    kind,
                    id,
                    AgentContext {
                        settle: Some(TurnSettle::new(ts(210), TurnSettleOutcome::Interrupted)),
                        ..AgentContext::new(kind, at)
                    },
                )
                .unwrap();
            },
        ),
        (
            "mod_reading_replaced_non_waiting",
            "claude",
            TurnSettleOutcome::NativeWait,
            ts(335),
            |rt, kind, id, at| {
                merge_mod_reading(
                    rt,
                    kind,
                    id,
                    AgentContext {
                        settle: Some(TurnSettle::new(ts(220), TurnSettleOutcome::Interrupted)),
                        ..AgentContext::new(kind, at)
                    },
                    None,
                )
                .unwrap();
            },
        ),
        (
            "custom_update_record_clear",
            "codex",
            TurnSettleOutcome::NativeWait,
            ts(340),
            |rt, kind, id, at| {
                update_record(rt, kind, id, at, |record, _| {
                    record.context.settle = None;
                    record.context.observed_at = at;
                    true
                })
                .unwrap();
            },
        ),
    ];

    let actual: Vec<(&str, Option<Timestamp>, Option<Timestamp>)> = cases
        .iter()
        .map(|&(name, kind, outcome, release_at, release)| {
            let (_dir, rt) = runtime();
            let waiting = local_settle_refresh(FieldPatch::Set(TurnSettle::new(ts(100), outcome)));
            merge_local_context(&rt, spec(kind), name, waiting, ts(100)).unwrap();
            assert!(record_wait_observed(&rt, kind, name, Some(ts(100)), ts(150)).unwrap());
            release(&rt, kind, name, release_at);
            let ctx = read_one(&rt, kind, name)
                .expect("sidecar record should exist")
                .context;
            (name, ctx.wait_released_at, ctx.wait_observed_at)
        })
        .collect();
    let expected: Vec<(&str, Option<Timestamp>, Option<Timestamp>)> = cases
        .iter()
        .map(|&(name, _, _, release_at, _)| (name, Some(release_at), None))
        .collect();
    assert_eq!(actual, expected);

    // Negative controls: refreshing a waiting settle in place or clearing a
    // non-waiting settle leaves wait_observed_at intact and stamps no release.
    let (_dir, rt) = runtime();
    let wait_1 = local_settle_refresh(FieldPatch::Set(TurnSettle::new(
        ts(100),
        TurnSettleOutcome::NativeWait,
    )));
    merge_local_context(&rt, spec("droid"), "in-place", wait_1, ts(100)).unwrap();
    assert!(record_wait_observed(&rt, "droid", "in-place", Some(ts(100)), ts(120)).unwrap());
    let wait_2 = local_settle_refresh(FieldPatch::Set(TurnSettle::new(
        ts(150),
        TurnSettleOutcome::NativeWait,
    )));
    merge_local_context(&rt, spec("droid"), "in-place", wait_2, ts(150)).unwrap();
    let refreshed = read_one(&rt, "droid", "in-place").unwrap().context;
    assert_eq!(refreshed.wait_released_at, None);
    assert_eq!(refreshed.wait_observed_at, Some(ts(100)));

    let complete = local_settle_refresh(FieldPatch::Set(TurnSettle::new(
        ts(100),
        TurnSettleOutcome::Complete,
    )));
    merge_local_context(&rt, spec("codex"), "non-wait", complete, ts(100)).unwrap();
    assert!(record_wait_observed(&rt, "codex", "non-wait", Some(ts(120)), ts(120)).unwrap());
    merge_local_context(
        &rt,
        spec("codex"),
        "non-wait",
        local_settle_refresh(FieldPatch::Clear),
        ts(200),
    )
    .unwrap();
    let cleared_non_wait = read_one(&rt, "codex", "non-wait").unwrap().context;
    assert_eq!(cleared_non_wait.wait_released_at, None);
    assert_eq!(cleared_non_wait.wait_observed_at, Some(ts(120)));
}

#[test]
fn later_writes_preserve_wait_observed_at_across_write_shapes() {
    let cases: [(&str, &str, TimedSidecarWrite); 6] = [
        ("whole_record_write", "kiro", |rt, kind, id, at| {
            let incoming = AgentContext {
                model_id: Some("claude-4".to_owned()),
                ..AgentContext::new(kind, at)
            };
            write(rt, kind, id, &incoming, None, false).unwrap();
        }),
        ("merge_local_context", "kiro", |rt, kind, id, at| {
            merge_local_context(
                rt,
                spec(kind),
                id,
                local_settle_refresh(FieldPatch::Clear),
                at,
            )
            .unwrap();
        }),
        ("merge_observed", "kiro", |rt, kind, id, at| {
            merge_observed(
                rt,
                kind,
                id,
                AgentContext {
                    session_name: Some("updated".to_owned()),
                    ..AgentContext::new(kind, at)
                },
            )
            .unwrap();
        }),
        ("merge_mod_reading", "claude", |rt, kind, id, at| {
            merge_mod_reading(
                rt,
                kind,
                id,
                AgentContext {
                    model_id: Some("claude-opus-4-6".to_owned()),
                    ..AgentContext::new(kind, at)
                },
                None,
            )
            .unwrap();
        }),
        ("merge_turn_error", "kiro", |rt, kind, id, _at| {
            merge_turn_error(
                rt,
                kind,
                id,
                turn_error(TurnErrorClass::Unknown, "err", 400),
            )
            .unwrap();
        }),
        ("merge_turn_opened_by", "kiro", |rt, kind, id, _at| {
            let opener = crate::ids::MessageId::parse("msg_0123456789abcdef").unwrap();
            merge_turn_opened_by(rt, kind, id, vec![opener]).unwrap();
        }),
    ];

    let actual: Vec<(&str, Option<Timestamp>)> = cases
        .iter()
        .map(|&(name, kind, follow_up)| {
            let (_dir, rt) = runtime();
            assert!(record_wait_observed(&rt, kind, name, Some(ts(300)), ts(300)).unwrap());
            follow_up(&rt, kind, name, ts(450));
            let observed = read_one(&rt, kind, name)
                .expect("sidecar record should exist")
                .context
                .wait_observed_at;
            (name, observed)
        })
        .collect();
    let expected: Vec<(&str, Option<Timestamp>)> = cases
        .iter()
        .map(|&(name, _, _)| (name, Some(ts(300))))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn merge_observed_replaces_reading_whole_and_rejects_strictly_older_timestamps() {
    use crate::agents::context::reading::{
        ContextReading, Occupancy, OccupancyMeasure, ReadingShapeMarker,
    };

    let (_dir, runtime) = runtime();
    let t = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();

    let mut first = AgentContext::new("pi", t(20));
    first.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::from_call(
            call_split(100, 10, 50, 20_000),
            t(20),
        ))
        .with_context_window(Some(200_000))
        .with_session_usage(Some(AgentSessionUsage {
            input_tokens: Some(500),
            ..AgentSessionUsage::default()
        })),
    );
    assert!(merge_observed(&runtime, "pi", "sess-order", first).unwrap());

    let mut older = AgentContext::new("pi", t(10));
    older.tokens = Some(AgentTokenUsage::from_reading(ContextReading::from_call(
        call_split(1, 1, 0, 5),
        t(10),
    )));
    assert!(!merge_observed(&runtime, "pi", "sess-order", older).unwrap());
    let stored = read_one(&runtime, "pi", "sess-order").unwrap();
    let tokens = stored.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading_shape(), Some(ReadingShapeMarker::Call));
    assert_eq!(tokens.reading_observed_at(), Some(t(20)));
    assert_eq!(
        tokens.reading().and_then(|r| r.occupancy_tokens()),
        Some(20_150)
    );

    let mut tie_occ_only = AgentContext::new("pi", t(20));
    tie_occ_only.tokens = Some(AgentTokenUsage::from_reading(
        ContextReading::occupancy_only(
            Occupancy::tokens(9_000),
            OccupancyMeasure::ProviderFigure,
            t(20),
        ),
    ));
    assert!(merge_observed(&runtime, "pi", "sess-order", tie_occ_only).unwrap());
    let after_tie = read_one(&runtime, "pi", "sess-order").unwrap();
    let tokens = after_tie.context.tokens.as_ref().unwrap();
    assert_eq!(
        tokens.reading_shape(),
        Some(ReadingShapeMarker::OccupancyProviderFigure)
    );
    assert_eq!(tokens.reading_tokens(), Some(9_000));
    assert_eq!(tokens.reading_call(), None);
    assert_eq!(tokens.reading_percent(), None);
    assert_eq!(tokens.context_window_size, Some(200_000));
    assert_eq!(
        tokens
            .session_usage
            .as_ref()
            .and_then(|session| session.input_tokens),
        Some(500)
    );

    let mut newer_call = AgentContext::new("pi", t(30));
    newer_call.tokens = Some(AgentTokenUsage::from_reading(ContextReading::from_call(
        call_split(50, 5, 0, 1_000),
        t(30),
    )));
    assert!(merge_observed(&runtime, "pi", "sess-order", newer_call).unwrap());
    let after_call = read_one(&runtime, "pi", "sess-order").unwrap();
    let tokens = after_call.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading_shape(), Some(ReadingShapeMarker::Call));
    assert_eq!(
        tokens.reading().and_then(|r| r.occupancy_tokens()),
        Some(1_050)
    );
    assert_eq!(tokens.reading_observed_at(), Some(t(30)));
}

#[test]
fn apply_observation_marks_provider_and_call_and_preserves_newer_hook_reading() {
    use crate::agents::context::reading::{
        ContextReading, Occupancy, OccupancyMeasure, ReadingShapeMarker,
    };

    let (_dir, runtime) = runtime();
    let t = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();

    for (kind, occ, split) in [
        ("antigravity", 14_383, call_split(2_052, 14, 0, 8_075)),
        ("copilot", 48_600, call_split(8_000, 900, 0, 40_000)),
    ] {
        let mut pushed = AgentContext::new(kind, t(20));
        pushed.tokens = Some(
            AgentTokenUsage::from_reading(ContextReading::provider_and_call(
                Occupancy::tokens(occ),
                split,
                t(20),
            ))
            .with_context_window(Some(1_000_000)),
        );
        write(&runtime, kind, "sess-pair", &pushed, None, false).unwrap();
        let stored = read_one(&runtime, kind, "sess-pair").unwrap();
        let tokens = stored.context.tokens.as_ref().unwrap();
        assert_eq!(
            tokens.reading_shape(),
            Some(ReadingShapeMarker::ProviderAndCall),
            "{kind}"
        );
        assert_eq!(tokens.reading_observed_at(), Some(t(20)), "{kind}");
        assert_eq!(
            tokens.reading(),
            Some(ContextReading::provider_and_call(
                Occupancy::tokens(occ),
                split,
                t(20),
            )),
            "{kind}"
        );
    }

    let mut hook_newer = AgentContext::new("antigravity", t(50));
    hook_newer.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::occupancy_only(
            Occupancy::tokens(55_000),
            OccupancyMeasure::ProviderFigure,
            t(50),
        ))
        .with_context_window(Some(1_000_000)),
    );
    assert!(merge_observed(&runtime, "antigravity", "sess-cross", hook_newer).unwrap());

    let mut push_older = AgentContext::new("antigravity", t(30));
    push_older.session_name = Some("older-push-name".to_owned());
    push_older.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::provider_and_call(
            Occupancy::tokens(10_000),
            call_split(1_000, 10, 0, 9_000),
            t(30),
        ))
        .with_context_window(Some(1_000_000)),
    );
    write(
        &runtime,
        "antigravity",
        "sess-cross",
        &push_older,
        None,
        false,
    )
    .unwrap();
    let stored = read_one(&runtime, "antigravity", "sess-cross").unwrap();
    assert_eq!(
        stored.context.session_name.as_deref(),
        Some("older-push-name")
    );
    let tokens = stored.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading_tokens(), Some(55_000));
    assert_eq!(tokens.reading_call(), None);
    assert_eq!(tokens.reading_observed_at(), Some(t(50)));
}

#[test]
fn rejected_older_observed_frame_leaves_sidecar_window_unchanged() {
    use crate::agents::context::reading::ContextReading;

    let (_dir, runtime) = runtime();
    let t = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();

    let mut newer = AgentContext::new("pi", t(20));
    newer.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::from_call(
            call_split(20_000, 100, 0, 80_000),
            t(20),
        ))
        .with_context_window(Some(200_000)),
    );
    assert!(merge_observed(&runtime, "pi", "sess-a1", newer).unwrap());

    let mut older = AgentContext::new("pi", t(10));
    older.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::from_call(
            call_split(2_000, 50, 0, 8_000),
            t(10),
        ))
        .with_context_window(Some(100_000)),
    );
    assert!(!merge_observed(&runtime, "pi", "sess-a1", older).unwrap());

    let stored = read_one(&runtime, "pi", "sess-a1").unwrap();
    let tokens = stored.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.context_window_size, Some(200_000));
    assert_eq!(
        tokens
            .reading()
            .and_then(|reading| reading.occupancy_tokens()),
        Some(100_000)
    );
    assert_eq!(tokens.reading_observed_at(), Some(t(20)));
    assert_eq!(stored.context.observed_at, t(20));
}

#[test]
fn attach_rest_certificates_loads_context_for_live_resting_roots() {
    let (_dir, rt) = runtime();
    let mut ctx = AgentContext::new("claude", ts(200));
    ctx.recorded_request_at = Some(ts(200));
    for id in ["idle", "success", "parked", "ended", "subagent"] {
        write_record(&rt, &AgentContextRecord::new("claude", id, ctx.clone())).unwrap();
    }

    let seed = |id: &str, status: AgentStatus| {
        AgentState::seed(
            crate::ids::AgentKind::new_unchecked("claude"),
            crate::ids::AgentSessionId::from(id),
            status,
            ts(100),
        )
    };
    let mut idle = seed("idle", AgentStatus::Idle);
    let mut success = seed("success", AgentStatus::Success);
    let mut parked = seed("parked", AgentStatus::Running);
    parked.phase = crate::agents::TurnPhase::Parked;
    let mut ended = seed("ended", AgentStatus::Idle);
    ended.ended_at = Some(ts(150));
    let mut subagent = seed("subagent", AgentStatus::Idle);
    subagent.parent_agent_id = Some("idle".into());

    attach_rest_certificates(
        &rt,
        [
            &mut idle,
            &mut success,
            &mut parked,
            &mut ended,
            &mut subagent,
        ],
    );

    for (label, row) in [("idle", &idle), ("success", &success), ("parked", &parked)] {
        assert_eq!(
            row.context
                .as_ref()
                .and_then(|context| context.recorded_request_at),
            Some(ts(200)),
            "{label}"
        );
        assert!(row.holds_open_turn(), "{label}");
        assert_eq!(
            row.effective_status(ts(250)),
            AgentStatus::Running,
            "{label}"
        );
    }
    assert!(ended.context.is_none());
    assert!(subagent.context.is_none());

    let cleared = AgentContext::new("claude", ts(300));
    write_record(&rt, &AgentContextRecord::new("claude", "success", cleared)).unwrap();
    attach_rest_certificates(&rt, std::iter::once(&mut success));
    assert_eq!(
        success
            .context
            .as_ref()
            .and_then(|context| context.recorded_request_at),
        None
    );
    assert!(!success.holds_open_turn());
}
