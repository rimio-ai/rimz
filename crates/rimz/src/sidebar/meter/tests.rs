use super::*;

fn sample(wall_ms: u64, fold_bytes: u64, spawns: u64) -> TickSample {
    sample_with_mux(wall_ms, 0, fold_bytes, spawns)
}

fn sample_with_mux(wall_ms: u64, mux_wait_ms: u64, fold_bytes: u64, spawns: u64) -> TickSample {
    TickSample {
        wall_ms,
        mux_wait_ms,
        fold_bytes,
        spawns,
    }
}

const DEFAULT_WALL_MS: u64 = 1_000;

fn meter(tick_loop: TickLoop) -> TickMeter {
    TickMeter::new(tick_loop, Duration::from_secs(1))
}

fn over_wall() -> TickSample {
    sample(DEFAULT_WALL_MS + 1, 0, 0)
}

fn under() -> TickSample {
    sample(1, 0, 0)
}

#[derive(Debug, PartialEq)]
struct EventFields {
    tick_loop: TickLoop,
    over_ticks: u32,
    last_wall_ms: u64,
    last_mux_wait_ms: u64,
    last_fold_bytes: u64,
    last_spawns: u64,
    wall_ms: u64,
    mux_wait_ms: u64,
    fold_bytes: u64,
    spawns: u64,
    since_ms: u64,
    recovered_after_ms: Option<u64>,
}

