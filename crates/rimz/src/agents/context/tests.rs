use super::*;

#[test]
fn model_context_limits_key_follows_local_refreshes_and_survives_rich_writers() {
    let definition = crate::agents::spec_by_kind("codex").unwrap();
    let key = record::ModelContextLimitsKey {
        model: "gpt-6.1-sol".into(),
        catalog: None,
        config: None,
    };
    let mut record = record::AgentContextRecord::new("codex", "agent", AgentContext::default());
    record.apply_local_refresh(
        definition,
        crate::agents::LocalContextRefresh {
            model_context_limits_key: Some(key.clone()),
            context: LocalContextPatch {
                model_context_limits: FieldPatch::Set(ModelContextLimits {
                    model: key.model.clone(),
                    max_window: Some(872_000),
                    usable_percent: Some(95),
                    own_compact_limit: None,
                }),
                ..Default::default()
            },
            ..Default::default()
        },
        Timestamp::UNIX_EPOCH,
    );
    let local = record.model_context_limits_key.clone();
    record.apply_context_refresh("codex", "agent", AgentContext::default(), None, false);
    let rich = record.model_context_limits_key.clone();
    record.merge_observed("codex", AgentContext::default(), Timestamp::UNIX_EPOCH);
    assert_eq!(
        [local, rich, record.model_context_limits_key.clone()],
        [Some(key.clone()), Some(key.clone()), Some(key)]
    );
    record.apply_local_refresh(
        definition,
        crate::agents::LocalContextRefresh::default(),
        Timestamp::UNIX_EPOCH,
    );
    assert!(
        record.model_context_limits_key.is_none(),
        "every local refresh owns the gate state"
    );
    let wire = serde_json::to_value(&record).unwrap();
    assert!(wire.get("model_context_limits_key").is_none());
    assert!(
        serde_json::from_value::<record::AgentContextRecord>(wire)
            .unwrap()
            .model_context_limits_key
            .is_none()
    );
}

#[test]
fn model_context_limits_survive_context_writers_and_legacy_records() {
    let definition = crate::agents::spec_by_kind("codex").unwrap();
    let limits = ModelContextLimits {
        model: "gpt-6.1-sol".into(),
        max_window: Some(872_000),
        usable_percent: Some(95),
        own_compact_limit: Some(300_000),
    };
    let legacy = serde_json::to_value(AgentContext::default()).unwrap();
    assert!(legacy.get("model_context_limits").is_none());
    let context: AgentContext = serde_json::from_value(legacy).unwrap();
    let mut record = record::AgentContextRecord::new("codex", "agent", context);
    LocalContextPatch {
        model_context_limits: FieldPatch::Set(limits.clone()),
        ..Default::default()
    }
    .apply(&mut record.context, definition);
    assert_eq!(record.context.model_context_limits.as_ref(), Some(&limits));
    record.apply_context_refresh("codex", "agent", AgentContext::default(), None, false);
    assert_eq!(record.context.model_context_limits.as_ref(), Some(&limits));
    record.merge_observed("codex", AgentContext::default(), Timestamp::UNIX_EPOCH);
    assert_eq!(record.context.model_context_limits.as_ref(), Some(&limits));
    let wire = serde_json::to_value(&record).unwrap();
    assert_eq!(
        serde_json::from_value::<record::AgentContextRecord>(wire).unwrap(),
        record
    );
    LocalContextPatch {
        model_context_limits: FieldPatch::Clear,
        ..Default::default()
    }
    .apply(&mut record.context, definition);
    assert!(record.context.model_context_limits.is_none());
}

#[test]
fn cache_write_survives_each_context_writer() {
    let definition = crate::agents::spec_by_kind("claude").unwrap();
    let now = Timestamp::now();
    let mut record = record::AgentContextRecord::new("claude", "agent", AgentContext::default());
    LocalContextPatch {
        last_cache_write: FieldPatch::Set(CacheWriteRetention::OneHour),
        ..LocalContextPatch::default()
    }
    .apply(&mut record.context, definition);
    let local = record.context.last_cache_write;
    record.apply_context_refresh(
        "claude",
        "agent",
        AgentContext::new("claude", now),
        None,
        false,
    );
    let statusline = record.context.last_cache_write;
    record.merge_observed(
        "pi",
        AgentContext {
            last_cache_write: Some(CacheWriteRetention::FiveMinutes),
            ..AgentContext::default()
        },
        now,
    );
    record.merge_observed("pi", AgentContext::default(), now);
    assert_eq!(
        (local, statusline, record.context.last_cache_write),
        (
            Some(CacheWriteRetention::OneHour),
            Some(CacheWriteRetention::OneHour),
            Some(CacheWriteRetention::FiveMinutes),
        )
    );
}

#[test]
fn window_amount_wire_and_refill_preserve_the_limit() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let window: RateLimitWindow = serde_json::from_value(serde_json::json!({
        "used_percentage": 42,
        "amount": {"used": 42, "limit": 100},
        "duration_mins": 300,
        "resets_at": now
    }))
    .unwrap();
    let wire = serde_json::to_value(&window).unwrap();
    let projected = serde_json::to_value(window.projected_at(now)).unwrap();
    assert_eq!(
        (wire["amount"].clone(), projected["amount"].clone()),
        (
            serde_json::json!({"used": 42, "limit": 100}),
            serde_json::json!({"used": 0, "limit": 100})
        )
    );
    let legacy: RateLimitWindow = serde_json::from_value(serde_json::json!({
        "used_percentage": 42, "duration_mins": 300
    }))
    .unwrap();
    assert!(
        serde_json::to_value(legacy)
            .unwrap()
            .get("amount")
            .is_none()
    );
}

#[test]
fn window_amount_rejects_zero_limits() {
    assert!(
        serde_json::from_value::<RateLimitWindow>(serde_json::json!({
            "used_percentage": 42, "amount": {"used": 0, "limit": 0}
        }))
        .is_err()
    );
}

#[test]
fn window_amount_percentage_floors_until_the_cap_without_overflow() {
    let actual: Vec<_> = [
        (0, 100),
        (1, 3),
        (995, 1000),
        (1000, 1000),
        (1001, 1000),
        (u64::MAX - 1, u64::MAX),
        (u64::MAX, u64::MAX),
    ]
    .into_iter()
    .map(|(used, limit)| WindowAmount { used, limit }.used_percentage())
    .collect();
    assert_eq!(actual, [0, 33, 99, 100, 100, 99, 100]);
}

#[test]
fn field_patch_keeps_sets_and_clears_optional_values() {
    let mut value = Some("prior".to_owned());
    FieldPatch::Keep.apply(&mut value);
    assert_eq!(value.as_deref(), Some("prior"));
    FieldPatch::Set("next".to_owned()).apply(&mut value);
    assert_eq!(value.as_deref(), Some("next"));
    FieldPatch::Clear.apply(&mut value);
    assert_eq!(value, None);
}

#[test]
fn local_token_patches_preserve_established_and_replace_current_usage() {
    let definition = crate::agents::spec_by_kind("kimi").expect("Kimi definition is registered");
    let exact_window = definition.default_context_window.unwrap() - 1_000;
    let mut context = AgentContext::new("kimi", Timestamp::now());
    context.model_id = Some("kimi-k2.5".to_owned());
    let t0 = Timestamp::from_second(1_700_000_000).unwrap();
    let call_100 = reading::CallSplit::new(Some(100), None, None, None).unwrap();
    context.tokens = Some(
        AgentTokenUsage::from_reading(
            reading::ContextReading::from_call(call_100, t0).with_companion_percent(42.0),
        )
        .with_context_window(Some(exact_window))
        .with_session_usage(Some(AgentSessionUsage {
            input_tokens: Some(500),
            output_tokens: Some(20),
            ..AgentSessionUsage::default()
        })),
    );

    let no_occupancy_refresh: AgentTokenUsage = serde_json::from_value(serde_json::json!({
        "context_window_size": definition.default_context_window,
        "current_usage": {},
    }))
    .unwrap();
    LocalContextPatch {
        tokens: LocalTokenPatch::PreserveEstablished(Some(no_occupancy_refresh)),
        ..LocalContextPatch::default()
    }
    .apply(&mut context, definition);
    let preserved = context.tokens.as_ref().unwrap();
    assert_eq!(preserved.reading_percent(), Some(42));
    assert_eq!(preserved.context_window_size, Some(exact_window));

    LocalContextPatch {
        tokens: LocalTokenPatch::ReplaceCurrentPreservingSession(Some(
            AgentTokenUsage::from_call_split(Some(7), None, None, None)
                .with_observed_at(t0)
                .with_session_usage(Some(AgentSessionUsage {
                    input_tokens: Some(450),
                    output_tokens: Some(25),
                    ..AgentSessionUsage::default()
                })),
        )),
        ..LocalContextPatch::default()
    }
    .apply(&mut context, definition);
    let replaced = context.tokens.as_ref().unwrap();
    assert_eq!(replaced.context_window_size, Some(exact_window));
    assert_eq!(
        replaced.reading_call().and_then(|c| c.raw_fresh_input()),
        Some(7)
    );
    assert_eq!(
        replaced.session_usage.as_ref().unwrap().input_tokens,
        Some(500)
    );
    assert_eq!(
        replaced.session_usage.as_ref().unwrap().output_tokens,
        Some(25)
    );

    LocalContextPatch {
        model_id: FieldPatch::Set("gpt-next".to_owned()),
        tokens: LocalTokenPatch::ReplaceCurrentPreservingSession(None),
        ..LocalContextPatch::default()
    }
    .apply(&mut context, definition);
    let cleared = context.tokens.as_ref().unwrap();
    assert_eq!(cleared.context_window_size, None);
    assert_eq!(cleared.reading(), None);
    assert!(cleared.session_usage.is_some());

    let mut session_only = AgentContext {
        tokens: Some(
            AgentTokenUsage::from_reading(
                reading::ContextReading::occupancy_only(
                    reading::Occupancy::tokens(50_000),
                    reading::OccupancyMeasure::CallInput,
                    t0,
                )
                .with_companion_percent(25.0),
            )
            .with_context_window(Some(200_000)),
        ),
        ..AgentContext::default()
    };
    LocalContextPatch {
        tokens: LocalTokenPatch::PreserveEstablished(Some(
            AgentTokenUsage::default().with_session_usage(Some(AgentSessionUsage {
                input_tokens: Some(10),
                cache_read_input_tokens: Some(90),
                ..AgentSessionUsage::default()
            })),
        )),
        ..LocalContextPatch::default()
    }
    .apply(&mut session_only, definition);
    let merged = session_only.tokens.as_ref().unwrap();
    assert_eq!(merged.context_window_size, Some(200_000));
    assert_eq!(merged.reading_percent(), Some(25));
    assert_eq!(merged.reading_tokens(), Some(50_000));
    assert_eq!(
        merged
            .session_usage
            .as_ref()
            .and_then(AgentSessionUsage::cache_hit_percent),
        Some(90)
    );
}

#[test]
fn local_refresh_derives_monotonic_session_usage_from_spend_fold() {
    use crate::agents::{LocalContextRefresh, LocalSpendFold};

    let definition = crate::agents::spec_by_kind("antigravity").unwrap();
    let fold = |input, output, cache_write, cache_read| LocalSpendFold {
        input,
        output,
        cache_write,
        cache_read,
        ..LocalSpendFold::default()
    };
    let usage = |input, output, cache_write, cache_read| AgentSessionUsage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        cache_creation_input_tokens: Some(cache_write),
        cache_read_input_tokens: Some(cache_read),
        thinking_tokens: None,
    };
    let session_of = |record: &record::AgentContextRecord| {
        record
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.session_usage.clone())
    };
    let apply = |record: &mut record::AgentContextRecord,
                 tokens: LocalTokenPatch,
                 spend_fold: FieldPatch<LocalSpendFold>| {
        record.apply_local_refresh(
            definition,
            LocalContextRefresh {
                context: LocalContextPatch {
                    tokens,
                    ..LocalContextPatch::default()
                },
                spend_fold,
                ..LocalContextRefresh::default()
            },
            Timestamp::UNIX_EPOCH,
        );
    };

    let mut sequenced =
        record::AgentContextRecord::new("antigravity", "sess-1", AgentContext::default());
    apply(
        &mut sequenced,
        LocalTokenPatch::Keep,
        FieldPatch::Set(fold(120, 30, 20, 300)),
    );
    let after_set = session_of(&sequenced);
    apply(&mut sequenced, LocalTokenPatch::Keep, FieldPatch::Keep);
    let after_keep = session_of(&sequenced);
    apply(
        &mut sequenced,
        LocalTokenPatch::Keep,
        FieldPatch::Set(fold(40, 50, 10, 100)),
    );
    let after_shrink = session_of(&sequenced);
    apply(
        &mut sequenced,
        LocalTokenPatch::Keep,
        FieldPatch::Set(LocalSpendFold::default()),
    );
    let after_zero_reset = session_of(&sequenced);
    apply(&mut sequenced, LocalTokenPatch::Keep, FieldPatch::Clear);
    let after_clear = session_of(&sequenced);

    let mut empty =
        record::AgentContextRecord::new("antigravity", "sess-2", AgentContext::default());
    apply(&mut empty, LocalTokenPatch::Keep, FieldPatch::Keep);
    let absent_fold_tokens = empty.context.tokens.clone();
    apply(
        &mut empty,
        LocalTokenPatch::Keep,
        FieldPatch::Set(LocalSpendFold::default()),
    );
    let zero_fold_tokens = empty.context.tokens.clone();

    let adapter_session = AgentSessionUsage {
        input_tokens: Some(90),
        output_tokens: Some(15),
        cache_creation_input_tokens: Some(5),
        cache_read_input_tokens: Some(200),
        thinking_tokens: Some(7),
    };
    let mut foldless = record::AgentContextRecord::new(
        "droid",
        "sess-3",
        AgentContext {
            tokens: Some(
                AgentTokenUsage::default().with_session_usage(Some(adapter_session.clone())),
            ),
            ..AgentContext::default()
        },
    );
    apply(&mut foldless, LocalTokenPatch::Keep, FieldPatch::Keep);
    let foldless_after_keep = session_of(&foldless);

    let mut established = record::AgentContextRecord::new(
        "claude",
        "sess-4",
        AgentContext {
            tokens: Some(
                AgentTokenUsage::from_reading(
                    reading::ContextReading::occupancy_only(
                        reading::Occupancy::tokens(50_000),
                        reading::OccupancyMeasure::CallInput,
                        Timestamp::UNIX_EPOCH,
                    )
                    .with_companion_percent(25.0),
                )
                .with_context_window(Some(200_000)),
            ),
            ..AgentContext::default()
        },
    );
    apply(
        &mut established,
        LocalTokenPatch::Keep,
        FieldPatch::Set(fold(10, 0, 0, 90)),
    );
    let established_window = established.context.tokens.as_ref().map(|tokens| {
        (
            tokens.context_window_size,
            tokens.reading_percent(),
            tokens.reading_tokens(),
        )
    });
    let established_hit = session_of(&established).and_then(|session| session.cache_hit_percent());

    let mut preserved = record::AgentContextRecord::new(
        "codex",
        "sess-5",
        AgentContext {
            tokens: Some(
                AgentTokenUsage::default().with_session_usage(Some(usage(100, 20, 0, 400))),
            ),
            ..AgentContext::default()
        },
    );
    apply(
        &mut preserved,
        LocalTokenPatch::PreserveEstablished(Some(
            AgentTokenUsage::from_call_split(Some(15), None, None, Some(5))
                .with_context_window(Some(200_000)),
        )),
        FieldPatch::Set(LocalSpendFold::default()),
    );
    let preserved_session = session_of(&preserved);

    assert_eq!(
        (
            after_set,
            after_keep,
            after_shrink,
            after_zero_reset,
            after_clear,
            absent_fold_tokens,
            zero_fold_tokens,
            foldless_after_keep,
            established_window,
            established_hit,
            preserved_session,
        ),
        (
            Some(usage(120, 30, 20, 300)),
            Some(usage(120, 30, 20, 300)),
            Some(usage(120, 50, 20, 300)),
            Some(usage(120, 50, 20, 300)),
            Some(usage(120, 50, 20, 300)),
            None,
            None,
            Some(adapter_session),
            Some((Some(200_000), Some(25), Some(50_000))),
            Some(90),
            Some(usage(100, 20, 0, 400)),
        )
    );
}

