use super::*;
use crate::agents::context::WindowSource;
use crate::agents::context::reading::{CallSplit, ContextReading, Occupancy, OccupancyMeasure};
use crate::agents::{
    AgentCost, AgentRateLimits, AgentTokenUsage, AgentTurnError, RateLimitWindow, TurnErrorClass,
    TurnSettle, TurnSettleOutcome,
};

fn at(second: i64) -> Timestamp {
    Timestamp::from_second(1_800_000_000 + second).unwrap()
}

/// What `rimz mod feed` hands the merge for one report with usage.
fn reading(observed_at: Timestamp, tokens: u64, cost: f64) -> AgentContext {
    let mut token_usage = AgentTokenUsage::from_reading(
        ContextReading::occupancy_only(
            Occupancy::tokens(tokens),
            OccupancyMeasure::ProviderFigure,
            observed_at,
        )
        .with_companion_percent(4.0),
    );
    token_usage.context_window_size = Some(1_000_000);
    AgentContext {
        tokens: Some(token_usage),
        rate_limits: Some(
            AgentRateLimits {
                windows: vec![RateLimitWindow {
                    duration_mins: Some(10_080),
                    used_percentage: Some(45),
                    resets_at: Some(at(600_000)),
                    source: WindowSource::BestEffort,
                    ..Default::default()
                }],
            }
            .stamped_at(observed_at),
        ),
        cost: Some(AgentCost {
            total_cost_usd: Some(cost),
            ..AgentCost::default()
        }),
        ..AgentContext::new("claude", observed_at)
    }
}

fn interrupted(second: i64) -> TurnSettle {
    TurnSettle::new(at(second), TurnSettleOutcome::Interrupted)
}

fn died(second: i64) -> AgentTurnError {
    AgentTurnError {
        model: None,
        ended_turn: false,
        class: TurnErrorClass::PausedOverloaded,
        at: at(second),
        label: Some("API Error: Overloaded".into()),
        refill_at: None,
    }
}

#[test]
fn a_mod_reading_sets_its_fields_and_keeps_the_statusline_rest() {
    let (_dir, runtime) = runtime();
    let mut pushed = ctx(at(0));
    pushed.fast = Some(true);
    pushed.effort = Some("high".into());
    pushed.settle = Some(interrupted(-5));
    pushed.turn_error = Some(died(-10));
    pushed.tokens = Some(
        AgentTokenUsage::from_call_split(Some(3), Some(100), Some(1_900), Some(9))
            .with_context_window(Some(200_000))
            .with_observed_at(at(0)),
    );
    pushed.cost = Some(AgentCost {
        total_cost_usd: Some(0.001),
        ..AgentCost::default()
    });
    write(&runtime, "claude", "s", &pushed, None, false).unwrap();
    let stored = read_one(&runtime, "claude", "s").unwrap().context;

    assert!(
        merge_mod_reading(
            &runtime,
            "claude",
            "s",
            reading(at(10), 38_328, 0.0046),
            None
        )
        .unwrap()
    );
    let context = read_one(&runtime, "claude", "s").unwrap().context;
    let tokens = context.tokens.as_ref().unwrap();
    assert_eq!(
        (
            tokens.reading_tokens(),
            tokens.context_window_size,
            tokens.reading_percent(),
        ),
        (Some(38_328), Some(1_000_000), Some(4))
    );
    assert_eq!(
        tokens.reading_call(),
        None,
        "a count-only mod reading replaces the stored reading whole"
    );
    assert_eq!(
        context.rate_limits.as_ref().unwrap().windows[0].used_percentage,
        Some(45)
    );
    assert_eq!(context.cost.as_ref().unwrap().total_cost_usd, Some(0.0046));
    assert_eq!(context.model_id.as_deref(), Some("claude-opus-4-8"));
    assert_eq!(context.effort.as_deref(), Some("high"));
    assert_eq!(context.fast, Some(true));
    assert_eq!(context.settle, stored.settle);
    assert_eq!(context.turn_error, stored.turn_error);

    let lower = reading(at(20), 38_328, 0.0001);
    merge_mod_reading(&runtime, "claude", "s", lower, None).unwrap();
    assert_eq!(
        read_one(&runtime, "claude", "s")
            .unwrap()
            .context
            .cost
            .unwrap()
            .total_cost_usd,
        Some(0.0046),
        "a lower mod cost changes nothing"
    );

    let later = ctx(at(30));
    write(&runtime, "claude", "s", &later, None, true).unwrap();
    let context = read_one(&runtime, "claude", "s").unwrap().context;
    assert_eq!(
        (
            context.tokens.map(|tokens| tokens.reading_tokens()),
            context.fast,
            context.settle,
            context.turn_error
        ),
        (Some(Some(38_328)), None, None, None),
        "a later statusline push lands whole but for the count the mod reported"
    );
}