fn event_fields(event: DiagEvent) -> EventFields {
    match event {
        DiagEvent::TickBudgetBreach {
            tick_loop,
            over_ticks,
            last_wall_ms,
            last_mux_wait_ms,
            last_fold_bytes,
            last_spawns,
            wall_ms,
            mux_wait_ms,
            fold_bytes,
            spawns,
            since_ms,
            recovered_after_ms,
            ..
        } => EventFields {
            tick_loop,
            over_ticks,
            last_wall_ms,
            last_mux_wait_ms,
            last_fold_bytes,
            last_spawns,
            wall_ms,
            mux_wait_ms,
            fold_bytes,
            spawns,
            since_ms,
            recovered_after_ms,
        },
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn under_budget_stream_stays_silent() {
    let mut meter = meter(TickLoop::Fetch);

    for at_ms in 0..10 {
        assert_eq!(
            meter.finish_sample(under(), &PassSteps::default(), at_ms),
            None
        );
    }

    assert_eq!(meter.streak, 0);
}

#[test]
fn short_over_budget_streak_resets_without_record() {
    let mut meter = meter(TickLoop::Fetch);

    for at_ms in 0..TICK_BUDGET_BREACH_TICKS - 1 {
        assert_eq!(
            meter.finish_sample(over_wall(), &PassSteps::default(), u64::from(at_ms)),
            None
        );
    }

    assert_eq!(
        meter.finish_sample(under(), &PassSteps::default(), 99),
        None
    );
    assert_eq!(meter.streak, 0);
}

#[test]
fn threshold_consecutive_ticks_emit_active_breach_with_worst_values() {
    let mut meter = meter(TickLoop::Fetch);
    for at_ms in 10..10 + TICK_BUDGET_BREACH_TICKS - 1 {
        assert_eq!(
            meter.finish_sample(
                sample(DEFAULT_WALL_MS + u64::from(at_ms), 0, 1),
                &PassSteps::default(),
                u64::from(at_ms)
            ),
            None
        );
    }

    let event = meter
        .finish_sample(
            sample(
                DEFAULT_WALL_MS + 1,
                TICK_FOLD_BYTES_BUDGET + 5,
                TICK_SPAWN_BUDGET + 2,
            ),
            &PassSteps::default(),
            14,
        )
        .expect("threshold breach");

    assert_eq!(
        event_fields(event),
        EventFields {
            tick_loop: TickLoop::Fetch,
            over_ticks: TICK_BUDGET_BREACH_TICKS,
            last_wall_ms: DEFAULT_WALL_MS + 1,
            last_mux_wait_ms: 0,
            last_fold_bytes: TICK_FOLD_BYTES_BUDGET + 5,
            last_spawns: TICK_SPAWN_BUDGET + 2,
            wall_ms: DEFAULT_WALL_MS + 13,
            mux_wait_ms: 0,
            fold_bytes: TICK_FOLD_BYTES_BUDGET + 5,
            spawns: TICK_SPAWN_BUDGET + 2,
            since_ms: 10,
            recovered_after_ms: None,
        }
    );
}

#[test]
fn persistent_breach_keeps_emitting_active_records() {
    let mut meter = meter(TickLoop::Fetch);
    for at_ms in 10..10 + TICK_BUDGET_BREACH_TICKS {
        let _ = meter.finish_sample(over_wall(), &PassSteps::default(), u64::from(at_ms));
    }

    let event = meter
        .finish_sample(
            sample(DEFAULT_WALL_MS + 50, 0, 0),
            &PassSteps::default(),
            20,
        )
        .expect("persistent breach");

    assert_eq!(
        event_fields(event),
        EventFields {
            tick_loop: TickLoop::Fetch,
            over_ticks: TICK_BUDGET_BREACH_TICKS + 1,
            last_wall_ms: DEFAULT_WALL_MS + 50,
            last_mux_wait_ms: 0,
            last_fold_bytes: 0,
            last_spawns: 0,
            wall_ms: DEFAULT_WALL_MS + 50,
            mux_wait_ms: 0,
            fold_bytes: 0,
            spawns: 0,
            since_ms: 10,
            recovered_after_ms: None,
        }
    );
}

#[test]
fn recovery_emits_info_once_and_resets() {
    let mut meter = meter(TickLoop::CacheRefresh);
    for at_ms in 10..10 + TICK_BUDGET_BREACH_TICKS {
        let _ = meter.finish_sample(over_wall(), &PassSteps::default(), u64::from(at_ms));
    }

    for at_ms in 30..30 + TICK_BUDGET_BREACH_TICKS - 1 {
        assert_eq!(
            meter.finish_sample(under(), &PassSteps::default(), u64::from(at_ms)),
            None
        );
    }
    let event = meter
        .finish_sample(
            under(),
            &PassSteps::default(),
            30 + u64::from(TICK_BUDGET_BREACH_TICKS - 1),
        )
        .expect("recovery after active breach");

    assert_eq!(
        event_fields(event),
        EventFields {
            tick_loop: TickLoop::CacheRefresh,
            over_ticks: TICK_BUDGET_BREACH_TICKS,
            last_wall_ms: 1,
            last_mux_wait_ms: 0,
            last_fold_bytes: 0,
            last_spawns: 0,
            wall_ms: DEFAULT_WALL_MS + 1,
            mux_wait_ms: 0,
            fold_bytes: 0,
            spawns: 0,
            since_ms: 10,
            recovered_after_ms: Some(24),
        }
    );
    assert_eq!(
        meter.finish_sample(under(), &PassSteps::default(), 35),
        None
    );
    assert_eq!(meter.streak, 0);
}

#[test]
fn active_breach_requires_symmetric_under_budget_recovery_streak() {
    let mut meter = meter(TickLoop::Fetch);
    for at_ms in 10..10 + TICK_BUDGET_BREACH_TICKS {
        let _ = meter.finish_sample(
            sample(DEFAULT_WALL_MS + 1, TICK_FOLD_BYTES_BUDGET + 9, 0),
            &PassSteps::default(),
            u64::from(at_ms),
        );
    }

    assert_eq!(
        meter.finish_sample(under(), &PassSteps::default(), 20),
        None
    );

    let mut event = None;
    for at_ms in 21..21 + TICK_BUDGET_BREACH_TICKS {
        event = meter.finish_sample(
            sample(DEFAULT_WALL_MS + 50, 0, 0),
            &PassSteps::default(),
            u64::from(at_ms),
        );
    }
    let event = event.expect("active breach continues after one under-budget tick");

    assert_eq!(
        event_fields(event),
        EventFields {
            tick_loop: TickLoop::Fetch,
            over_ticks: TICK_BUDGET_BREACH_TICKS * 2,
            last_wall_ms: DEFAULT_WALL_MS + 50,
            last_mux_wait_ms: 0,
            last_fold_bytes: 0,
            last_spawns: 0,
            wall_ms: DEFAULT_WALL_MS + 50,
            mux_wait_ms: 0,
            fold_bytes: TICK_FOLD_BYTES_BUDGET + 9,
            spawns: 0,
            since_ms: 10,
            recovered_after_ms: None,
        }
    );
}

#[test]
fn each_metric_can_trip_the_budget() {
    for sample in [
        sample(DEFAULT_WALL_MS + 1, 0, 0),
        sample_with_mux(
            TICK_MUX_WAIT_BUDGET_MS + 1,
            TICK_MUX_WAIT_BUDGET_MS + 1,
            0,
            0,
        ),
        sample(0, TICK_FOLD_BYTES_BUDGET + 1, 0),
        sample(0, 0, TICK_SPAWN_BUDGET + 1),
    ] {
        let mut meter = meter(TickLoop::Fetch);
        let mut event = None;
        for at_ms in 0..TICK_BUDGET_BREACH_TICKS {
            event = meter.finish_sample(sample, &PassSteps::default(), u64::from(at_ms));
        }
        assert!(event.is_some());
    }
}

#[test]
fn mux_wait_under_its_budget_does_not_trip_wall_budget() {
    let mut meter = meter(TickLoop::Fetch);
    let sample = sample_with_mux(DEFAULT_WALL_MS + 1_000, 1_500, 0, 0);
    for at_ms in 0..TICK_BUDGET_BREACH_TICKS {
        assert_eq!(
            meter.finish_sample(sample, &PassSteps::default(), u64::from(at_ms)),
            None
        );
    }
    assert_eq!(meter.streak, 0);
}

#[test]
fn wall_budget_tracks_configured_tick_duration() {
    let mut default_tick = TickMeter::new(TickLoop::Fetch, Duration::from_secs(1));
    let mut long_tick = TickMeter::new(TickLoop::Fetch, Duration::from_secs(10));
    let sample = sample(1_500, 0, 0);

    let mut default_event = None;
    let mut long_event = None;
    for at_ms in 0..TICK_BUDGET_BREACH_TICKS {
        default_event = default_tick.finish_sample(sample, &PassSteps::default(), u64::from(at_ms));
        long_event = long_tick.finish_sample(sample, &PassSteps::default(), u64::from(at_ms));
    }

    let default_event = default_event.expect("1.5s exceeds a 1s tick");
    assert!(long_event.is_none());
    match default_event {
        DiagEvent::TickBudgetBreach { budget_wall_ms, .. } => {
            assert_eq!(budget_wall_ms, DEFAULT_WALL_MS);
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert_eq!(long_tick.streak, 0);
}

fn map(pairs: &[(&str, u64)]) -> BTreeMap<String, u64> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), *value))
        .collect()
}