#[test]
fn authoritative_current_clears_unestablished_tokens_but_preserves_a_real_gauge() {
    let definition = crate::agents::spec_by_kind("kiro").expect("Kiro definition is registered");
    let mut fresh = AgentContext::new("kiro", Timestamp::now());
    fresh.tokens = Some(
        serde_json::from_value(serde_json::json!({
            "current_usage": {},
        }))
        .unwrap(),
    );

    LocalContextPatch::authoritative_current().apply(&mut fresh, definition);
    assert_eq!(fresh.tokens, None);

    let established = AgentTokenUsage::from_percent(42);
    fresh.tokens = Some(established.clone());
    LocalContextPatch::authoritative_current().apply(&mut fresh, definition);
    assert_eq!(fresh.tokens, Some(established));
}

#[test]
fn preserve_established_keeps_live_gauge_and_window_on_no_occupancy_local_refresh() {
    let definition = crate::agents::spec_by_kind("grok").expect("Grok definition is registered");

    let mut established = AgentContext::new("grok", Timestamp::now());
    established.tokens = Some(
        AgentTokenUsage::from_reading(
            reading::ContextReading::occupancy_only(
                reading::Occupancy::tokens(20_345),
                reading::OccupancyMeasure::ProviderFigure,
                Timestamp::UNIX_EPOCH,
            )
            .with_companion_percent(8.0),
        )
        .with_context_window(Some(256_000))
        .with_session_usage(Some(AgentSessionUsage {
            input_tokens: Some(17_785),
            output_tokens: Some(30),
            cache_creation_input_tokens: Some(0),
            cache_read_input_tokens: Some(2_560),
            thinking_tokens: None,
        })),
    );
    LocalContextPatch {
        tokens: LocalTokenPatch::PreserveEstablished(Some(
            AgentTokenUsage::default()
                .with_context_window(Some(200_000))
                .with_session_usage(Some(AgentSessionUsage {
                    input_tokens: Some(20_000),
                    output_tokens: Some(50),
                    cache_creation_input_tokens: Some(500),
                    cache_read_input_tokens: Some(1_000),
                    thinking_tokens: Some(15),
                })),
        )),
        ..LocalContextPatch::default()
    }
    .apply(&mut established, definition);
    let tokens = established.tokens.as_ref().unwrap();
    assert_eq!(tokens.context_window_size, Some(256_000));
    assert_eq!(tokens.reading_percent(), Some(8));
    assert_eq!(tokens.reading_tokens(), Some(20_345));
    assert_eq!(
        tokens.session_usage,
        Some(AgentSessionUsage {
            input_tokens: Some(20_000),
            output_tokens: Some(50),
            cache_creation_input_tokens: Some(500),
            cache_read_input_tokens: Some(2_560),
            thinking_tokens: Some(15),
        })
    );

    let mut cold = AgentContext::new("grok", Timestamp::now());
    let local_reading = AgentTokenUsage::default()
        .with_context_window(Some(256_000))
        .with_session_usage(Some(AgentSessionUsage {
            input_tokens: Some(5_000),
            output_tokens: Some(20),
            ..AgentSessionUsage::default()
        }));
    LocalContextPatch {
        tokens: LocalTokenPatch::PreserveEstablished(Some(local_reading.clone())),
        ..LocalContextPatch::default()
    }
    .apply(&mut cold, definition);
    assert_eq!(cold.tokens, Some(local_reading));

    let mut session_only_prior = AgentContext::new("grok", Timestamp::now());
    session_only_prior.tokens = Some(
        AgentTokenUsage::default()
            .with_context_window(Some(128_000))
            .with_session_usage(Some(AgentSessionUsage {
                input_tokens: Some(5_000),
                output_tokens: Some(20),
                ..AgentSessionUsage::default()
            })),
    );
    LocalContextPatch {
        tokens: LocalTokenPatch::PreserveEstablished(Some(
            AgentTokenUsage::default()
                .with_context_window(Some(256_000))
                .with_session_usage(Some(AgentSessionUsage {
                    input_tokens: Some(4_000),
                    output_tokens: Some(45),
                    ..AgentSessionUsage::default()
                })),
        )),
        ..LocalContextPatch::default()
    }
    .apply(&mut session_only_prior, definition);
    let merged = session_only_prior.tokens.as_ref().unwrap();
    assert_eq!(merged.context_window_size, Some(256_000));
    assert_eq!(merged.reading(), None);
    assert_eq!(
        merged.session_usage.as_ref().unwrap().input_tokens,
        Some(5_000)
    );
    assert_eq!(
        merged.session_usage.as_ref().unwrap().output_tokens,
        Some(45)
    );

    let mut windowless_prior = AgentContext::new("grok", Timestamp::now());
    windowless_prior.tokens = Some(AgentTokenUsage::from_reading(
        reading::ContextReading::occupancy_only(
            reading::Occupancy::tokens(30_000),
            reading::OccupancyMeasure::ProviderFigure,
            Timestamp::UNIX_EPOCH,
        )
        .with_companion_percent(15.0),
    ));
    LocalContextPatch {
        tokens: LocalTokenPatch::PreserveEstablished(Some(
            AgentTokenUsage::default().with_context_window(Some(256_000)),
        )),
        ..LocalContextPatch::default()
    }
    .apply(&mut windowless_prior, definition);
    let filled = windowless_prior.tokens.as_ref().unwrap();
    assert_eq!(filled.context_window_size, Some(256_000));
    assert_eq!(filled.reading_percent(), Some(15));
    assert_eq!(filled.reading_tokens(), Some(30_000));
}

#[test]
fn percentage_clamp_rejects_non_finite_values_and_bounds_finite_values() {
    assert_eq!(clamp_pct(Some(f64::NAN)), None);
    assert_eq!(clamp_pct(Some(-1.0)), Some(0));
    assert_eq!(clamp_pct(Some(99.5)), Some(100));
    assert_eq!(clamp_pct(Some(101.0)), Some(100));
}

#[test]
fn cost_coverage_controls_additive_spend_and_wire_shape() {
    let session = AgentCost {
        total_cost_usd: Some(1.0),
        ..AgentCost::default()
    };
    assert!(session.coverage.contributes_to_live_spend());
    assert_eq!(
        serde_json::to_value(&session).unwrap(),
        serde_json::json!({"total_cost_usd": 1.0})
    );

    let current_usage = AgentCost {
        total_cost_usd: Some(1.0),
        coverage: CostCoverage::CurrentUsage,
        ..AgentCost::default()
    };
    assert!(!current_usage.coverage.contributes_to_live_spend());
    assert_eq!(
        serde_json::to_value(&current_usage).unwrap(),
        serde_json::json!({"total_cost_usd": 1.0, "coverage": "current_usage"})
    );

    let legacy_with_basis: AgentCost = serde_json::from_value(
        serde_json::json!({"total_cost_usd": 1.0, "basis": "locally_priced"}),
    )
    .unwrap();
    assert_eq!(legacy_with_basis.coverage, CostCoverage::Session);
}

fn window(used: Option<u8>) -> RateLimitWindow {
    RateLimitWindow {
        used_percentage: used,
        resets_at: None,
        duration_mins: Some(300),
        ..Default::default()
    }
}

#[test]
fn window_is_spent_only_at_the_cap() {
    assert!(window(Some(100)).is_spent());
    assert!(!window(Some(99)).is_spent());
    assert!(!window(Some(0)).is_spent());
    assert!(!window(None).is_spent());
}

#[test]
fn window_not_started_keys_on_reset_distance_above_the_floor() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let full = SignedDuration::from_secs(300 * 60);
    let started = |used, reset| RateLimitWindow {
        used_percentage: Some(used),
        resets_at: Some(reset),
        duration_mins: Some(300),
        ..Default::default()
    };

    assert!(started(1, now.checked_add(full).unwrap()).not_started(now));
    assert!(!started(2, now.checked_add(full).unwrap()).not_started(now));
    assert!(
        !started(1, now.checked_add(SignedDuration::from_secs(3600)).unwrap()).not_started(now)
    );
    assert!(!window(Some(0)).not_started(now));
}

#[test]
fn stamped_not_started_window_measures_from_observation_until_reset_passes() {
    let observed = Timestamp::from_second(2_000_000_000).unwrap();
    let full = SignedDuration::from_secs(300 * 60);
    let ten_mins = SignedDuration::from_mins(10);
    let fresh = RateLimitWindow {
        used_percentage: Some(1),
        resets_at: Some(observed + full),
        duration_mins: Some(300),
        observed_at: Some(observed),
        ..Default::default()
    };
    let started_at_read = RateLimitWindow {
        resets_at: Some(observed + SignedDuration::from_hours(4)),
        ..fresh.clone()
    };
    let unstamped_short = RateLimitWindow {
        used_percentage: Some(0),
        resets_at: Some(observed),
        duration_mins: Some(1),
        observed_at: None,
        ..Default::default()
    };
    let unstamped_full = RateLimitWindow {
        observed_at: None,
        ..fresh.clone()
    };

    assert_eq!(
        [
            fresh.not_started(observed + ten_mins),
            fresh.remaining_percentage(observed + ten_mins) == Some(100),
            fresh.not_started(observed + full),
            fresh.not_started(observed + full + SignedDuration::from_secs(1)),
            started_at_read.not_started(observed + ten_mins),
            unstamped_full.not_started(observed),
            unstamped_full.not_started(observed + ten_mins),
            unstamped_short.not_started(observed),
        ],
        [true, true, false, false, false, true, false, false]
    );
}

#[test]
fn fixed_period_windows_are_started_at_and_beyond_the_nominal_length() {
    let now = Timestamp::UNIX_EPOCH;
    let mut outcomes = Vec::new();
    for reset_mins in [43_200, 44_640] {
        for used in [0, 1] {
            let fixed = RateLimitWindow {
                used_percentage: Some(used),
                duration_mins: Some(43_200),
                resets_at: Some(now + SignedDuration::from_mins(reset_mins)),
                fixed_period: true,
                ..Default::default()
            };
            let sliding = RateLimitWindow {
                fixed_period: false,
                ..fixed.clone()
            };
            outcomes.push((
                fixed.not_started(now),
                fixed.remaining_percentage(now),
                fixed.pace(now).map(|reading| reading.elapsed_share),
                sliding.not_started(now),
                sliding.pace(now),
            ));
        }
    }
    assert_eq!(
        outcomes,
        [
            (false, Some(100), Some(0.0), true, None),
            (false, Some(99), Some(0.0), true, None),
            (false, Some(100), Some(0.0), true, None),
            (false, Some(99), Some(0.0), true, None),
        ]
    );
}

#[test]
fn fixed_period_projection_steps_from_the_old_reset() {
    let now = Timestamp::UNIX_EPOCH;
    let day = SignedDuration::from_hours(24);
    let projected = |mins, resets_at, fixed_period| {
        RateLimitWindow {
            used_percentage: Some(100),
            duration_mins: Some(mins),
            resets_at: Some(resets_at),
            fixed_period,
            ..Default::default()
        }
        .projected_at(now)
    };
    let month_reset = now - SignedDuration::from_secs(1);
    let month = projected(43_200, month_reset, true);
    assert!(month.fixed_period);
    assert!(!month.not_started(now));
    assert_eq!(month.used_percentage, Some(0));
    assert_eq!(
        [
            month.resets_at,
            projected(10_080, now - day * 8, true).resets_at,
            projected(10_080, now - day * 8, false).resets_at,
        ],
        [
            Some(month_reset + SignedDuration::from_mins(43_200)),
            Some(now + day * 6),
            Some(now + day * 7),
        ]
    );
}

#[test]
fn a_window_without_a_length_never_rolls_forward() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    for (duration_mins, fixed_period) in [(None, false), (Some(0), false), (Some(0), true)] {
        let window = RateLimitWindow {
            used_percentage: Some(40),
            duration_mins,
            resets_at: Some(now - SignedDuration::from_secs(60)),
            fixed_period,
            ..Default::default()
        };
        assert_eq!(window.clone().projected_at(now), window);
    }
}

#[test]
fn window_remaining_reads_full_before_the_clock_starts() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let reading = |used, resets_in: Option<i64>| RateLimitWindow {
        used_percentage: used,
        resets_at: resets_in.map(|secs| now + SignedDuration::from_secs(secs)),
        duration_mins: Some(300),
        ..Default::default()
    };

    assert_eq!(
        reading(Some(45), Some(3_600)).remaining_percentage(now),
        Some(55)
    );
    assert_eq!(
        reading(Some(1), Some(300 * 60)).remaining_percentage(now),
        Some(100)
    );
    assert!(reading(Some(1), Some(300 * 60)).clock_not_begun(now));
    assert_eq!(reading(Some(99), None).remaining_percentage(now), Some(100));
    assert!(reading(Some(99), None).clock_not_begun(now));
    let sub_cap = RateLimitWindow {
        scope: Some(RateLimitWindowScope {
            id: "fable".to_owned(),
            label: "Fable".to_owned(),
        }),
        ..reading(Some(31), None)
    };
    assert_eq!(sub_cap.remaining_percentage(now), Some(69));
    assert!(!sub_cap.clock_not_begun(now));
    assert_eq!(reading(Some(100), None).remaining_percentage(now), Some(0));
    assert!(!reading(Some(100), None).clock_not_begun(now));
    assert_eq!(reading(None, Some(3_600)).remaining_percentage(now), None);
    assert!(!reading(None, Some(300 * 60)).clock_not_begun(now));
    assert!(!reading(None, None).clock_not_begun(now));
    let undated = RateLimitWindow {
        used_percentage: Some(99),
        ..Default::default()
    };
    assert_eq!(undated.remaining_percentage(now), Some(1));
    assert!(!undated.clock_not_begun(now));
}