#[test]
fn a_mod_reading_dates_its_windows_as_a_statusline_push_does() {
    let (_dir, runtime) = runtime();
    let owner = at(-60);
    merge_mod_reading(&runtime, "claude", "s", reading(at(0), 1, 0.0), Some(owner)).unwrap();
    let stamp = |runtime: &RuntimePaths| {
        read_one(runtime, "claude", "s")
            .unwrap()
            .context
            .rate_limits
            .unwrap()
            .windows[0]
            .observed_at
    };
    assert_eq!(
        stamp(&runtime),
        Some(owner),
        "the first windows take the owner's start"
    );
    merge_mod_reading(
        &runtime,
        "claude",
        "s",
        reading(at(10), 2, 0.0),
        Some(owner),
    )
    .unwrap();
    assert_eq!(
        stamp(&runtime),
        Some(owner),
        "unchanged content keeps its stamp"
    );
    let mut moved = reading(at(20), 3, 0.0);
    moved.rate_limits.as_mut().unwrap().windows[0].used_percentage = Some(46);
    moved.rate_limits.as_mut().unwrap().windows[0].observed_at = Some(at(20));
    merge_mod_reading(&runtime, "claude", "s", moved, Some(owner)).unwrap();
    assert_eq!(stamp(&runtime), Some(at(20)));

    let (_dir, unowned) = super::runtime();
    merge_mod_reading(&unowned, "claude", "s", reading(at(0), 1, 0.0), None).unwrap();
    assert_eq!(stamp(&unowned), Some(at(0)));
}

#[test]
fn a_mod_scan_never_moves_a_marker_backwards() {
    let (_dir, runtime) = runtime();
    let mut stored = ctx(at(0));
    stored.settle = Some(interrupted(100));
    stored.turn_error = Some(died(100));
    write(&runtime, "claude", "s", &stored, None, false).unwrap();
    let markers = |runtime: &RuntimePaths| {
        let context = read_one(runtime, "claude", "s").unwrap().context;
        (
            context.settle.map(|settle| settle.at),
            context.turn_error.map(|error| error.at),
        )
    };
    for second in [50, 100] {
        let mut stale = AgentContext::new("claude", at(200));
        stale.settle = Some(interrupted(second));
        stale.turn_error = Some(died(second));
        assert!(
            !merge_mod_reading(&runtime, "claude", "s", stale, None).unwrap(),
            "a marker at or before the stored one changes nothing ({second})"
        );
        assert_eq!(markers(&runtime), (Some(at(100)), Some(at(100))));
    }
    let mut newer = AgentContext::new("claude", at(300));
    newer.settle = Some(interrupted(150));
    merge_mod_reading(&runtime, "claude", "s", newer, None).unwrap();
    assert_eq!(markers(&runtime), (Some(at(150)), Some(at(100))));
    let mut newer = AgentContext::new("claude", at(300));
    newer.turn_error = Some(died(160));
    merge_mod_reading(&runtime, "claude", "s", newer, None).unwrap();
    assert_eq!(markers(&runtime), (Some(at(150)), Some(at(160))));

    let (_dir, empty) = super::runtime();
    let mut first = AgentContext::new("claude", at(10));
    first.settle = Some(interrupted(5));
    merge_mod_reading(&empty, "claude", "s", first, None).unwrap();
    assert_eq!(markers(&empty), (Some(at(5)), None));
}

fn split(input: u64, cache_read: u64) -> CallSplit {
    CallSplit::new(Some(input), Some(100), Some(cache_read), Some(9)).unwrap()
}