fn pass_steps(entries: &[(&'static str, u64, Duration)]) -> PassSteps {
    PassSteps {
        steps: entries
            .iter()
            .map(|&(name, spawns, wall)| (name, StepWork { spawns, wall }))
            .collect(),
    }
}

fn breakdowns(event: DiagEvent) -> (BTreeMap<String, u64>, BTreeMap<String, u64>) {
    match event {
        DiagEvent::TickBudgetBreach {
            spawns_by_step,
            wall_ms_by_step,
            ..
        } => (spawns_by_step, wall_ms_by_step),
        other => panic!("unexpected event: {other:?}"),
    }
}

fn breach_event(tick_loop: TickLoop, sample: TickSample, steps: &PassSteps) -> DiagEvent {
    let mut meter = meter(tick_loop);
    let mut event = None;
    for at_ms in 0..TICK_BUDGET_BREACH_TICKS {
        event = meter.finish_sample(sample, steps, u64::from(at_ms));
    }
    event.expect("breach at threshold")
}

#[test]
fn breach_and_recovery_carry_the_worst_spawn_and_worst_wall_breakdowns() {
    let mut meter = meter(TickLoop::CacheRefresh);
    let ms = Duration::from_millis;
    let passes = [
        (
            sample(1_500, 0, 10),
            pass_steps(&[("diff_stats", 10, ms(1_200)), ("accounts", 0, ms(200))]),
        ),
        (
            sample(1_200, 0, 40),
            pass_steps(&[("diff_stats", 30, ms(800)), ("pr_states", 10, ms(350))]),
        ),
        (
            sample(12_000, 0, 0),
            pass_steps(&[
                ("accounts", 0, ms(9_500)),
                ("spending", 0, ms(2_000)),
                ("quiet", 0, Duration::from_micros(900)),
            ]),
        ),
        (
            sample(12_000, 0, 40),
            pass_steps(&[("pipeline", 40, ms(12_000))]),
        ),
        (sample(1_100, 0, 5), pass_steps(&[("budget", 5, ms(1_000))])),
    ];
    let mut event = None;
    for (at_ms, (tick, pass)) in (10..).zip(passes) {
        event = meter.finish_sample(tick, &pass, at_ms);
    }
    let event = event.expect("threshold breach");
    let (spawns_by_step, wall_ms_by_step) = breakdowns(event.clone());
    assert_eq!(
        spawns_by_step,
        map(&[("diff_stats", 30), ("pr_states", 10)]),
        "the first pass to reach the worst spawn count keeps its spawn breakdown"
    );
    assert_eq!(
        wall_ms_by_step,
        map(&[("accounts", 9_500), ("other", 500), ("spending", 2_000)]),
        "the first pass to reach the worst wall keeps its wall breakdown, omitting sub-ms steps"
    );
    let DiagEvent::TickBudgetBreach {
        spawns, wall_ms, ..
    } = event
    else {
        unreachable!();
    };
    assert_eq!(spawns_by_step.values().sum::<u64>(), spawns);
    assert_eq!(wall_ms_by_step.values().sum::<u64>(), wall_ms);

    let mut recovery = None;
    for at_ms in 30..30 + TICK_BUDGET_BREACH_TICKS {
        recovery = meter.finish_sample(under(), &PassSteps::default(), u64::from(at_ms));
    }
    assert_eq!(
        breakdowns(recovery.expect("recovery")),
        (spawns_by_step, wall_ms_by_step)
    );
    assert!(
        meter.worst_spawn_pass.steps.is_empty(),
        "recovery resets the spawn breakdown"
    );
    assert!(
        meter.worst_wall_pass.steps.is_empty(),
        "recovery resets the wall breakdown"
    );
}

#[test]
fn zero_spawn_slow_streak_tracks_worst_wall_and_short_streak_resets_both() {
    let mut meter = meter(TickLoop::CacheRefresh);
    let ms = Duration::from_millis;

    // A short over-budget streak followed by an under-budget tick clears both
    // kept passes while retaining their buffer capacity for later streaks.
    let _ = meter.finish_sample(
        sample(5_000, 0, 40),
        &pass_steps(&[("diff_stats", 40, ms(4_500)), ("accounts", 0, ms(400))]),
        1,
    );
    assert!(!meter.worst_spawn_pass.steps.is_empty());
    assert!(!meter.worst_wall_pass.steps.is_empty());
    let wall_cap = meter.worst_wall_pass.steps.capacity();
    assert!(wall_cap >= 2);
    assert_eq!(meter.finish_sample(under(), &PassSteps::default(), 2), None);
    assert!(meter.worst_spawn_pass.steps.is_empty());
    assert!(meter.worst_wall_pass.steps.is_empty());

    // Live case: zero spawns across the streak, wall grows to a later slow pass.
    let passes = [
        (
            sample(2_000, 0, 0),
            pass_steps(&[("accounts", 0, ms(1_800))]),
        ),
        (
            sample(4_000, 0, 0),
            pass_steps(&[("spending", 0, ms(3_900))]),
        ),
        (
            sample(15_000, 0, 0),
            pass_steps(&[("pr_states", 0, ms(14_200))]),
        ),
        (
            sample(15_000, 0, 0),
            pass_steps(&[("trunk", 0, ms(15_000))]),
        ),
        (sample(1_500, 0, 0), pass_steps(&[("budget", 0, ms(1_400))])),
    ];
    let mut event = None;
    for (at_ms, (tick, pass)) in (10..).zip(passes) {
        event = meter.finish_sample(tick, &pass, at_ms);
    }
    let event = event.expect("zero-spawn wall breach");
    let (spawns_by_step, wall_ms_by_step) = breakdowns(event);
    assert!(spawns_by_step.is_empty());
    assert_eq!(
        wall_ms_by_step,
        map(&[("other", 800), ("pr_states", 14_200)])
    );
    assert_eq!(wall_ms_by_step.values().sum::<u64>(), 15_000);
    assert_eq!(
        meter.worst_wall_pass.steps.capacity(),
        wall_cap,
        "replacing worst_wall_pass via clone_from must reuse its buffer"
    );
}

#[test]
fn only_the_cache_refresh_loop_keeps_a_breakdown_and_names_the_remainder() {
    let ms = Duration::from_millis;
    let named = pass_steps(&[
        ("diff_stats", 30, ms(1_200)),
        ("sub_ms", 0, Duration::from_micros(999)),
        ("zero", 0, Duration::ZERO),
    ]);

    // Remainder appears when total exceeds named steps, and sub-ms/zero steps are omitted.
    let (spawns, wall) = breakdowns(breach_event(
        TickLoop::CacheRefresh,
        sample(1_500, 0, 34),
        &named,
    ));
    assert_eq!(spawns, map(&[("diff_stats", 30), ("other", 4)]));
    assert_eq!(wall, map(&[("diff_stats", 1_200), ("other", 300)]));

    // Exact match omits `other` in both maps.
    let (spawns, wall) = breakdowns(breach_event(
        TickLoop::CacheRefresh,
        sample(1_200, 0, 30),
        &named,
    ));
    assert_eq!(spawns, map(&[("diff_stats", 30)]));
    assert_eq!(wall, map(&[("diff_stats", 1_200)]));

    // Per-step millisecond truncation joins `other`, and zero total wall leaves the map empty.
    let truncated = pass_steps(&[
        ("a", 0, Duration::from_micros(600)),
        ("b", 0, Duration::from_micros(600)),
    ]);
    let (_, wall) = breakdowns(breach_event(
        TickLoop::CacheRefresh,
        sample(1_002, 0, 0),
        &truncated,
    ));
    assert_eq!(wall, map(&[("other", 1_002)]));

    // A step name recorded twice in one pass sums in both maps.
    let repeated = pass_steps(&[("git", 1, ms(600)), ("git", 2, ms(700))]);
    let (spawns, wall) = breakdowns(breach_event(
        TickLoop::CacheRefresh,
        sample(1_300, 0, 3),
        &repeated,
    ));
    assert_eq!(spawns, map(&[("git", 3)]));
    assert_eq!(wall, map(&[("git", 1_300)]));

    let (_, zero_wall) = breakdowns(breach_event(
        TickLoop::CacheRefresh,
        sample(0, TICK_FOLD_BYTES_BUDGET + 1, 0),
        &truncated,
    ));
    assert!(zero_wall.is_empty());

    // Fetch loop keeps neither map even if step data is passed.
    let (fetch_spawns, fetch_wall) =
        breakdowns(breach_event(TickLoop::Fetch, sample(1_500, 0, 34), &named));
    assert!(fetch_spawns.is_empty());
    assert!(fetch_wall.is_empty());
}

#[test]
fn pass_steps_attribute_lane_spawns_and_wall_to_the_step_that_made_them() {
    crate::lane::set(WorkLane::CacheRefresh);
    let mut pass = PassSteps::default();
    let (value, inner) = pass.step("git", || {
        crate::lane::count_spawn();
        crate::lane::count_spawn();
        let started = Instant::now();
        std::thread::sleep(Duration::from_millis(5));
        (7, started.elapsed())
    });
    pass.step("quiet", || ());
    pass.step("pr_states", crate::lane::count_spawn);
    assert_eq!(value, 7);

    let (name, git_work) = pass.steps[0];
    assert_eq!((name, git_work.spawns), ("git", 2));
    assert!(
        git_work.wall >= inner,
        "git wall {:?} must cover the work inside the step {:?}",
        git_work.wall,
        inner
    );

    let git_ms = duration_ms(git_work.wall);
    let (spawns, wall) = breakdowns(breach_event(
        TickLoop::CacheRefresh,
        sample(git_ms + DEFAULT_WALL_MS + 100, 0, 3),
        &pass,
    ));
    assert_eq!(spawns, map(&[("git", 2), ("pr_states", 1)]));
    assert_eq!(wall.get("git").copied(), Some(git_ms));
    assert_eq!(wall.values().sum::<u64>(), git_ms + DEFAULT_WALL_MS + 100);
}