#[test]
fn scoped_window_identity_projection_and_wire_round_trip() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let scope = RateLimitWindowScope {
        id: "build_minutes".to_owned(),
        label: "bld".to_owned(),
    };
    let window = RateLimitWindow {
        scope: Some(scope.clone()),
        used_percentage: Some(40),
        resets_at: Some(now - SignedDuration::from_secs(1)),
        duration_mins: None,
        ..Default::default()
    };
    assert_eq!(
        window.key(),
        RateLimitWindowKey::Scope("build_minutes".to_owned())
    );
    assert_eq!(window.clone().projected_at(now), window);

    let encoded = serde_json::to_value(&window).unwrap();
    assert_eq!(encoded["scope"]["id"], "build_minutes");
    assert_eq!(encoded["scope"]["label"], "bld");
    assert!(encoded.get("share_pct").is_none());
    assert_eq!(
        serde_json::from_value::<RateLimitWindow>(encoded).unwrap(),
        window
    );
    assert_eq!(
        serde_json::from_value::<RateLimitWindow>(serde_json::json!({
            "used_percentage": 20,
            "duration_mins": 300
        }))
        .unwrap()
        .scope,
        None,
        "legacy duration-only windows remain wire-compatible"
    );
    let sub_cap = RateLimitWindow {
        duration_mins: Some(10_080),
        ..window
    };
    let mut encoded = serde_json::to_value(&sub_cap).unwrap();
    assert!(encoded.get("share_pct").is_none());
    encoded["share_pct"] = serde_json::json!(50);
    assert_eq!(
        serde_json::from_value::<RateLimitWindow>(encoded).unwrap(),
        sub_cap,
        "existing cache windows ignore the retired share field"
    );
    assert_eq!(
        sub_cap
            .clone()
            .projected_at(now - SignedDuration::from_secs(2)),
        sub_cap
    );
    assert_eq!(sub_cap.clone().projected_at(now), sub_cap);
    let parent = RateLimitWindow {
        scope: None,
        ..sub_cap
    };
    let projected = parent.projected_at(now);
    assert_eq!(projected.used_percentage, Some(0));
    assert_eq!(
        projected.resets_at,
        Some(now + SignedDuration::from_secs(10_080 * 60))
    );
}

#[test]
fn sub_cap_parent_matching() {
    let parent = RateLimitWindow {
        duration_mins: Some(10_080),
        ..Default::default()
    };
    let mut sub_cap = RateLimitWindow {
        scope: Some(RateLimitWindowScope {
            id: "model:fable".to_owned(),
            label: "Fable".to_owned(),
        }),
        duration_mins: parent.duration_mins,
        used_percentage: Some(58),
        ..Default::default()
    };
    assert!(sub_cap.sub_cap_of(&parent));
    assert!(!parent.sub_cap_of(&sub_cap));
    assert!(!sub_cap.sub_cap_of(&sub_cap));
    sub_cap.duration_mins = Some(300);
    assert!(!sub_cap.sub_cap_of(&parent));
    sub_cap.duration_mins = None;
    assert!(!sub_cap.sub_cap_of(&parent));
    assert!(!parent.sub_cap_of(&parent));
}

#[test]
fn scoped_reset_is_content_staleness_fallback_only_without_a_duration_clock() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let scoped = |reset| RateLimitWindow {
        scope: Some(RateLimitWindowScope {
            id: "deployments".to_owned(),
            label: "dep".to_owned(),
        }),
        used_percentage: Some(20),
        resets_at: Some(reset),
        ..Default::default()
    };
    assert!(
        AgentRateLimits {
            windows: vec![scoped(now - SignedDuration::from_secs(1))]
        }
        .content_stale_at(now)
    );

    let limits = AgentRateLimits {
        windows: vec![
            scoped(now - SignedDuration::from_secs(1)),
            RateLimitWindow {
                duration_mins: Some(300),
                resets_at: Some(now + SignedDuration::from_secs(60)),
                ..Default::default()
            },
        ],
    };
    assert!(
        !limits.content_stale_at(now),
        "a real duration clock remains the primary freshness signal"
    );
}

#[test]
fn current_usage_token_accounting() {
    assert_eq!(AgentTokenUsage::default().reading(), None);
    let tokens =
        AgentTokenUsage::from_call_split(Some(5_000), Some(100_000), Some(200_000), Some(9_999))
            .with_context_window(Some(1_000_000));
    assert_eq!(
        tokens.reading().and_then(|r| r.occupancy_tokens()),
        Some(305_000)
    );
    let scalar = AgentTokenUsage::from_tokens(42).with_context_window(Some(1_000_000));
    assert_eq!(
        scalar.reading().and_then(|r| r.occupancy_tokens()),
        Some(42)
    );
    assert_eq!(
        serde_json::to_value(&scalar).unwrap()["current_context_tokens"],
        42
    );
    assert_eq!(
        serde_json::from_value::<AgentTokenUsage>(serde_json::json!({}))
            .unwrap()
            .reading_tokens(),
        None
    );

    assert!(AgentCurrentUsage::default().is_zero());
    assert!(
        AgentCurrentUsage {
            input_tokens: Some(0),
            ..AgentCurrentUsage::default()
        }
        .is_zero()
    );
    assert!(
        !AgentCurrentUsage {
            cache_read_input_tokens: Some(1),
            ..AgentCurrentUsage::default()
        }
        .is_zero()
    );
}

#[test]
fn cache_hit_percent_rounds_and_classifies_health() {
    let usage = |input, cache_write, cache_read| AgentSessionUsage {
        input_tokens: Some(input),
        cache_creation_input_tokens: Some(cache_write),
        cache_read_input_tokens: Some(cache_read),
        ..AgentSessionUsage::default()
    };

    assert_eq!(AgentSessionUsage::default().cache_hit_percent(), None);
    assert_eq!(usage(1, 0, 2).cache_hit_percent(), Some(67));
    assert_eq!(usage(1, 0, 1).cache_hit_percent(), Some(50));
    assert_eq!(cache_hit_percent(u64::MAX, 0), Some(100));
    assert_eq!(
        usage(u64::MAX, u64::MAX, u64::MAX).cache_hit_percent(),
        Some(50),
        "wide input-side arithmetic remains bounded"
    );
    assert_eq!(CacheHealth::classify(69), CacheHealth::Alarm);
    assert_eq!(CacheHealth::classify(70), CacheHealth::Caution);
    assert_eq!(CacheHealth::classify(89), CacheHealth::Caution);
    assert_eq!(CacheHealth::classify(90), CacheHealth::Good);
}

#[test]
fn turn_error_class_round_trips_and_defaults_to_failed() {
    for (class, wire, label) in [
        (
            TurnErrorClass::PausedRateLimit,
            "paused_rate_limit",
            "You've hit your usage limit",
        ),
        (
            TurnErrorClass::PausedSpendLimit,
            "paused_spend_limit",
            "You've hit your monthly spend limit",
        ),
        (
            TurnErrorClass::PausedOverloaded,
            "paused_overloaded",
            "API Error: Overloaded",
        ),
        (
            TurnErrorClass::Unknown,
            "unknown",
            "turn ended with no final message",
        ),
        (TurnErrorClass::Failed, "failed", "API Error: Bad Request"),
    ] {
        let error = AgentTurnError {
            model: None,
            ended_turn: false,
            class,
            at: Timestamp::from_second(1_700_000_000).unwrap(),
            label: Some(label.to_owned()),
            refill_at: None,
        };
        let value = serde_json::to_value(&error).unwrap();
        assert_eq!(value["class"], wire);
        let back: AgentTurnError = serde_json::from_value(value).unwrap();
        assert_eq!(back, error);
    }

    let legacy: AgentTurnError = serde_json::from_value(serde_json::json!({
        "at": "2023-11-14T22:13:20Z",
        "label": "API Error: Server Error"
    }))
    .unwrap();
    assert_eq!(legacy.class, TurnErrorClass::Failed);
}

#[test]
fn turn_error_end_fact_is_optional_and_round_trips() {
    let legacy = serde_json::from_value::<AgentTurnError>(serde_json::json!({
        "at": "2023-11-14T22:13:20Z",
        "label": "API Error: Server Error"
    }));
    assert!(
        legacy.is_ok(),
        "older markers need no ended_turn key: {legacy:?}"
    );
    let mut error = legacy.unwrap();
    assert!(!error.ended_turn);
    for ended_turn in [false, true] {
        error.ended_turn = ended_turn;
        let value = serde_json::to_value(&error).unwrap();
        assert_eq!(
            value.get("ended_turn"),
            ended_turn.then_some(&serde_json::json!(true))
        );
        assert_eq!(
            serde_json::from_value::<AgentTurnError>(value).unwrap(),
            error
        );
    }
    assert_eq!(error.refill_at, None, "older markers need no refill_at key");
    for refill_at in [None, Some(Timestamp::from_second(1_700_003_600).unwrap())] {
        error.refill_at = refill_at;
        let value = serde_json::to_value(&error).unwrap();
        assert_eq!(
            value.get("refill_at"),
            refill_at
                .map(|refill| serde_json::json!(refill.to_string()))
                .as_ref()
        );
        assert_eq!(
            serde_json::from_value::<AgentTurnError>(value).unwrap(),
            error
        );
    }
}

#[test]
fn turn_error_label_classifier_maps_provider_labels() {
    for (label, class) in [
        (
            "You've hit your monthly spend limit.",
            TurnErrorClass::PausedSpendLimit,
        ),
        (
            "You've hit your session limit · resets 10:50am (UTC)",
            TurnErrorClass::PausedRateLimit,
        ),
        (
            "API Error: rate limit exceeded",
            TurnErrorClass::PausedRateLimit,
        ),
        ("API Error: Server Error", TurnErrorClass::PausedOverloaded),
        (
            "API Error: No response from API",
            TurnErrorClass::PausedOverloaded,
        ),
        (
            "API Error: Response stalled mid-stream. The response above may be incomplete.",
            TurnErrorClass::PausedOverloaded,
        ),
        (
            "API Error: request timed out",
            TurnErrorClass::PausedOverloaded,
        ),
        (
            "API Error: connection error",
            TurnErrorClass::PausedOverloaded,
        ),
        (
            "API Error: Connection closed mid-response. The response above may be incomplete.",
            TurnErrorClass::PausedOverloaded,
        ),
        (
            "API Error: connection closed",
            TurnErrorClass::PausedOverloaded,
        ),
        (
            "API Error: connection reset",
            TurnErrorClass::PausedOverloaded,
        ),
        (
            "API Error: connection lost",
            TurnErrorClass::PausedOverloaded,
        ),
        (
            "API Error: socket hang up",
            TurnErrorClass::PausedOverloaded,
        ),
        ("API Error: broken pipe", TurnErrorClass::PausedOverloaded),
        ("API Error: ECONNRESET", TurnErrorClass::PausedOverloaded),
        (
            "API Error: response ended mid-response",
            TurnErrorClass::PausedOverloaded,
        ),
        (
            "API Error: response ended mid-stream",
            TurnErrorClass::PausedOverloaded,
        ),
        (
            "Selected model is at capacity. Please try a different model.",
            TurnErrorClass::PausedOverloaded,
        ),
        (
            "unexpected status 503 Service Unavailable: Service Unavailable, url: https://chatgpt.com/backend-api/codex/responses, cf-ray: a20a1d2aca20f069-DFW, auth error: 503, auth error code: biscuit_baker_service_me_circuit_open",
            TurnErrorClass::PausedOverloaded,
        ),
        (
            "We're currently experiencing high demand, which may cause temporary errors.",
            TurnErrorClass::PausedOverloaded,
        ),
        ("unexpected status 429", TurnErrorClass::PausedRateLimit),
        ("unexpected status 400 Bad Request", TurnErrorClass::Failed),
        ("cf-ray a20a1d2aca20f069-503x", TurnErrorClass::Failed),
        (
            "fetched https://example.com/a in 512ms",
            TurnErrorClass::Failed,
        ),
        ("src/http.rs:512:    let x = 1;", TurnErrorClass::Failed),
        (
            "compacted 1200 tokens, http request ok, 540 remaining",
            TurnErrorClass::Failed,
        ),
        ("API Error: connection refused", TurnErrorClass::Failed),
        ("API Error: fetch failed", TurnErrorClass::Failed),
        ("API Error: invalid API key", TurnErrorClass::Failed),
        ("API Error: Bad Request", TurnErrorClass::Failed),
    ] {
        assert_eq!(
            TurnErrorClass::classify_label(Some(label)),
            class,
            "{label}"
        );
    }
    assert_eq!(TurnErrorClass::classify_label(None), TurnErrorClass::Failed);
}

#[test]
fn a_turn_error_marker_takes_the_adapter_verdict_over_the_text_rule() {
    use TurnErrorClass::{Failed, PausedOverloaded, PausedRateLimit, Unknown};

    let at = Timestamp::from_second(1_700_000_000).unwrap();
    for (label, verdict, class) in [
        (Some("API Error: Overloaded"), None, PausedOverloaded),
        (Some("API Error: Overloaded"), Some(Failed), Failed),
        (
            Some("invalid request"),
            Some(PausedRateLimit),
            PausedRateLimit,
        ),
        (None, None, Failed),
        (None, Some(Unknown), Unknown),
    ] {
        let label = label.map(str::to_owned);
        assert_eq!(
            AgentTurnError::classified(at, label.clone(), verdict),
            AgentTurnError {
                ended_turn: false,
                class,
                at,
                label,
                model: None,
                refill_at: None,
            },
            "{verdict:?}"
        );
    }
}