/// What `rimz mod feed` hands the merge for one main-loop `turn.step`.
fn step_reading(observed_at: Timestamp, split: CallSplit) -> AgentContext {
    let input_side = split.input_tokens();
    let mut context = reading(observed_at, input_side, 0.0);
    context.model_id = Some("claude-opus-5-5".into());
    context.agent_version = Some("2.1.329".into());
    context.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::provider_and_call(
            Occupancy::tokens(input_side),
            split,
            observed_at,
        ))
        .with_context_window(Some(1_000_000)),
    );
    context
}

/// A Claude statusline push carrying every reading the mod can own.
fn statusline_push(observed_at: Timestamp, split: CallSplit) -> AgentContext {
    let mut pushed = ctx(observed_at);
    pushed.session_name = Some("named".into());
    pushed.model_display_name = Some("Opus 4.8".into());
    pushed.agent_version = Some("2.1.300".into());
    pushed.effort = Some("high".into());
    pushed.tokens = Some(
        AgentTokenUsage::from_reading(ContextReading::from_call(split, observed_at))
            .with_context_window(Some(200_000)),
    );
    pushed
}

/// The four readings a mod report can own: model id and display name,
/// version, split, and count.
type ModOwned = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<CallSplit>,
    Option<u64>,
);

fn mod_readings(context: &AgentContext) -> ModOwned {
    let tokens = context.tokens.as_ref();
    (
        context.model_id.clone(),
        context.model_display_name.clone(),
        context.agent_version.clone(),
        tokens.and_then(|tokens| tokens.reading_call()),
        tokens.and_then(|tokens| tokens.reading_tokens()),
    )
}

#[test]
fn the_mod_wins_each_reading_it_carried_over_the_statusline() {
    let (_dir, runtime) = runtime();
    write(
        &runtime,
        "claude",
        "s",
        &statusline_push(at(0), split(1, 1_000)),
        None,
        false,
    )
    .unwrap();
    merge_mod_reading(
        &runtime,
        "claude",
        "s",
        step_reading(at(10), split(3, 20_000)),
        None,
    )
    .unwrap();
    let after_step = read_one(&runtime, "claude", "s").unwrap().context;
    assert_eq!(
        mod_readings(&after_step),
        (
            Some("claude-opus-5-5".into()),
            None,
            Some("2.1.329".into()),
            Some(split(3, 20_000)),
            Some(20_103)
        ),
        "the mod's model retires the statusline's display name"
    );

    let mut renamed = statusline_push(at(20), split(5, 30_000));
    renamed.session_name = Some("renamed".into());
    write(&runtime, "claude", "s", &renamed, None, false).unwrap();
    let context = read_one(&runtime, "claude", "s").unwrap().context;
    assert_eq!(mod_readings(&context), mod_readings(&after_step));
    assert_eq!(context.session_name.as_deref(), Some("renamed"));
    assert_eq!(context.effort.as_deref(), Some("high"));
    assert_eq!(
        context.tokens.as_ref().unwrap().context_window_size,
        Some(200_000)
    );

    let mut sparse = AgentContext::new("claude", at(30));
    sparse.session_name = Some("again".into());
    write(&runtime, "claude", "s", &sparse, None, false).unwrap();
    let context = read_one(&runtime, "claude", "s").unwrap().context;
    assert_eq!(
        mod_readings(&context),
        mod_readings(&after_step),
        "a push that omits a mod reading leaves it"
    );
    assert_eq!(context.session_name.as_deref(), Some("again"));
}

#[test]
fn a_reading_the_mod_never_carried_stays_with_the_statusline() {
    let (_dir, runtime) = runtime();
    write(
        &runtime,
        "claude",
        "s",
        &statusline_push(at(0), split(1, 1_000)),
        None,
        false,
    )
    .unwrap();
    merge_mod_reading(&runtime, "claude", "s", reading(at(10), 38_328, 0.0), None).unwrap();
    let mut moved = statusline_push(at(20), split(5, 30_000));
    moved.model_id = Some("claude-opus-4-9".into());
    moved.agent_version = Some("2.1.330".into());
    write(&runtime, "claude", "s", &moved, None, false).unwrap();
    let context = read_one(&runtime, "claude", "s").unwrap().context;
    assert_eq!(
        mod_readings(&context),
        (
            Some("claude-opus-4-9".into()),
            Some("Opus 4.8".into()),
            Some("2.1.330".into()),
            None,
            Some(38_328)
        ),
        "a count-only mod owns the whole reading and leaves model and version to the push"
    );
}