#[test]
fn console_usage_cap_matches_only_the_provider_pattern() {
    let cases = [
        (
            "REACHED YOUR SPECIFIED API USAGE LIMITS",
            TurnErrorClass::Failed,
        ),
        (
            "reached your specified org-wide_API\nusage limits",
            TurnErrorClass::Failed,
        ),
        ("reached your specifiedusage limits", TurnErrorClass::Failed),
        (
            "reached your specified API: usage limits",
            TurnErrorClass::PausedRateLimit,
        ),
        (
            "reached your specified API usage limit",
            TurnErrorClass::PausedRateLimit,
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(label, _)| TurnErrorClass::classify_label(Some(label)))
        .collect();
    assert_eq!(actual, cases.map(|(_, class)| class));
}

#[test]
fn an_http_status_counts_only_right_after_its_marker() {
    let cases = [
        ("status 503", TurnErrorClass::PausedOverloaded),
        ("error code: 429", TurnErrorClass::PausedRateLimit),
        ("panic at src/foo.rs:503", TurnErrorClass::Failed),
        ("https://gateway.example.com/500", TurnErrorClass::Failed),
        ("status after 429 tokens", TurnErrorClass::Failed),
        ("status 5030", TurnErrorClass::Failed),
        ("substatus 503", TurnErrorClass::Failed),
    ];
    for (label, class) in cases {
        assert_eq!(
            TurnErrorClass::classify_label(Some(label)),
            class,
            "{label}"
        );
    }
}

#[test]
fn turn_error_label_cap_trims_drops_blank_and_keeps_200_chars() {
    assert_eq!(cap_turn_error_label(""), None);
    assert_eq!(cap_turn_error_label(" \n\t "), None);
    assert_eq!(
        cap_turn_error_label("  API Error: Overloaded \n").as_deref(),
        Some("API Error: Overloaded")
    );
    let refusal = "Claude Fable 5.2 is not available on your plan. Switch models with /model to keep working.";
    assert_eq!(cap_turn_error_label(refusal).as_deref(), Some(refusal));
    let capped = cap_turn_error_label(&"é".repeat(300)).unwrap();
    assert_eq!(capped.chars().count(), 200);
}

#[test]
fn pace_reading_reads_burn_and_raw_elapsed_window_edges() {
    let secs = SignedDuration::from_secs;
    let pace_reading = |used, duration: SignedDuration, until_reset: SignedDuration| {
        RateLimitWindow {
            used_percentage: Some(used),
            duration_mins: Some((duration.as_secs() / 60) as u32),
            resets_at: Some(Timestamp::UNIX_EPOCH + until_reset),
            ..Default::default()
        }
        .pace(Timestamp::UNIX_EPOCH)
    };
    let reading = |used, duration, until_reset| {
        pace_reading(used, secs(duration), secs(until_reset)).expect("pace reading")
    };
    let assert_close = |actual: f64, expected: f64| {
        assert!(
            (actual - expected).abs() < 0.000_1,
            "expected {expected}, got {actual}"
        );
    };

    let five_hour = reading(50, 5 * 3_600, 4 * 3_600);
    assert_close(five_hour.ratio, 2.5);
    assert_close(five_hour.elapsed_share, 0.2);
    let seven_day = reading(50, 7 * 86_400, 6 * 86_400);
    assert_close(seven_day.ratio, 3.5);
    assert_close(seven_day.elapsed_share, 1.0 / 7.0);
    assert_close(reading(20, 5 * 3_600, 4 * 3_600).ratio, 1.0);
    assert_close(reading(0, 5 * 3_600, 4 * 3_600).ratio, 0.0);
    let floored = reading(10, 5 * 3_600, 5 * 3_600 - 60);
    assert_close(floored.ratio, 2.0);
    assert_close(floored.elapsed_share, 1.0 / 300.0);

    assert_eq!(pace_reading(50, secs(0), secs(0)), None);
    assert_eq!(pace_reading(50, secs(5 * 3_600), secs(5 * 3_600)), None);
    assert_eq!(
        pace_reading(50, secs(5 * 3_600), secs(5 * 3_600 + 60)),
        None
    );
    let overdue = pace_reading(40, secs(5 * 3_600), secs(-3_600)).expect("overdue pace");
    assert_close(overdue.ratio, 0.4);
    assert_close(overdue.elapsed_share, 1.0);
}

#[test]
fn window_pace_requires_all_fields_and_gates_the_floor() {
    let now = Timestamp::UNIX_EPOCH;
    let window = RateLimitWindow {
        used_percentage: Some(20),
        duration_mins: Some(300),
        resets_at: Some(now + SignedDuration::from_secs(17_100)),
        ..Default::default()
    };
    for missing in [
        RateLimitWindow {
            used_percentage: None,
            ..window.clone()
        },
        RateLimitWindow {
            duration_mins: None,
            ..window.clone()
        },
        RateLimitWindow {
            resets_at: None,
            ..window.clone()
        },
    ] {
        assert_eq!(missing.pace(now), None);
    }
    assert!(window.pace(now).unwrap().past_floor());
    assert!(
        !RateLimitWindow {
            resets_at: Some(now + SignedDuration::from_secs(17_101)),
            ..window
        }
        .pace(now)
        .unwrap()
        .past_floor()
    );
}

#[test]
fn a_turn_error_marker_keeps_the_model_it_landed_on_across_every_writer() {
    let definition = crate::agents::spec_by_kind("claude").unwrap();
    let marker = |at: i64| AgentTurnError {
        model: None,
        ended_turn: false,
        class: TurnErrorClass::PausedRateLimit,
        at: Timestamp::from_second(at).unwrap(),
        label: Some("You've hit your limit".to_owned()),
        refill_at: None,
    };
    let push = |model: &str, at: i64| AgentContext {
        model_id: Some(model.to_owned()),
        turn_error: Some(marker(at)),
        ..AgentContext::new("claude", Timestamp::from_second(at).unwrap())
    };
    let stamp = |record: &record::AgentContextRecord| {
        record
            .context
            .turn_error
            .as_ref()
            .and_then(|error| error.model.clone())
    };
    let mut record = record::AgentContextRecord::new("claude", "agent", AgentContext::default());

    record.apply_context_refresh(
        "claude",
        "agent",
        push("claude-fable-5-2", 100),
        None,
        false,
    );
    assert_eq!(stamp(&record).as_deref(), Some("claude-fable-5-2"));
    record.apply_context_refresh("claude", "agent", push("claude-opus-5-5", 100), None, false);
    assert_eq!(
        stamp(&record).as_deref(),
        Some("claude-fable-5-2"),
        "a statusline push carrying the same marker on a new model keeps its stamp"
    );
    record.merge_observed(
        "claude",
        push("claude-opus-5-5", 100),
        Timestamp::UNIX_EPOCH,
    );
    assert_eq!(stamp(&record).as_deref(), Some("claude-fable-5-2"));
    LocalContextPatch {
        turn_error: FieldPatch::Set(marker(100)),
        ..Default::default()
    }
    .apply(&mut record.context, definition);
    assert_eq!(stamp(&record).as_deref(), Some("claude-fable-5-2"));

    record.apply_context_refresh("claude", "agent", push("claude-opus-5-5", 200), None, false);
    assert_eq!(
        stamp(&record).as_deref(),
        Some("claude-opus-5-5"),
        "a later marker takes the model it landed on"
    );
    LocalContextPatch {
        model_id: FieldPatch::Set("claude-fable-5-5".to_owned()),
        turn_error: FieldPatch::Set(marker(300)),
        ..Default::default()
    }
    .apply(&mut record.context, definition);
    assert_eq!(stamp(&record).as_deref(), Some("claude-fable-5-5"));
}

#[test]
fn model_yields_to_rich_lets_statusline_own_the_model_once_pushed() {
    let agy = crate::agents::spec_by_kind("antigravity").unwrap();
    let droid = crate::agents::spec_by_kind("droid").unwrap();
    let t = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();
    let statusline = |model: &str, effort: &str, at: Timestamp| AgentContext {
        model_id: Some(model.to_owned()),
        model_display_name: Some(model.to_owned()),
        effort: Some(effort.to_owned()),
        ..AgentContext::new("antigravity", at)
    };
    let agy_refresh =
        |model: &str, effort: Option<&str>, usd: f64| crate::agents::LocalContextRefresh {
            context: LocalContextPatch {
                model_id: FieldPatch::Set(model.to_owned()),
                model_display_name: FieldPatch::Clear,
                effort: effort.map_or(FieldPatch::Clear, |e| FieldPatch::Set(e.to_owned())),
                cost: FieldPatch::Set(AgentCost {
                    total_cost_usd: Some(usd),
                    ..AgentCost::default()
                }),
                model_yields_to_rich: true,
                ..LocalContextPatch::default()
            },
            ..Default::default()
        };

    let mut pushed_first = record::AgentContextRecord::new(
        "antigravity",
        "sess-pushed",
        AgentContext::new("antigravity", t(0)),
    );
    pushed_first.apply_context_refresh(
        "antigravity",
        "sess-pushed",
        statusline("Gemini 4 Hydrogen", "high", t(10)),
        None,
        false,
    );
    assert_eq!(pushed_first.rich_observed_at, Some(t(10)));
    pushed_first.apply_context_refresh(
        "antigravity",
        "sess-pushed",
        statusline("Gemini 4 Hydrogen", "xhigh", t(15)),
        None,
        false,
    );
    assert_eq!(pushed_first.rich_observed_at, Some(t(15)));

    pushed_first.apply_local_refresh(agy, agy_refresh("gemini-4-neon", Some("low"), 0.25), t(20));
    let wire = serde_json::to_value(&pushed_first).unwrap();
    let mut reloaded: record::AgentContextRecord = serde_json::from_value(wire).unwrap();
    reloaded.apply_local_refresh(agy, agy_refresh("gemini-4-argon", None, 0.50), t(25));
    assert_eq!(
        (
            reloaded.rich_observed_at,
            reloaded.context.model_id.as_deref(),
            reloaded.context.model_display_name.as_deref(),
            reloaded.context.effort.as_deref(),
            reloaded
                .context
                .cost
                .as_ref()
                .and_then(|c| c.total_cost_usd),
        ),
        (
            Some(t(15)),
            Some("Gemini 4 Hydrogen"),
            Some("Gemini 4 Hydrogen"),
            Some("xhigh"),
            Some(0.50),
        ),
        "statusline owns model after any push while transcript cost still applies"
    );

    let mut local_first = record::AgentContextRecord::new(
        "antigravity",
        "sess-local",
        AgentContext::new("antigravity", t(0)),
    );
    local_first.apply_local_refresh(
        agy,
        agy_refresh("gemini-4-hydrogen", Some("high"), 0.10),
        t(5),
    );
    assert_eq!(
        (
            local_first.rich_observed_at,
            local_first.context.model_id.as_deref(),
            local_first.context.model_display_name.as_deref(),
            local_first.context.effort.as_deref(),
            local_first
                .context
                .cost
                .as_ref()
                .and_then(|c| c.total_cost_usd),
        ),
        (
            None,
            Some("gemini-4-hydrogen"),
            None,
            Some("high"),
            Some(0.10)
        ),
        "before any statusline push, transcript model and effort apply"
    );
    local_first.apply_context_refresh(
        "antigravity",
        "sess-local",
        statusline("Gemini 4 Neon", "medium", t(10)),
        None,
        false,
    );
    local_first.apply_local_refresh(
        agy,
        agy_refresh("gemini-4-hydrogen", Some("low"), 0.30),
        t(15),
    );
    assert_eq!(
        (
            local_first.context.model_id.as_deref(),
            local_first.context.model_display_name.as_deref(),
            local_first.context.effort.as_deref(),
            local_first
                .context
                .cost
                .as_ref()
                .and_then(|c| c.total_cost_usd),
        ),
        (
            Some("Gemini 4 Neon"),
            Some("Gemini 4 Neon"),
            Some("medium"),
            Some(0.30),
        ),
        "statusline push replaces earlier transcript model and owns it thereafter"
    );

    let mut other =
        record::AgentContextRecord::new("droid", "sess-droid", AgentContext::new("droid", t(0)));
    other.apply_context_refresh(
        "droid",
        "sess-droid",
        AgentContext {
            model_id: Some("old-model".to_owned()),
            model_display_name: Some("Old Model".to_owned()),
            effort: Some("low".to_owned()),
            ..AgentContext::new("droid", t(10))
        },
        None,
        false,
    );
    other.apply_local_refresh(
        droid,
        crate::agents::LocalContextRefresh {
            context: LocalContextPatch {
                model_id: FieldPatch::Set("new-model".to_owned()),
                model_display_name: FieldPatch::Clear,
                effort: FieldPatch::Set("high".to_owned()),
                ..LocalContextPatch::default()
            },
            ..Default::default()
        },
        t(20),
    );
    assert_eq!(
        (
            other.context.model_id.as_deref(),
            other.context.model_display_name.as_deref(),
            other.context.effort.as_deref(),
        ),
        (Some("new-model"), None, Some("high")),
        "other providers without model_yields_to_rich keep applying local model patches"
    );
}

#[test]
fn context_reading_constructors_enforce_r1_checked_sum_and_exact_percent() {
    use reading::{
        CallSplit, ContextReading, Occupancy, OccupancyMeasure, ReadingBasis, ReadingBody,
        ReadingShapeMarker, ReadingUpdate,
    };

    let t = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();

    assert_eq!(CallSplit::new(None, None, None, None), None);
    assert_eq!(CallSplit::new(None, None, None, Some(42)), None);
    assert_eq!(CallSplit::new(Some(0), Some(0), Some(0), Some(0)), None);
    assert_eq!(CallSplit::new(Some(0), Some(0), Some(0), Some(42)), None);
    assert_eq!(CallSplit::new(Some(u64::MAX), Some(1), None, None), None);
    assert_eq!(CallSplit::new(Some(u64::MAX), None, Some(1), None), None);

    let call = CallSplit::new(Some(2_052), Some(0), Some(8_075), Some(14)).unwrap();
    assert_eq!(call.input_tokens(), 10_127);
    assert_eq!(call.output(), 14);
    assert!(call.same_call(CallSplit::new(Some(2_052), None, Some(8_075), Some(14)).unwrap()));
    assert!(!call.same_call(CallSplit::new(Some(2_052), Some(0), Some(8_075), Some(15)).unwrap()));

    let agy = ContextReading::provider_and_call(Occupancy::tokens(14_383), call, t(10));
    assert_eq!(agy.occupancy_tokens(), Some(14_383));
    assert_eq!(agy.occupancy_percent(), None);
    assert_eq!(agy.call(), Some(call));
    assert_eq!(agy.measure(), OccupancyMeasure::ProviderFigure);
    assert!(!agy.can_join_call());
    assert!(agy.is_measured());
    assert_eq!(agy.shape_marker(), ReadingShapeMarker::ProviderAndCall);

    assert_eq!(Occupancy::percent(f64::NAN), None);
    assert_eq!(Occupancy::percent(f64::INFINITY), None);
    assert_eq!(Occupancy::percent(f64::NEG_INFINITY), None);
    let pct = Occupancy::percent(12.6).unwrap();
    assert_eq!(pct.as_percent(), Some(12.6));
    assert_eq!(pct.as_tokens(), None);
    assert_eq!(pct.rounded_percent(), Some(13));
    assert_eq!(Occupancy::percent(-4.0).unwrap().as_percent(), Some(0.0));
    assert_eq!(Occupancy::percent(140.0).unwrap().as_percent(), Some(100.0));

    let kiro = ContextReading::occupancy_only(pct, OccupancyMeasure::ProviderFigure, t(20));
    assert_eq!(kiro.occupancy_percent(), Some(12.6));
    assert_eq!(kiro.occupancy_tokens(), None);
    assert_eq!(kiro.call(), None);
    assert!(!kiro.can_join_call());
    assert_eq!(
        kiro.shape_marker(),
        ReadingShapeMarker::OccupancyProviderFigure
    );

    let qwen = ContextReading::occupancy_only(
        Occupancy::tokens(38_328),
        OccupancyMeasure::CallInput,
        t(25),
    );
    assert!(qwen.can_join_call());
    assert_eq!(qwen.shape_marker(), ReadingShapeMarker::OccupancyCallInput);

    let estimate = ContextReading::post_compaction_estimate(Occupancy::tokens(14_786), t(30));
    assert_eq!(estimate.basis(), ReadingBasis::PostCompactionEstimate);
    assert!(estimate.is_estimate());
    assert!(!estimate.is_measured());
    assert!(!estimate.can_join_call());
    assert_eq!(
        estimate.body(),
        ReadingBody::OccupancyOnly {
            occupancy: Occupancy::tokens(14_786),
            measure: OccupancyMeasure::ProviderFigure,
        }
    );

    let mut slot = None;
    let mut fence = None;
    assert_eq!(
        ReadingUpdate::Keep.apply(&mut slot, &mut fence),
        reading::ReadingUpdateOutcome::Unchanged
    );
    assert_eq!(
        ReadingUpdate::ClearAt(t(10)).apply(&mut slot, &mut fence),
        reading::ReadingUpdateOutcome::Applied
    );
    assert_eq!(fence, Some(t(10)));
    assert_eq!(
        ReadingUpdate::ClearAt(t(10)).apply(&mut slot, &mut fence),
        reading::ReadingUpdateOutcome::Unchanged
    );
    assert_eq!(
        ReadingUpdate::Replace(agy).apply(&mut slot, &mut fence),
        reading::ReadingUpdateOutcome::Applied
    );
    assert_eq!(slot, Some(agy));
    let stale_reading = ContextReading::occupancy_only(
        Occupancy::tokens(0),
        OccupancyMeasure::ProviderFigure,
        t(5),
    );
    assert_eq!(
        ReadingUpdate::Replace(stale_reading).apply(&mut slot, &mut fence),
        reading::ReadingUpdateOutcome::Rejected
    );
    assert_eq!(slot, Some(agy));
    let tie = ContextReading::occupancy_only(
        Occupancy::tokens(9_000),
        OccupancyMeasure::ProviderFigure,
        t(10),
    );
    assert_eq!(
        ReadingUpdate::Replace(tie).apply(&mut slot, &mut fence),
        reading::ReadingUpdateOutcome::Applied
    );
    assert_eq!(slot, Some(tie));
    assert_eq!(
        ReadingUpdate::Replace(tie).apply(&mut slot, &mut fence),
        reading::ReadingUpdateOutcome::Unchanged
    );
    assert_eq!(
        ReadingUpdate::ClearAt(t(9)).apply(&mut slot, &mut fence),
        reading::ReadingUpdateOutcome::Rejected
    );
    assert_eq!(slot, Some(tie));
    assert_eq!(
        ReadingUpdate::ClearAt(t(10)).apply(&mut slot, &mut fence),
        reading::ReadingUpdateOutcome::Applied
    );
    assert_eq!(slot, None);
    assert_eq!(fence, Some(t(10)));
}

#[test]
fn agent_token_usage_reading_round_trip_and_older_binary_compat() {
    use reading::{
        CallSplit, ContextReading, DecodedReading, Occupancy, OccupancyMeasure, ReadingShapeMarker,
        ReadingUpdate,
    };

    #[derive(serde::Deserialize, PartialEq, Debug)]
    struct LegacyTokenUsage {
        #[serde(default)]
        context_window_size: Option<u64>,
        #[serde(default)]
        used_percentage: Option<u8>,
        #[serde(default)]
        remaining_percentage: Option<u8>,
        #[serde(default)]
        current_context_tokens: Option<u64>,
        #[serde(default)]
        current_usage: Option<AgentCurrentUsage>,
        #[serde(default)]
        session_usage: Option<AgentSessionUsage>,
    }

    let t = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();
    let split = CallSplit::new(Some(2_052), Some(0), Some(8_075), Some(14)).unwrap();

    let mut agy = AgentTokenUsage::from_reading(ContextReading::provider_and_call(
        Occupancy::tokens(14_383),
        split,
        t(10),
    ));
    agy.context_window_size = Some(1_048_576);
    let wire = serde_json::to_value(&agy).unwrap();
    assert_eq!(wire["reading_shape"], "provider_and_call");
    assert_eq!(wire["current_context_tokens"], 14_383);
    assert_eq!(wire["reading_observed_at"], serde_json::json!(t(10)));
    assert!(wire.get("reading_is_estimate").is_none());
    let legacy_decoded: LegacyTokenUsage = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(legacy_decoded.current_context_tokens, Some(14_383));
    assert_eq!(legacy_decoded.current_usage, Some(split.to_current_usage()));
    assert_eq!(legacy_decoded.context_window_size, Some(1_048_576));
    let round_tripped: AgentTokenUsage = serde_json::from_value(wire).unwrap();
    assert_eq!(
        round_tripped.decode_reading(t(0)),
        DecodedReading {
            reading: Some(ContextReading::provider_and_call(
                Occupancy::tokens(14_383),
                split,
                t(10),
            )),
            unpaired_call: None,
        }
    );
    assert_eq!(
        round_tripped.reading().and_then(|r| r.occupancy_tokens()),
        Some(14_383)
    );

    let pct_usage = AgentTokenUsage::from_reading(ContextReading::occupancy_only(
        Occupancy::percent(12.6).unwrap(),
        OccupancyMeasure::ProviderFigure,
        t(20),
    ));
    let pct_wire = serde_json::to_value(&pct_usage).unwrap();
    assert_eq!(pct_wire["reading_shape"], "occupancy_provider_figure");
    assert_eq!(pct_wire["used_percentage"], 13);
    assert_eq!(pct_wire["used_percentage_exact"], 12.6);
    assert!(pct_wire.get("current_context_tokens").is_none());
    let pct_legacy: LegacyTokenUsage = serde_json::from_value(pct_wire.clone()).unwrap();
    assert_eq!(pct_legacy.used_percentage, Some(13));
    assert_eq!(pct_legacy.current_context_tokens, None);
    let pct_decoded: AgentTokenUsage = serde_json::from_value(pct_wire).unwrap();
    assert_eq!(
        pct_decoded.reading(),
        Some(ContextReading::occupancy_only(
            Occupancy::percent(12.6).unwrap(),
            OccupancyMeasure::ProviderFigure,
            t(20),
        ))
    );
    assert_eq!(
        pct_decoded.reading().and_then(|r| r.occupancy_tokens()),
        None
    );

    let est = AgentTokenUsage::from_reading(ContextReading::post_compaction_estimate(
        Occupancy::tokens(14_786),
        t(30),
    ));
    let est_wire = serde_json::to_value(&est).unwrap();
    assert_eq!(est_wire["reading_is_estimate"], true);
    let est_decoded: AgentTokenUsage = serde_json::from_value(est_wire).unwrap();
    assert_eq!(
        est_decoded.reading(),
        Some(ContextReading::post_compaction_estimate(
            Occupancy::tokens(14_786),
            t(30),
        ))
    );
    assert_eq!(
        est_decoded
            .reading()
            .filter(|r| r.is_measured())
            .and_then(|r| r.occupancy_tokens()),
        None
    );

    let mut ctx_with_est = AgentContext::new("claude", t(35));
    ctx_with_est.post_compaction_estimate = Some(AgentTokenUsage::from_reading(
        ContextReading::post_compaction_estimate(Occupancy::tokens(14_786), t(35)),
    ));
    assert_eq!(
        ctx_with_est.post_compaction_estimate_reading(),
        Some(ContextReading::post_compaction_estimate(
            Occupancy::tokens(14_786),
            t(35),
        ))
    );

    let unmarked_both: AgentTokenUsage = serde_json::from_value(serde_json::json!({
        "context_window_size": 1_048_576,
        "used_percentage": 1,
        "current_context_tokens": 14_383,
        "current_usage": {
            "input_tokens": 2_052,
            "output_tokens": 14,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 8_075
        }
    }))
    .unwrap();
    assert_eq!(
        unmarked_both.decode_reading(t(40)),
        DecodedReading {
            reading: Some(ContextReading::occupancy_only(
                Occupancy::tokens(14_383),
                OccupancyMeasure::CallInput,
                t(40),
            )),
            unpaired_call: Some(split),
        }
    );

    let unmarked_split: AgentTokenUsage = serde_json::from_value(serde_json::json!({
        "current_usage": {
            "input_tokens": 2_052,
            "output_tokens": 14,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 8_075
        }
    }))
    .unwrap();
    assert_eq!(
        unmarked_split.decode_reading(t(41)),
        DecodedReading {
            reading: Some(ContextReading::from_call(split, t(41))),
            unpaired_call: None,
        }
    );

    let unmarked_scalar: AgentTokenUsage = serde_json::from_value(serde_json::json!({
        "current_context_tokens": 38_328
    }))
    .unwrap();
    assert_eq!(
        unmarked_scalar.decode_reading(t(42)),
        DecodedReading {
            reading: Some(ContextReading::occupancy_only(
                Occupancy::tokens(38_328),
                OccupancyMeasure::CallInput,
                t(42),
            )),
            unpaired_call: None,
        }
    );

    let unmarked_pct: AgentTokenUsage = serde_json::from_value(serde_json::json!({
        "used_percentage": 42
    }))
    .unwrap();
    assert_eq!(
        unmarked_pct.decode_reading(t(43)),
        DecodedReading {
            reading: Some(ContextReading::occupancy_only(
                Occupancy::percent(42.0).unwrap(),
                OccupancyMeasure::ProviderFigure,
                t(43),
            )),
            unpaired_call: None,
        }
    );

    let empty_split: AgentTokenUsage = serde_json::from_value(serde_json::json!({
        "current_usage": {},
    }))
    .unwrap();
    assert_eq!(
        CallSplit::from_current_usage(&AgentCurrentUsage::default()),
        None
    );
    assert_eq!(empty_split.reading(), None);
    assert_eq!(empty_split.decode_reading(t(44)), DecodedReading::default());

    let output_only_usage = AgentCurrentUsage {
        output_tokens: Some(99),
        ..AgentCurrentUsage::default()
    };
    let output_only: AgentTokenUsage = serde_json::from_value(serde_json::json!({
        "current_usage": output_only_usage,
    }))
    .unwrap();
    assert_eq!(CallSplit::from_current_usage(&output_only_usage), None);
    assert_eq!(output_only.reading(), None);
    assert_eq!(output_only.decode_reading(t(45)), DecodedReading::default());

    let mut slot = agy.clone();
    assert_eq!(
        slot.apply_reading_update(ReadingUpdate::Keep, t(10)),
        reading::ReadingUpdateOutcome::Unchanged
    );
    assert_eq!(
        slot.apply_reading_update(
            ReadingUpdate::Replace(ContextReading::occupancy_only(
                Occupancy::tokens(1),
                OccupancyMeasure::ProviderFigure,
                t(5),
            )),
            t(10),
        ),
        reading::ReadingUpdateOutcome::Rejected
    );
    assert_eq!(
        slot.reading_shape(),
        Some(ReadingShapeMarker::ProviderAndCall)
    );
    assert_eq!(
        slot.apply_reading_update(
            ReadingUpdate::Replace(ContextReading::occupancy_only(
                Occupancy::tokens(9_000),
                OccupancyMeasure::ProviderFigure,
                t(10),
            )),
            t(10),
        ),
        reading::ReadingUpdateOutcome::Applied
    );
    assert_eq!(slot.reading_call(), None);
    assert_eq!(slot.reading_tokens(), Some(9_000));
    assert_eq!(slot.context_window_size, Some(1_048_576));
    assert_eq!(
        slot.apply_reading_update(ReadingUpdate::ClearAt(t(10)), t(10)),
        reading::ReadingUpdateOutcome::Applied
    );
    assert_eq!(slot.reading(), None);
    assert_eq!(slot.context_window_size, Some(1_048_576));
}

#[test]
fn provider_and_call_drops_all_zero_call_beside_positive_occupancy_for_antigravity_http_400_samples()
 {
    use reading::{CallSplit, ContextReading, Occupancy, OccupancyMeasure, ReadingShapeMarker};
    let t = |secs: i64| Timestamp::from_second(secs).unwrap();

    assert_eq!(CallSplit::new(Some(0), Some(0), Some(0), Some(0)), None);
    assert_eq!(CallSplit::new(Some(0), Some(0), Some(0), Some(15)), None);

    let agy = crate::agents::definition_by_kind("antigravity").unwrap();
    let cases = [
        (
            "antigravity/1.5.29/turn_error.json",
            4974u32,
            15_373u64,
            10_695u64,
            5274u32,
            5579u32,
            16_999u64,
        ),
        (
            "antigravity/1.5.29/denial_vs_interrupt.json",
            6248u32,
            15_568u64,
            10_943u64,
            6837u32,
            7141u32,
            17_199u64,
        ),
    ];
    for (
        rel_path,
        prior_offset,
        prior_occ,
        prior_split_input,
        err_working_offset,
        err_idle_offset,
        err_occ,
    ) in cases
    {
        let sample = crate::agents::samples::load_sample(
            &crate::agents::samples::corpus_dir().join(rel_path),
        )
        .unwrap();

        let mut prior_obs = agy
            .observe_context("antigravity", sample.statusline_at(prior_offset).unwrap())
            .unwrap();
        prior_obs.context.observed_at = t(10);
        prior_obs.context.set_reading_observed_at(t(10));
        let mut record = record::AgentContextRecord::new(
            "antigravity",
            prior_obs.agent_id.as_str(),
            AgentContext::new("antigravity", t(0)),
        );
        assert!(record.apply_observation(false, "antigravity", &prior_obs, None, |_| true));
        let prior_reading = record
            .context
            .tokens
            .as_ref()
            .and_then(AgentTokenUsage::reading)
            .unwrap();
        assert_eq!(prior_reading.occupancy_tokens(), Some(prior_occ));
        assert_eq!(
            prior_reading.call().map(CallSplit::input_tokens),
            Some(prior_split_input)
        );
        assert_eq!(
            prior_reading.shape_marker(),
            ReadingShapeMarker::ProviderAndCall
        );

        for (step_idx, offset) in [(20, err_working_offset), (30, err_idle_offset)] {
            let mut err_obs = agy
                .observe_context("antigravity", sample.statusline_at(offset).unwrap())
                .unwrap();
            err_obs.context.observed_at = t(step_idx);
            err_obs.context.set_reading_observed_at(t(step_idx));
            assert!(record.apply_observation(true, "antigravity", &err_obs, None, |_| true));
            let tokens = record.context.tokens.as_ref().unwrap();
            assert_eq!(tokens.reading_call(), None, "{rel_path}@{offset}");
            assert_eq!(
                tokens.reading_shape(),
                Some(ReadingShapeMarker::OccupancyProviderFigure),
                "{rel_path}@{offset}"
            );
            assert_eq!(
                tokens.reading(),
                Some(ContextReading::occupancy_only(
                    Occupancy::tokens(err_occ),
                    OccupancyMeasure::ProviderFigure,
                    t(step_idx),
                )),
                "{rel_path}@{offset}"
            );
        }
    }
}

#[test]
fn context_fill_floors_ratio_and_scopes_percentage_windows() {
    use reading::{
        CallSplit, ContextFill, ContextReading, Occupancy, OccupancyMeasure, ReadingBasis,
        RetiredReadings, join_context_readings,
    };

    let t = Timestamp::from_second(1_700_000_000).unwrap();
    let call = CallSplit::new(Some(10_000), Some(1_000), Some(42_700), Some(500)).unwrap();
    let mut ctx = AgentContext::new("codex", t);
    ctx.tokens = Some(AgentTokenUsage::from_reading(ContextReading::from_call(
        call, t,
    )));
    let usage = crate::agents::AgentUsageSummary::default();
    let joined =
        join_context_readings(Some(&ctx), &usage, RetiredReadings::default(), false).unwrap();

    let fill = ContextFill::from_joined(joined, Some(272_000), None, None).unwrap();
    assert_eq!(fill.basis(), ReadingBasis::Measured);
    assert!(fill.is_measured());
    assert!(!fill.is_estimate());
    assert_eq!(fill.tokens(), Some(53_700));
    assert_eq!(fill.window(), Some(272_000));
    assert_eq!(fill.display_percent(), Some(19));
    assert_eq!(fill.precise_percent(), fill.exact_percent());
    assert_eq!(fill.estimated_percent(), None);
    assert!((fill.exact_percent().unwrap() - (53_700.0 / 272_000.0 * 100.0)).abs() < 1e-9);
    assert_eq!(fill.call(), Some(call));
    assert!(fill.is_nonzero());

    let rebased_tokens = fill.rebased(200_000).unwrap();
    assert_eq!(rebased_tokens.window(), Some(200_000));
    assert_eq!(rebased_tokens.display_percent(), Some(26));
    assert_eq!(rebased_tokens.precise_percent(), Some(26.85));
    assert_eq!(fill.rebased(0), None);

    let no_window = ContextFill::from_joined(joined, None, Some(0), None).unwrap();
    assert_eq!(no_window.tokens(), Some(53_700));
    assert_eq!(no_window.window(), None);
    assert_eq!(no_window.exact_percent(), None);
    assert_eq!(no_window.display_percent(), None);
    assert_eq!(no_window.precise_percent(), None);

    let pct_only = ContextReading::occupancy_only(
        Occupancy::percent(42.9).unwrap(),
        OccupancyMeasure::ProviderFigure,
        t,
    );
    let mut pct_ctx = AgentContext::new("grok", t);
    pct_ctx.tokens = Some(AgentTokenUsage::from_reading(pct_only));
    let pct_joined =
        join_context_readings(Some(&pct_ctx), &usage, RetiredReadings::default(), false).unwrap();
    let windowless_pct =
        ContextFill::from_joined(pct_joined, None, Some(500_000), Some(200_000)).unwrap();
    assert_eq!(windowless_pct.tokens(), None);
    assert_eq!(windowless_pct.window(), None);
    assert_eq!(windowless_pct.exact_percent(), Some(42.9));
    assert_eq!(windowless_pct.display_percent(), Some(42));
    assert_eq!(windowless_pct.precise_percent(), Some(42.9));
    assert_eq!(windowless_pct.rebased(160_000), None);

    let paired_pct =
        ContextFill::from_joined(pct_joined, Some(200_000), Some(500_000), None).unwrap();
    assert_eq!(paired_pct.window(), Some(200_000));
    assert_eq!(paired_pct.display_percent(), Some(42));
    let rebased_pct = paired_pct.rebased(100_000).unwrap();
    assert_eq!(rebased_pct.window(), Some(100_000));
    assert_eq!(rebased_pct.display_percent(), Some(85));
    assert_eq!(rebased_pct.precise_percent(), Some(85.8));

    let durable_int_pct =
        crate::agents::AgentUsageSummary::from_percent(16).with_context_window(Some(500_000));
    let durable_joined =
        join_context_readings(None, &durable_int_pct, RetiredReadings::default(), false).unwrap();
    let durable_fill =
        ContextFill::from_joined(durable_joined, Some(1_000_000), Some(500_000), None).unwrap();
    assert_eq!(durable_fill.window(), Some(500_000));
    assert_eq!(durable_fill.display_percent(), Some(16));
    assert_eq!(durable_fill.precise_percent(), None);
    let rebased_int = durable_fill.rebased(400_000).unwrap();
    assert_eq!(rebased_int.display_percent(), Some(20));
    assert_eq!(rebased_int.precise_percent(), None);

    let estimate = ContextReading::post_compaction_estimate(Occupancy::tokens(51_000), t);
    let estimate_fill = ContextFill::from_reading(estimate, Some(200_000));
    assert!(estimate_fill.is_estimate());
    assert_eq!(estimate_fill.display_percent(), Some(25));
    assert_eq!(estimate_fill.exact_percent(), Some(25.5));
    assert_eq!(estimate_fill.precise_percent(), None);
    assert_eq!(estimate_fill.estimated_percent(), Some(25.5));

    let from_tokens = ContextFill::from_tokens(51_000, Some(200_000));
    assert_eq!(from_tokens.display_percent(), Some(25));
    assert_eq!(from_tokens.precise_percent(), Some(25.5));
    assert_eq!(
        ContextFill::from_tokens(51_000, None).display_percent(),
        None
    );

    let overflow_safe = ContextFill::from_reading(
        ContextReading::occupancy_only(
            Occupancy::tokens(u64::MAX),
            OccupancyMeasure::ProviderFigure,
            t,
        ),
        Some(u64::MAX),
    );
    assert_eq!(overflow_safe.display_percent(), Some(100));
    assert!(
        !ContextFill::from_reading(
            ContextReading::occupancy_only(
                Occupancy::tokens(0),
                OccupancyMeasure::ProviderFigure,
                t,
            ),
            Some(200_000),
        )
        .is_nonzero()
    );
}

#[test]
fn reading_update_clear_at_respects_reading_order_and_equal_time_rule() {
    use reading::{ContextReading, Occupancy, OccupancyMeasure, ReadingUpdate};

    let t1 = Timestamp::from_second(1_700_000_010).unwrap();
    let t2 = Timestamp::from_second(1_700_000_020).unwrap();
    let t3 = Timestamp::from_second(1_700_000_030).unwrap();
    let reading = ContextReading::occupancy_only(
        Occupancy::tokens(42_000),
        OccupancyMeasure::ProviderFigure,
        t2,
    );

    let mut older = Some(reading);
    let mut older_fence = Some(t2);
    assert_eq!(
        ReadingUpdate::ClearAt(t1).apply(&mut older, &mut older_fence),
        reading::ReadingUpdateOutcome::Rejected
    );
    assert_eq!(older, Some(reading));
    assert_eq!(older_fence, Some(t2));

    let mut equal = Some(reading);
    let mut equal_fence = Some(t2);
    assert_eq!(
        ReadingUpdate::ClearAt(t2).apply(&mut equal, &mut equal_fence),
        reading::ReadingUpdateOutcome::Applied
    );
    assert_eq!(equal, None);
    assert_eq!(equal_fence, Some(t2));

    let mut newer = Some(reading);
    let mut newer_fence = Some(t2);
    assert_eq!(
        ReadingUpdate::ClearAt(t3).apply(&mut newer, &mut newer_fence),
        reading::ReadingUpdateOutcome::Applied
    );
    assert_eq!(newer, None);
    assert_eq!(newer_fence, Some(t3));
}

#[test]
fn companion_percent_round_trips_additively_on_sidecar_rail() {
    use reading::{ContextReading, Occupancy, OccupancyMeasure};

    #[derive(serde::Deserialize)]
    struct LegacyTokenUsage {
        #[serde(default)]
        context_window_size: Option<u64>,
        #[serde(default)]
        used_percentage: Option<u8>,
        #[serde(default)]
        current_context_tokens: Option<u64>,
    }

    let t = Timestamp::from_second(1_700_000_000).unwrap();
    let reading = ContextReading::occupancy_only(
        Occupancy::tokens(70_000),
        OccupancyMeasure::ProviderFigure,
        t,
    )
    .with_companion_percent(70.5);
    let marked = AgentTokenUsage::from_reading(reading);
    let wire = serde_json::to_value(&marked).unwrap();
    assert_eq!(wire["reading_shape"], "occupancy_provider_figure");
    assert_eq!(wire["current_context_tokens"], 70_000);
    assert_eq!(wire["used_percentage"], 71);
    assert_eq!(wire["used_percentage_exact"], 70.5);
    assert!(wire.get("context_window_size").is_none());

    let legacy: LegacyTokenUsage = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(legacy.current_context_tokens, Some(70_000));
    assert_eq!(legacy.used_percentage, Some(71));
    assert_eq!(legacy.context_window_size, None);

    let decoded: AgentTokenUsage = serde_json::from_value(wire).unwrap();
    assert_eq!(decoded, marked);
    assert_eq!(decoded.decode_reading(t).reading, Some(reading));

    let trunk_windowless: AgentTokenUsage = serde_json::from_value(serde_json::json!({
        "current_context_tokens": 70_000,
        "used_percentage": 70,
    }))
    .unwrap();
    let trunk_reading = trunk_windowless.decode_reading(t).reading.unwrap();
    assert_eq!(trunk_reading.occupancy_tokens(), Some(70_000));
    assert_eq!(trunk_reading.companion_percent(), Some(70.0));

    let trunk_windowed: AgentTokenUsage = serde_json::from_value(serde_json::json!({
        "current_context_tokens": 70_000,
        "used_percentage": 70,
        "context_window_size": 200_000,
    }))
    .unwrap();
    assert_eq!(
        trunk_windowed
            .decode_reading(t)
            .reading
            .unwrap()
            .companion_percent(),
        None
    );
}

#[test]
fn sidecar_clear_keeps_time_fence_and_decodes_as_no_reading() {
    use reading::{ContextReading, DecodedReading, Occupancy, OccupancyMeasure, ReadingUpdate};
    use record::AgentContextRecord;

    let t = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();
    let reading_10 = ContextReading::occupancy_only(
        Occupancy::tokens(40_000),
        OccupancyMeasure::ProviderFigure,
        t(10),
    );
    let reading_20 = ContextReading::occupancy_only(
        Occupancy::tokens(25_000),
        OccupancyMeasure::ProviderFigure,
        t(20),
    );

    let mut usage = AgentTokenUsage::from_reading(reading_10);
    assert_eq!(
        usage.apply_reading_update(ReadingUpdate::ClearAt(t(30)), t(10)),
        reading::ReadingUpdateOutcome::Applied
    );
    assert_eq!(usage.reading(), None);
    assert_eq!(usage.decode_reading(t(30)), DecodedReading::default());
    assert_eq!(usage.reading_observed_at(), Some(t(30)));
    assert_eq!(
        usage.apply_reading_update(ReadingUpdate::Replace(reading_20), t(30)),
        reading::ReadingUpdateOutcome::Rejected
    );
    assert_eq!(usage.reading(), None);
    assert_eq!(usage.reading_observed_at(), Some(t(30)));

    let mut rec =
        AgentContextRecord::new("claude", "sess-fence", AgentContext::new("claude", t(10)));
    let mut push_10 = AgentContext::new("claude", t(10));
    push_10.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::occupancy_only(
            Occupancy::tokens(40_000),
            OccupancyMeasure::CallInput,
            t(10),
        ))
        .with_context_window(Some(200_000)),
    );
    assert!(rec.apply_context_refresh("claude", "sess-fence", push_10, None, false));

    let mut mod_clear_30 = AgentContext::new("claude", t(30));
    mod_clear_30.tokens = Some(AgentTokenUsage::cleared(t(30)).with_context_window(Some(200_000)));
    assert!(rec.merge_mod_reading("claude", mod_clear_30, None));
    assert_eq!(
        rec.context
            .tokens
            .as_ref()
            .and_then(AgentTokenUsage::reading),
        None
    );

    let mut delayed_20 = AgentContext::new("claude", t(20));
    delayed_20.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::occupancy_only(
            Occupancy::tokens(25_000),
            OccupancyMeasure::CallInput,
            t(20),
        ))
        .with_context_window(Some(200_000)),
    );
    assert!(!rec.merge_observed("claude", delayed_20, t(20)));
    assert_eq!(
        rec.context
            .tokens
            .as_ref()
            .and_then(AgentTokenUsage::reading),
        None
    );
    assert_eq!(
        rec.context
            .tokens
            .as_ref()
            .and_then(AgentTokenUsage::reading_observed_at),
        Some(t(30))
    );
}

#[test]
fn equal_timestamp_marked_push_over_unmarked_record_keeps_marked_reading() {
    use reading::{CallSplit, ContextReading, ReadingShapeMarker};
    use record::AgentContextRecord;

    let t = Timestamp::from_second(1_700_000_020).unwrap();
    let split = AgentCurrentUsage {
        input_tokens: Some(5_000),
        output_tokens: Some(120),
        cache_creation_input_tokens: Some(0),
        cache_read_input_tokens: Some(15_000),
    };
    let mut stored_ctx = AgentContext::new("claude", t);
    stored_ctx.tokens = Some(
        serde_json::from_value(serde_json::json!({
            "context_window_size": 200_000,
            "used_percentage": 10,
            "current_usage": split,
            "reading_observed_at": t,
        }))
        .unwrap(),
    );
    let mut record = AgentContextRecord::new("claude", "sess-a3", stored_ctx);
    record.rich_observed_at = Some(t);

    let mut incoming = AgentContext::new("claude", t);
    incoming.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::from_call(
            CallSplit::from_current_usage(&split).unwrap(),
            t,
        ))
        .with_context_window(Some(200_000)),
    );
    assert!(record.apply_context_refresh("claude", "sess-a3", incoming, None, false));
    let tokens = record.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading_shape(), Some(ReadingShapeMarker::Call));
    assert_eq!(tokens.reading_percent(), None);
    assert_eq!(tokens.reading_observed_at(), Some(t));
}