#[test]
fn a_mod_report_after_a_compaction_retires_the_count_and_split() {
    let (_dir, runtime) = runtime();
    write(
        &runtime,
        "claude",
        "s",
        &statusline_push(at(0), split(1, 1_000)),
        None,
        false,
    )
    .unwrap();
    merge_mod_reading(
        &runtime,
        "claude",
        "s",
        step_reading(at(10), split(3, 20_000)),
        None,
    )
    .unwrap();
    let current = |runtime: &RuntimePaths| {
        let context = read_one(runtime, "claude", "s").unwrap().context;
        let readings = mod_readings(&context);
        (readings.3, readings.4)
    };

    merge_mod_reading(
        &runtime,
        "claude",
        "s",
        AgentContext::new("claude", at(15)),
        None,
    )
    .unwrap();
    assert_eq!(
        current(&runtime),
        (Some(split(3, 20_000)), Some(20_103)),
        "a report whose usage read failed clears nothing"
    );

    let mut compacted = reading(at(20), 0, 0.0);
    compacted.tokens = Some(AgentTokenUsage::cleared(at(20)).with_context_window(Some(1_000_000)));
    merge_mod_reading(&runtime, "claude", "s", compacted, None).unwrap();
    assert_eq!(current(&runtime), (None, None));

    write(
        &runtime,
        "claude",
        "s",
        &statusline_push(at(30), split(3, 20_000)),
        None,
        false,
    )
    .unwrap();
    assert_eq!(
        current(&runtime),
        (None, None),
        "the statusline does not bring back the retired split"
    );
}

#[test]
fn the_marks_survive_a_local_refresh_and_an_unmarked_record_loads() {
    use crate::agents::{FieldPatch, LocalContextPatch, LocalContextRefresh};

    let (_dir, runtime) = runtime();
    merge_mod_reading(
        &runtime,
        "claude",
        "s",
        step_reading(at(10), split(3, 20_000)),
        None,
    )
    .unwrap();
    let refresh = LocalContextRefresh {
        model_context_limits_key: None,
        context: LocalContextPatch::default(),
        transcript_path: None,
        transcript_stat: None,
        spend_fold: FieldPatch::Keep,
    };
    let spec = crate::agents::spec_by_kind("claude").unwrap();
    merge_local_context(&runtime, spec, "s", refresh, at(15)).unwrap();
    write(
        &runtime,
        "claude",
        "s",
        &statusline_push(at(20), split(1, 1_000)),
        None,
        false,
    )
    .unwrap();
    let record = read_one(&runtime, "claude", "s").unwrap();
    assert_eq!(
        record.context.model_id.as_deref(),
        Some("claude-opus-5-5"),
        "the local refresh and the whole push keep the marks"
    );

    let mut older = serde_json::to_value(&record).unwrap();
    let fields = older.as_object_mut().unwrap();
    assert!(fields.remove("mod_readings").is_some());
    let older: AgentContextRecord = serde_json::from_value(older).unwrap();
    crate::store::agent_context::fixture::write_record(&runtime, &older).unwrap();
    write(
        &runtime,
        "claude",
        "s",
        &statusline_push(at(30), split(1, 1_000)),
        None,
        false,
    )
    .unwrap();
    assert_eq!(
        read_one(&runtime, "claude", "s")
            .unwrap()
            .context
            .model_id
            .as_deref(),
        Some("claude-opus-4-8"),
        "a record written before the marks loads with none"
    );
}

fn count_only_reading(
    observed_at: Timestamp,
    tokens: u64,
    companion_percent: Option<f64>,
    window: Option<u64>,
) -> AgentContext {
    let mut reading = ContextReading::occupancy_only(
        Occupancy::tokens(tokens),
        OccupancyMeasure::CallInput,
        observed_at,
    );
    if let Some(percent) = companion_percent {
        reading = reading.with_companion_percent(percent);
    }
    AgentContext {
        tokens: Some(AgentTokenUsage::from_reading(reading).with_context_window(window)),
        ..AgentContext::new("claude", observed_at)
    }
}