#[test]
fn all_zero_split_with_positive_total_is_measured_outside_compaction_on_both_rails() {
    use reading::{
        ContextReading, Occupancy, OccupancyMeasure, RetiredReadings, join_context_readings,
    };

    let t = Timestamp::UNIX_EPOCH;
    let sidecar_reading = ContextReading::occupancy_only(
        Occupancy::tokens(19_359),
        OccupancyMeasure::ProviderFigure,
        t,
    );
    assert!(sidecar_reading.is_measured());

    let usage: crate::agents::AgentUsageSummary = serde_json::from_value(serde_json::json!({
        "total_tokens": 19_359,
        "fresh_input_tokens": 0,
        "cache_read_input_tokens": 0,
        "cache_write_input_tokens": 0,
        "output_tokens": 0,
    }))
    .unwrap();
    assert_eq!(usage.reading(), Some(sidecar_reading));

    let joined_gap = join_context_readings(None, &usage, RetiredReadings::default(), true)
        .expect("gap estimate");
    assert!(!joined_gap.is_measured());
    assert_eq!(joined_gap.occupancy_tokens(), Some(19_359));

    let explicit_estimate: crate::agents::AgentUsageSummary =
        serde_json::from_value(serde_json::json!({
            "total_tokens": 19_359,
            "fresh_input_tokens": 0,
            "cache_read_input_tokens": 0,
            "cache_write_input_tokens": 0,
            "output_tokens": 0,
            "reading_is_estimate": true,
        }))
        .unwrap();
    assert_eq!(
        explicit_estimate.reading(),
        Some(ContextReading::post_compaction_estimate(
            Occupancy::tokens(19_359),
            t,
        ))
    );
}

#[test]
fn a_retired_estimate_in_the_sidecar_tokens_stays_out_of_the_join() {
    use reading::{
        ContextReading, Occupancy, RetiredReading, RetiredReadings, join_context_readings,
    };

    let t = Timestamp::UNIX_EPOCH;
    let mut context = AgentContext::new("codex", t);
    context.tokens = Some(AgentTokenUsage::from_reading(
        ContextReading::post_compaction_estimate(Occupancy::tokens(25_000), t),
    ));
    let joined = |retired| {
        let retired = RetiredReading::from_occupancy_tokens(retired).unwrap();
        join_context_readings(
            Some(&context),
            &crate::agents::AgentUsageSummary::default(),
            RetiredReadings::from_one(retired),
            true,
        )
        .and_then(|joined| joined.occupancy_tokens())
    };
    assert_eq!([25_000, 90_000].map(joined), [None, Some(25_000)]);
}

#[test]
fn explicit_clear_advances_fence_and_rejects_stale_across_sidecar_ingress() {
    use reading::{CallSplit, ContextReading};
    use record::AgentContextRecord;

    let t = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();
    let call_10 = CallSplit::new(Some(4_000), Some(0), Some(16_000), Some(200)).unwrap();
    let reading_10 = ContextReading::from_call(call_10, t(10));
    let session = AgentSessionUsage {
        input_tokens: Some(4_000),
        output_tokens: Some(200),
        ..AgentSessionUsage::default()
    };

    let mut rec =
        AgentContextRecord::new("claude", "sess-clear", AgentContext::new("claude", t(10)));
    let mut initial = AgentContext::new("claude", t(10));
    initial.tokens = Some(
        AgentTokenUsage::from_reading(reading_10)
            .with_context_window(Some(200_000))
            .with_session_usage(Some(session.clone())),
    );
    assert!(rec.apply_context_refresh("claude", "sess-clear", initial, None, false));

    let mut hook_clear = AgentContext::new("claude", t(30));
    hook_clear.tokens = Some(AgentTokenUsage::cleared(t(30)).with_context_window(Some(200_000)));
    assert!(rec.merge_observed("claude", hook_clear, t(30)));
    let after_hook_clear = rec.context.tokens.as_ref().unwrap();
    assert_eq!(after_hook_clear.reading(), None);
    assert_eq!(after_hook_clear.reading_observed_at(), Some(t(30)));
    assert_eq!(after_hook_clear.context_window_size, Some(200_000));
    assert_eq!(after_hook_clear.session_usage, Some(session.clone()));

    let mut delayed_push = AgentContext::new("claude", t(20));
    delayed_push.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::from_call(call_10, t(20)))
            .with_context_window(Some(200_000)),
    );
    assert!(rec.apply_context_refresh("claude", "sess-clear", delayed_push, None, false));
    assert_eq!(
        rec.context
            .tokens
            .as_ref()
            .and_then(AgentTokenUsage::reading),
        None
    );
    assert_eq!(
        rec.context
            .tokens
            .as_ref()
            .and_then(AgentTokenUsage::reading_observed_at),
        Some(t(30))
    );

    let mut fresh_push = AgentContext::new("claude", t(40));
    fresh_push.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::from_call(call_10, t(40)))
            .with_context_window(Some(200_000)),
    );
    assert!(rec.apply_context_refresh("claude", "sess-clear", fresh_push, None, false));
    assert!(
        rec.context
            .tokens
            .as_ref()
            .and_then(AgentTokenUsage::reading)
            .is_some()
    );

    let mut stale_clear = AgentContext::new("claude", t(35));
    stale_clear.tokens = Some(AgentTokenUsage::cleared(t(35)));
    assert!(!rec.merge_observed("claude", stale_clear, t(35)));
    assert_eq!(
        rec.context
            .tokens
            .as_ref()
            .and_then(AgentTokenUsage::reading_observed_at),
        Some(t(40))
    );

    let spec = crate::agents::spec_by_kind("claude").unwrap();
    let local_clear = LocalContextRefresh {
        context: LocalContextPatch {
            tokens: LocalTokenPatch::PreserveEstablished(Some(AgentTokenUsage::cleared(t(50)))),
            ..LocalContextPatch::default()
        },
        ..LocalContextRefresh::default()
    };
    assert!(rec.apply_local_refresh(spec, local_clear, t(50)));
    let after_local_clear = rec.context.tokens.as_ref().unwrap();
    assert_eq!(after_local_clear.reading(), None);
    assert_eq!(after_local_clear.reading_observed_at(), Some(t(50)));
    assert_eq!(after_local_clear.context_window_size, Some(200_000));
    assert_eq!(after_local_clear.session_usage, Some(session));
}

#[test]
fn marked_measured_zero_occupancy_survives_preserve_established_local_refresh() {
    use reading::{CallSplit, ContextReading, Occupancy, OccupancyMeasure};
    use record::AgentContextRecord;

    let t = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();
    let prior_call = CallSplit::new(Some(8_000), Some(0), Some(12_000), Some(150)).unwrap();
    let zero_reading = ContextReading::occupancy_only(
        Occupancy::tokens(0),
        OccupancyMeasure::ProviderFigure,
        t(20),
    );

    let mut rec =
        AgentContextRecord::new("claude", "sess-zero", AgentContext::new("claude", t(10)));
    let mut initial = AgentContext::new("claude", t(10));
    initial.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::from_call(prior_call, t(10)))
            .with_context_window(Some(200_000)),
    );
    assert!(rec.apply_context_refresh("claude", "sess-zero", initial, None, false));

    let spec = crate::agents::spec_by_kind("claude").unwrap();
    let refresh = LocalContextRefresh {
        context: LocalContextPatch {
            tokens: LocalTokenPatch::PreserveEstablished(Some(
                AgentTokenUsage::from_reading(zero_reading).with_context_window(Some(200_000)),
            )),
            ..LocalContextPatch::default()
        },
        ..LocalContextRefresh::default()
    };
    assert!(rec.apply_local_refresh(spec, refresh, t(20)));
    assert_eq!(
        rec.context
            .tokens
            .as_ref()
            .and_then(AgentTokenUsage::reading),
        Some(zero_reading)
    );
}

#[test]
fn context_reading_shape_for_channel_routes_every_channel() {
    use reading::{ChannelReadingShape, ContextReadingShape, OccupancyMeasure, ReadingChannel};

    let shape = ContextReadingShape::PerChannel {
        push: ChannelReadingShape::ProviderAndCall {
            occupancy_only_measure: OccupancyMeasure::ProviderFigure,
        },
        hook_observed: ChannelReadingShape::OccupancyOnly(OccupancyMeasure::CallInput),
        mod_report: ChannelReadingShape::ProviderAndCall {
            occupancy_only_measure: OccupancyMeasure::CallInput,
        },
        local: ChannelReadingShape::Call,
        lifecycle: ChannelReadingShape::PluginWire,
    };
    assert_eq!(
        shape.for_channel(ReadingChannel::Push),
        ChannelReadingShape::ProviderAndCall {
            occupancy_only_measure: OccupancyMeasure::ProviderFigure,
        }
    );
    assert_eq!(
        shape.for_channel(ReadingChannel::HookObserved),
        ChannelReadingShape::OccupancyOnly(OccupancyMeasure::CallInput)
    );
    assert_eq!(
        shape.for_channel(ReadingChannel::Mod),
        ChannelReadingShape::ProviderAndCall {
            occupancy_only_measure: OccupancyMeasure::CallInput,
        }
    );
    assert_eq!(
        shape.for_channel(ReadingChannel::Local),
        ChannelReadingShape::Call
    );
    assert_eq!(
        shape.for_channel(ReadingChannel::Lifecycle),
        ChannelReadingShape::PluginWire
    );
}

#[test]
fn reading_update_apply_joins_equal_count_forward_and_enriches_out_of_order() {
    use reading::{
        CallSplit, ContextReading, Occupancy, OccupancyMeasure, ReadingUpdate, ReadingUpdateOutcome,
    };

    let t = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();
    let split = CallSplit::new(Some(1_500), Some(500), Some(8_000), Some(400)).unwrap();
    let other_split = CallSplit::new(Some(2_000), Some(0), Some(8_000), Some(250)).unwrap();
    let count_only = |tokens: u64, secs: i64| {
        ContextReading::occupancy_only(
            Occupancy::tokens(tokens),
            OccupancyMeasure::CallInput,
            t(secs),
        )
    };
    let provider_fig = |tokens: u64, secs: i64| {
        ContextReading::occupancy_only(
            Occupancy::tokens(tokens),
            OccupancyMeasure::ProviderFigure,
            t(secs),
        )
    };
    let percent_only = |pct: f64, secs: i64| {
        ContextReading::occupancy_only(
            Occupancy::percent(pct).unwrap(),
            OccupancyMeasure::CallInput,
            t(secs),
        )
    };
    let step = |occ: u64, call: CallSplit, secs: i64| {
        ContextReading::provider_and_call(Occupancy::tokens(occ), call, t(secs))
    };

    struct Case {
        name: &'static str,
        slot: Option<ContextReading>,
        fence: Option<Timestamp>,
        update: ReadingUpdate,
        outcome: ReadingUpdateOutcome,
        after_slot: Option<ContextReading>,
        after_fence: Option<Timestamp>,
    }

    let cases = [
        Case {
            name: "forward_join_over_provider_and_call",
            slot: Some(step(10_000, split, 10).with_companion_percent(5.0)),
            fence: Some(t(10)),
            update: ReadingUpdate::Replace(count_only(10_000, 20).with_companion_percent(1.5)),
            outcome: ReadingUpdateOutcome::Applied,
            after_slot: Some(step(10_000, split, 20).with_companion_percent(1.5)),
            after_fence: Some(t(20)),
        },
        Case {
            name: "forward_join_over_call",
            slot: Some(ContextReading::from_call(split, t(10))),
            fence: Some(t(10)),
            update: ReadingUpdate::Replace(count_only(10_000, 20)),
            outcome: ReadingUpdateOutcome::Applied,
            after_slot: Some(step(10_000, split, 20)),
            after_fence: Some(t(20)),
        },
        Case {
            name: "forward_join_equal_timestamp_unchanged",
            slot: Some(step(10_000, split, 10)),
            fence: Some(t(10)),
            update: ReadingUpdate::Replace(count_only(10_000, 10)),
            outcome: ReadingUpdateOutcome::Unchanged,
            after_slot: Some(step(10_000, split, 10)),
            after_fence: Some(t(10)),
        },
        Case {
            name: "forward_different_count_replaces_whole",
            slot: Some(step(10_000, split, 10)),
            fence: Some(t(10)),
            update: ReadingUpdate::Replace(count_only(12_500, 20)),
            outcome: ReadingUpdateOutcome::Applied,
            after_slot: Some(count_only(12_500, 20)),
            after_fence: Some(t(20)),
        },
        Case {
            name: "forward_provider_figure_equal_count_replaces_whole",
            slot: Some(step(10_000, split, 10)),
            fence: Some(t(10)),
            update: ReadingUpdate::Replace(provider_fig(10_000, 20)),
            outcome: ReadingUpdateOutcome::Applied,
            after_slot: Some(provider_fig(10_000, 20)),
            after_fence: Some(t(20)),
        },
        Case {
            name: "forward_estimate_equal_count_replaces_whole",
            slot: Some(step(10_000, split, 10)),
            fence: Some(t(10)),
            update: ReadingUpdate::Replace(ContextReading::post_compaction_estimate(
                Occupancy::tokens(10_000),
                t(20),
            )),
            outcome: ReadingUpdateOutcome::Applied,
            after_slot: Some(ContextReading::post_compaction_estimate(
                Occupancy::tokens(10_000),
                t(20),
            )),
            after_fence: Some(t(20)),
        },
        Case {
            name: "forward_percent_only_replaces_whole",
            slot: Some(step(10_000, split, 10)),
            fence: Some(t(10)),
            update: ReadingUpdate::Replace(percent_only(50.0, 20)),
            outcome: ReadingUpdateOutcome::Applied,
            after_slot: Some(percent_only(50.0, 20)),
            after_fence: Some(t(20)),
        },
        Case {
            name: "forward_new_split_same_sum_replaces_whole",
            slot: Some(step(10_000, split, 10)),
            fence: Some(t(10)),
            update: ReadingUpdate::Replace(ContextReading::from_call(other_split, t(20))),
            outcome: ReadingUpdateOutcome::Applied,
            after_slot: Some(ContextReading::from_call(other_split, t(20))),
            after_fence: Some(t(20)),
        },
        Case {
            name: "out_of_order_provider_and_call_enriches_count_only",
            slot: Some(count_only(10_000, 20).with_companion_percent(2.4)),
            fence: Some(t(20)),
            update: ReadingUpdate::Replace(step(10_000, split, 10).with_companion_percent(9.0)),
            outcome: ReadingUpdateOutcome::Enriched,
            after_slot: Some(step(10_000, split, 20).with_companion_percent(2.4)),
            after_fence: Some(t(20)),
        },
        Case {
            name: "out_of_order_call_enriches_count_only",
            slot: Some(count_only(10_000, 20)),
            fence: Some(t(20)),
            update: ReadingUpdate::Replace(ContextReading::from_call(split, t(10))),
            outcome: ReadingUpdateOutcome::Enriched,
            after_slot: Some(step(10_000, split, 20)),
            after_fence: Some(t(20)),
        },
        Case {
            name: "out_of_order_different_count_rejected",
            slot: Some(count_only(12_500, 20)),
            fence: Some(t(20)),
            update: ReadingUpdate::Replace(step(10_000, split, 10)),
            outcome: ReadingUpdateOutcome::Rejected,
            after_slot: Some(count_only(12_500, 20)),
            after_fence: Some(t(20)),
        },
        Case {
            name: "out_of_order_stored_provider_figure_rejected",
            slot: Some(provider_fig(10_000, 20)),
            fence: Some(t(20)),
            update: ReadingUpdate::Replace(step(10_000, split, 10)),
            outcome: ReadingUpdateOutcome::Rejected,
            after_slot: Some(provider_fig(10_000, 20)),
            after_fence: Some(t(20)),
        },
        Case {
            name: "out_of_order_stored_estimate_rejected",
            slot: Some(ContextReading::post_compaction_estimate(
                Occupancy::tokens(10_000),
                t(20),
            )),
            fence: Some(t(20)),
            update: ReadingUpdate::Replace(step(10_000, split, 10)),
            outcome: ReadingUpdateOutcome::Rejected,
            after_slot: Some(ContextReading::post_compaction_estimate(
                Occupancy::tokens(10_000),
                t(20),
            )),
            after_fence: Some(t(20)),
        },
        Case {
            name: "out_of_order_stored_percent_only_rejected",
            slot: Some(percent_only(50.0, 20)),
            fence: Some(t(20)),
            update: ReadingUpdate::Replace(step(10_000, split, 10)),
            outcome: ReadingUpdateOutcome::Rejected,
            after_slot: Some(percent_only(50.0, 20)),
            after_fence: Some(t(20)),
        },
        Case {
            name: "out_of_order_already_split_rejected",
            slot: Some(step(10_000, split, 20)),
            fence: Some(t(20)),
            update: ReadingUpdate::Replace(step(10_000, other_split, 10)),
            outcome: ReadingUpdateOutcome::Rejected,
            after_slot: Some(step(10_000, split, 20)),
            after_fence: Some(t(20)),
        },
        Case {
            name: "out_of_order_after_clear_rejected",
            slot: None,
            fence: Some(t(20)),
            update: ReadingUpdate::Replace(step(10_000, split, 10)),
            outcome: ReadingUpdateOutcome::Rejected,
            after_slot: None,
            after_fence: Some(t(20)),
        },
        Case {
            name: "out_of_order_count_only_rejected",
            slot: Some(count_only(10_000, 20)),
            fence: Some(t(20)),
            update: ReadingUpdate::Replace(count_only(10_000, 10)),
            outcome: ReadingUpdateOutcome::Rejected,
            after_slot: Some(count_only(10_000, 20)),
            after_fence: Some(t(20)),
        },
    ];

    let actual: Vec<_> = cases
        .iter()
        .map(|case| {
            let mut slot = case.slot;
            let mut fence = case.fence;
            let outcome = case.update.apply(&mut slot, &mut fence);
            (case.name, outcome, slot, fence)
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|case| (case.name, case.outcome, case.after_slot, case.after_fence))
        .collect();
    assert_eq!(actual, expected);

    let mut slot = Some(step(10_000, split, 10));
    let mut fence = Some(t(10));
    assert_eq!(
        ReadingUpdate::Replace(count_only(10_000, 20)).apply(&mut slot, &mut fence),
        ReadingUpdateOutcome::Applied
    );
    assert_eq!(slot, Some(step(10_000, split, 20)));
    assert_eq!(
        ReadingUpdate::ClearAt(t(30)).apply(&mut slot, &mut fence),
        ReadingUpdateOutcome::Applied
    );
    assert_eq!((slot, fence), (None, Some(t(30))));
    assert_eq!(
        ReadingUpdate::Replace(step(10_000, split, 15)).apply(&mut slot, &mut fence),
        ReadingUpdateOutcome::Rejected
    );
    assert_eq!((slot, fence), (None, Some(t(30))));
}

#[test]
fn sidecar_writers_land_joined_and_enriched_readings_without_regressing_window_or_reading_time() {
    use reading::{
        CallSplit, ContextReading, Occupancy, OccupancyMeasure, ReadingShapeMarker, ReadingUpdate,
        ReadingUpdateOutcome,
    };
    use record::AgentContextRecord;

    let t = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();
    let split = CallSplit::new(Some(1_500), Some(500), Some(8_000), Some(400)).unwrap();
    let count_only = |secs: i64| {
        ContextReading::occupancy_only(
            Occupancy::tokens(10_000),
            OccupancyMeasure::CallInput,
            t(secs),
        )
    };
    let step =
        |secs: i64| ContextReading::provider_and_call(Occupancy::tokens(10_000), split, t(secs));

    let mut usage = AgentTokenUsage::from_reading(count_only(20).with_companion_percent(2.4))
        .with_context_window(Some(200_000));
    assert_eq!(
        usage.apply_reading_update(
            ReadingUpdate::Replace(step(10).with_companion_percent(9.0)),
            t(20),
        ),
        ReadingUpdateOutcome::Enriched
    );
    assert_eq!(usage.reading(), Some(step(20).with_companion_percent(2.4)));
    assert_eq!(usage.reading_observed_at(), Some(t(20)));
    assert_eq!(usage.context_window_size, Some(200_000));

    let mut push_forward = AgentContextRecord::new(
        "claude",
        "sess-push-fwd",
        AgentContext::new("claude", t(10)),
    );
    let mut initial = AgentContext::new("claude", t(10));
    initial.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::from_call(split, t(10)))
            .with_context_window(Some(200_000)),
    );
    assert!(push_forward.apply_context_refresh("claude", "sess-push-fwd", initial, None, false));
    let mut equal_push = AgentContext::new("claude", t(20));
    equal_push.tokens = Some(
        AgentTokenUsage::from_reading(count_only(20).with_companion_percent(1.5))
            .with_context_window(Some(1_000_000)),
    );
    assert!(push_forward.apply_context_refresh("claude", "sess-push-fwd", equal_push, None, false));
    let tokens = push_forward.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading(), Some(step(20).with_companion_percent(1.5)));
    assert_eq!(tokens.context_window_size, Some(1_000_000));

    let mut push_enrich = AgentContextRecord::new(
        "claude",
        "sess-push-ooo",
        AgentContext::new("claude", t(20)),
    );
    let mut newer_obs = AgentContext::new("claude", t(20));
    newer_obs.tokens = Some(
        AgentTokenUsage::from_reading(count_only(20).with_companion_percent(2.4))
            .with_context_window(Some(200_000)),
    );
    assert!(push_enrich.merge_observed("claude", newer_obs, t(20)));
    let mut older_push = AgentContext::new("claude", t(10));
    older_push.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::from_call(split, t(10)))
            .with_context_window(Some(1_000_000)),
    );
    assert!(push_enrich.apply_context_refresh("claude", "sess-push-ooo", older_push, None, false));
    let tokens = push_enrich.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading(), Some(step(20).with_companion_percent(2.4)));
    assert_eq!(tokens.reading_observed_at(), Some(t(20)));
    assert_eq!(tokens.context_window_size, Some(200_000));

    let mut never_read =
        AgentContextRecord::new("claude", "sess-empty", AgentContext::new("claude", t(10)));
    never_read.context.tokens = Some(AgentTokenUsage::default().with_context_window(Some(200_000)));
    assert!(never_read.apply_context_refresh(
        "claude",
        "sess-empty",
        AgentContext::new("claude", t(20)),
        None,
        false,
    ));
    assert_eq!(never_read.context.tokens, None);

    let spec = crate::agents::spec_by_kind("claude").unwrap();
    let local_refresh = |tokens: Option<AgentTokenUsage>, replace_mode: bool| LocalContextRefresh {
        context: LocalContextPatch {
            tokens: if replace_mode {
                LocalTokenPatch::ReplaceCurrentPreservingSession(tokens)
            } else {
                LocalTokenPatch::PreserveEstablished(tokens)
            },
            ..LocalContextPatch::default()
        },
        ..LocalContextRefresh::default()
    };
    for replace_mode in [false, true] {
        let mut local_fwd = AgentContextRecord::new(
            "claude",
            "sess-local-fwd",
            AgentContext::new("claude", t(10)),
        );
        local_fwd.context.tokens = Some(
            AgentTokenUsage::from_reading(ContextReading::from_call(split, t(10)))
                .with_context_window(Some(200_000)),
        );
        let incoming = Some(
            AgentTokenUsage::from_reading(count_only(20)).with_context_window(Some(1_000_000)),
        );
        assert!(local_fwd.apply_local_refresh(spec, local_refresh(incoming, replace_mode), t(20)));
        let tokens = local_fwd.context.tokens.as_ref().unwrap();
        assert_eq!(
            tokens.reading(),
            Some(step(20)),
            "replace_mode={replace_mode}"
        );
        assert_eq!(
            tokens.reading_shape(),
            Some(ReadingShapeMarker::ProviderAndCall),
            "replace_mode={replace_mode}"
        );
        assert_eq!(
            tokens.context_window_size,
            Some(1_000_000),
            "replace_mode={replace_mode}"
        );

        let mut local_ooo = AgentContextRecord::new(
            "claude",
            "sess-local-ooo",
            AgentContext::new("claude", t(20)),
        );
        local_ooo.context.tokens = Some(
            AgentTokenUsage::from_reading(count_only(20).with_companion_percent(2.4))
                .with_context_window(Some(200_000)),
        );
        let stale_incoming = Some(
            AgentTokenUsage::from_reading(ContextReading::from_call(split, t(10)))
                .with_context_window(Some(1_000_000)),
        );
        assert!(local_ooo.apply_local_refresh(
            spec,
            local_refresh(stale_incoming, replace_mode),
            t(10)
        ));
        let tokens = local_ooo.context.tokens.as_ref().unwrap();
        assert_eq!(
            tokens.reading(),
            Some(step(20).with_companion_percent(2.4)),
            "replace_mode={replace_mode}"
        );
        assert_eq!(
            tokens.reading_observed_at(),
            Some(t(20)),
            "replace_mode={replace_mode}"
        );
        assert_eq!(
            tokens.context_window_size,
            Some(200_000),
            "replace_mode={replace_mode}"
        );

        let mut local_absent = AgentContextRecord::new(
            "claude",
            "sess-local-absent",
            AgentContext::new("claude", t(10)),
        );
        let stored = ContextReading::from_call(split, t(10));
        local_absent.context.tokens =
            Some(AgentTokenUsage::from_reading(stored).with_context_window(Some(200_000)));
        let window_only = Some(AgentTokenUsage::default().with_context_window(Some(1_000_000)));
        assert!(local_absent.apply_local_refresh(
            spec,
            local_refresh(window_only, replace_mode),
            t(20)
        ));
        let tokens = local_absent.context.tokens.as_ref().unwrap();
        let expected = if replace_mode {
            (None, Some(t(20)))
        } else {
            (Some(stored), Some(t(10)))
        };
        assert_eq!(
            (tokens.reading(), tokens.reading_observed_at()),
            expected,
            "replace_mode={replace_mode}"
        );
    }
}