#[test]
fn equal_count_turn_complete_keeps_step_split_and_clear_retires_it() {
    let (_dir, runtime) = runtime();
    let step_split = split(3, 20_000);
    assert!(
        merge_mod_reading(
            &runtime,
            "claude",
            "s",
            step_reading(at(10), step_split),
            None,
        )
        .unwrap()
    );

    assert!(
        merge_mod_reading(
            &runtime,
            "claude",
            "s",
            count_only_reading(at(20), 20_103, Some(2.0), Some(1_000_000)),
            None,
        )
        .unwrap()
    );
    let joined = read_one(&runtime, "claude", "s").unwrap().context;
    let tokens = joined.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading_tokens(), Some(20_103));
    assert_eq!(tokens.reading_call(), Some(step_split));
    assert_eq!(tokens.reading_observed_at(), Some(at(20)));
    assert_eq!(tokens.reading_percent(), Some(2));
    assert_eq!(joined.observed_at, at(20));

    assert!(
        merge_mod_reading(
            &runtime,
            "claude",
            "s",
            count_only_reading(at(30), 25_000, None, Some(1_000_000)),
            None,
        )
        .unwrap()
    );
    let replaced = read_one(&runtime, "claude", "s").unwrap().context;
    let tokens = replaced.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading_tokens(), Some(25_000));
    assert_eq!(tokens.reading_call(), None);
    assert_eq!(tokens.reading_observed_at(), Some(at(30)));

    let next_split = split(5, 30_000);
    assert!(
        merge_mod_reading(
            &runtime,
            "claude",
            "s",
            step_reading(at(40), next_split),
            None,
        )
        .unwrap()
    );
    assert!(
        merge_mod_reading(
            &runtime,
            "claude",
            "s",
            count_only_reading(at(50), 30_105, None, Some(1_000_000)),
            None,
        )
        .unwrap()
    );
    assert_eq!(
        read_one(&runtime, "claude", "s")
            .unwrap()
            .context
            .tokens
            .unwrap()
            .reading_call(),
        Some(next_split)
    );

    let mut cleared = AgentContext::new("claude", at(60));
    cleared.tokens = Some(AgentTokenUsage::cleared(at(60)).with_context_window(Some(1_000_000)));
    assert!(merge_mod_reading(&runtime, "claude", "s", cleared, None).unwrap());
    let after_clear = read_one(&runtime, "claude", "s").unwrap().context;
    let tokens = after_clear.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading(), None);
    assert_eq!(tokens.reading_observed_at(), Some(at(60)));

    assert!(
        !merge_mod_reading(
            &runtime,
            "claude",
            "s",
            step_reading(at(45), next_split),
            None,
        )
        .unwrap()
    );
    let after_stale = read_one(&runtime, "claude", "s").unwrap().context;
    let tokens = after_stale.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading(), None);
    assert_eq!(tokens.reading_observed_at(), Some(at(60)));
    assert_eq!(after_stale.observed_at, at(60));
}

#[test]
fn out_of_order_turn_step_enriches_stored_count_only_without_moving_window_or_clock() {
    let (_dir, runtime) = runtime();
    let step_split = split(3, 20_000);
    assert!(
        merge_mod_reading(
            &runtime,
            "claude",
            "s",
            count_only_reading(at(20), 20_103, Some(2.4), Some(200_000)),
            None,
        )
        .unwrap()
    );

    let mut late_step = step_reading(at(10), step_split);
    late_step.rate_limits = None;
    late_step.cost = None;
    late_step.model_id = None;
    late_step.agent_version = None;
    late_step.tokens = Some(
        AgentTokenUsage::from_reading(
            ContextReading::provider_and_call(Occupancy::tokens(20_103), step_split, at(10))
                .with_companion_percent(9.0),
        )
        .with_context_window(Some(1_000_000)),
    );
    assert!(merge_mod_reading(&runtime, "claude", "s", late_step.clone(), None).unwrap());

    let enriched = read_one(&runtime, "claude", "s").unwrap().context;
    let tokens = enriched.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading_tokens(), Some(20_103));
    assert_eq!(tokens.reading_call(), Some(step_split));
    assert_eq!(tokens.reading_observed_at(), Some(at(20)));
    assert_eq!(
        tokens.reading().and_then(ContextReading::companion_percent),
        Some(2.4)
    );
    assert_eq!(tokens.context_window_size, Some(200_000));
    assert_eq!(enriched.observed_at, at(20));

    assert!(!merge_mod_reading(&runtime, "claude", "s", late_step, None).unwrap());
}