#[test]
fn retired_reading_strips_forward_joined_reading() {
    use reading::{
        CallSplit, ContextReading, Occupancy, OccupancyMeasure, ReadingUpdate,
        ReadingUpdateOutcome, RetiredReading, RetiredReadings,
    };

    let t = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();
    let split = CallSplit::new(Some(1_500), Some(500), Some(8_000), Some(400)).unwrap();
    let mut slot = Some(ContextReading::provider_and_call(
        Occupancy::tokens(10_000),
        split,
        t(10),
    ));
    let mut fence = Some(t(10));
    assert_eq!(
        ReadingUpdate::Replace(ContextReading::occupancy_only(
            Occupancy::tokens(10_000),
            OccupancyMeasure::CallInput,
            t(20),
        ))
        .apply(&mut slot, &mut fence),
        ReadingUpdateOutcome::Applied
    );
    let joined = slot.unwrap();
    assert_eq!(joined.call(), Some(split));

    let retired_both = RetiredReadings::from_one(RetiredReading::from_reading(joined).unwrap());
    assert_eq!(retired_both.filter_reading(joined), None);

    let retired_occ =
        RetiredReadings::from_one(RetiredReading::from_occupancy_tokens(10_000).unwrap());
    assert_eq!(retired_occ.filter_reading(joined), None);

    let retired_call_only = RetiredReadings::from_one(RetiredReading {
        occupancy_tokens: None,
        occupancy_pct: None,
        call: Some(split.to_current_usage()),
    });
    assert_eq!(
        retired_call_only.filter_reading(joined),
        Some(ContextReading::occupancy_only(
            Occupancy::tokens(10_000),
            OccupancyMeasure::ProviderFigure,
            t(20),
        ))
    );
}

#[test]
fn live_permission_mode_merges_survives_refresh_and_decodes_older_structs() {
    let at = Timestamp::from_second(1_700_000_000).unwrap();
    let legacy_json = serde_json::json!({
        "source": "claude",
        "model_id": "claude-opus-4-8",
        "observed_at": at,
    });
    let legacy: AgentContext = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(legacy.permission_mode, None);

    let mut with_mode = AgentContext::new("claude", at);
    with_mode.permission_mode = Some(LivePermissionMode::AcceptEdits);
    let wire = serde_json::to_value(&with_mode).unwrap();
    assert_eq!(wire["permission_mode"], "accept-edits");

    #[derive(serde::Deserialize)]
    struct LegacyContext {
        source: String,
    }
    let old_reader: LegacyContext = serde_json::from_value(wire).unwrap();
    assert_eq!(old_reader.source, "claude");

    let mut record =
        record::AgentContextRecord::new("claude", "sess-1", AgentContext::new("claude", at));
    let mut first = AgentContext::new("claude", at);
    first.permission_mode = Some(LivePermissionMode::Plan);
    assert!(record.merge_observed("claude", first, at));
    assert_eq!(
        record.context.permission_mode,
        Some(LivePermissionMode::Plan)
    );

    let statusline_without_mode = AgentContext {
        model_id: Some("claude-sonnet-5-5".to_owned()),
        ..AgentContext::new("claude", at)
    };
    record.apply_context_refresh("claude", "sess-1", statusline_without_mode, None, false);
    assert_eq!(
        record.context.permission_mode,
        Some(LivePermissionMode::Plan),
        "statusline refresh omitting permission_mode keeps hook-observed live mode"
    );

    let mut switched = AgentContext::new("claude", at);
    switched.permission_mode = Some(LivePermissionMode::Auto);
    assert!(record.merge_observed("claude", switched, at));
    assert_eq!(
        record.context.permission_mode,
        Some(LivePermissionMode::Auto)
    );

    let statusline_with_mode = AgentContext {
        permission_mode: Some(LivePermissionMode::AcceptEdits),
        ..AgentContext::new("antigravity", at)
    };
    record.apply_context_refresh("antigravity", "sess-1", statusline_with_mode, None, false);
    assert_eq!(
        record.context.permission_mode,
        Some(LivePermissionMode::AcceptEdits)
    );

    let mut clear_hook =
        ContextObservation::new("sess-1", AgentContext::new("claude", at)).unwrap();
    clear_hook.permission_mode_observed = true;
    assert!(record.merge_context_observation("claude", clear_hook, at));
    assert_eq!(record.context.permission_mode, None);

    let mut set_again = AgentContext::new("antigravity", at);
    set_again.permission_mode = Some(LivePermissionMode::Auto);
    let set_obs = ContextObservation::new("sess-1", set_again).unwrap();
    assert!(record.apply_observation(true, "antigravity", &set_obs, None, |_| true));
    assert_eq!(
        record.context.permission_mode,
        Some(LivePermissionMode::Auto)
    );

    let mut clear_statusline =
        ContextObservation::new("sess-1", AgentContext::new("antigravity", at)).unwrap();
    clear_statusline.permission_mode_observed = true;
    assert!(record.apply_observation(true, "antigravity", &clear_statusline, None, |_| true));
    assert_eq!(record.context.permission_mode, None);
}

#[test]
fn request_retry_labels_merges_clears_and_decodes_older_structs() {
    assert_eq!(
        RequestRetry {
            attempt: Some(2),
            wait_ms: Some(1_691),
        }
        .label(),
        "retrying #2 in 2s"
    );
    assert_eq!(
        RequestRetry {
            attempt: Some(3),
            wait_ms: None,
        }
        .label(),
        "retrying #3"
    );
    assert_eq!(
        RequestRetry {
            attempt: None,
            wait_ms: Some(500),
        }
        .label(),
        "retrying in 500ms"
    );
    assert_eq!(
        RequestRetry {
            attempt: Some(0),
            wait_ms: Some(0),
        }
        .label(),
        "retrying"
    );

    let at = Timestamp::from_second(1_700_000_000).unwrap();
    let legacy_json = serde_json::json!({
        "source": "opencode",
        "model_id": "gpt-5.4-mini",
        "observed_at": at,
    });
    let legacy: AgentContext = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(legacy.request_retry, None);

    let retry = RequestRetry {
        attempt: Some(2),
        wait_ms: Some(1_691),
    };
    let mut with_retry = AgentContext::new("opencode", at);
    with_retry.request_retry = Some(retry);
    let wire = serde_json::to_value(&with_retry).unwrap();
    assert_eq!(
        wire["request_retry"],
        serde_json::json!({ "attempt": 2, "wait_ms": 1_691 })
    );

    #[derive(serde::Deserialize)]
    struct LegacyContext {
        source: String,
    }
    let old_reader: LegacyContext = serde_json::from_value(wire).unwrap();
    assert_eq!(old_reader.source, "opencode");

    let mut record =
        record::AgentContextRecord::new("opencode", "sess-1", AgentContext::new("opencode", at));
    let mut retry_ctx = AgentContext::new("opencode", at);
    retry_ctx.request_retry = Some(retry);
    assert!(record.merge_observed("opencode", retry_ctx, at));
    assert_eq!(record.context.request_retry, Some(retry));

    let mut title_only = AgentContext::new("opencode", at);
    title_only.session_name = Some("Retry check".to_owned());
    assert!(record.merge_observed("opencode", title_only, at));
    assert_eq!(record.context.request_retry, Some(retry));

    let statusline = AgentContext {
        model_id: Some("gpt-5.4-mini".to_owned()),
        ..AgentContext::new("opencode", at)
    };
    record.apply_context_refresh("opencode", "sess-1", statusline, None, false);
    assert_eq!(record.context.request_retry, Some(retry));

    let mut clear_obs = ContextObservation::new("sess-1", AgentContext::new("opencode", at))
        .expect("context observation");
    clear_obs.request_retry_observed = true;
    assert!(record.merge_context_observation("opencode", clear_obs, at));
    assert_eq!(record.context.request_retry, None);

    let mut retry_again = AgentContext::new("opencode", at);
    retry_again.request_retry = Some(retry);
    assert!(record.merge_observed("opencode", retry_again, at));
    assert_eq!(record.context.request_retry, Some(retry));
    assert!(record.clear_request_retry(at));
    assert_eq!(record.context.request_retry, None);
}
