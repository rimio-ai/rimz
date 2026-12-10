//! Producer tick budget meter.
//!
//! The meter observes producer work and records diagnostics only; producer ticks
//! proceed unchanged. The budgets live beside the detector and are maintained
//! with the cost map in `docs/internals/performance.md`.
//! Counter deltas are scoped by producer lane so concurrent fetch and cache
//! refresh work attribute their forks and store reads to the loop that caused
//! them. The same consecutive-tick window filters both breach start and
//! recovery, so one cheap tick inside a saturated episode does not flap the
//! diagnostic identity.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::diag::DiagSink;
use crate::diag::record::{DiagEvent, TickLoop};
use crate::lane::WorkLane;

/// Lifecycle frames are pinned under 1KiB; a 100-agent burst folds about 100KiB,
/// and warm unchanged logs fold zero bytes. Cold catch-up trips one tick only.
const TICK_FOLD_BYTES_BUDGET: u64 = 256 * 1024;
/// Warm produce with fresh inputs is pinned at zero spawns; a host git pass
/// refreshes at most one wave of worktrees, so a backlog spreads over passes
/// rather than bursting past this in one.
const TICK_SPAWN_BUDGET: u64 = 32;
/// Mux subprocess wait budget. Mux waits are accounted separately from
/// in-process work.
const TICK_MUX_WAIT_BUDGET_MS: u64 = 5_000;
/// Consecutive over-budget ticks required before a diagnostic. The streak window
/// filters one-off IO stalls like the health-alert and observer windows do.
const TICK_BUDGET_BREACH_TICKS: u32 = 5;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TickSample {
    wall_ms: u64,
    mux_wait_ms: u64,
    fold_bytes: u64,
    spawns: u64,
}

impl TickSample {
    fn exceeds_budget(self, budget_wall_ms: u64) -> bool {
        self.wall_ms.saturating_sub(self.mux_wait_ms) > budget_wall_ms
            || self.mux_wait_ms > TICK_MUX_WAIT_BUDGET_MS
            || self.fold_bytes > TICK_FOLD_BYTES_BUDGET
            || self.spawns > TICK_SPAWN_BUDGET
    }

    fn max(self, other: Self) -> Self {
        Self {
            wall_ms: self.wall_ms.max(other.wall_ms),
            mux_wait_ms: self.mux_wait_ms.max(other.mux_wait_ms),
            fold_bytes: self.fold_bytes.max(other.fold_bytes),
            spawns: self.spawns.max(other.spawns),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TickStart {
    started_at: Instant,
    bytes_read: u64,
    spawns: u64,
    mux_wait_ms: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct TickMeter {
    tick_loop: TickLoop,
    work_lane: WorkLane,
    budget_wall_ms: u64,
    streak: u32,
    under_streak: u32,
    since_ms: u64,
    last: TickSample,
    worst: TickSample,
    /// Named-step counts and wall times of the streak's worst-spawn pass;
    /// `spawns_by_step` is derived from it against `worst.spawns` on emission.
    worst_spawn_pass: PassSteps,
    /// Named-step counts and wall times of the streak's worst-wall pass;
    /// `wall_ms_by_step` is derived from it against `worst.wall_ms` on emission.
    worst_wall_pass: PassSteps,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct StepWork {
    spawns: u64,
    wall: Duration,
}

/// Per-step spawn counts and wall times of one cache-refresh pass, each
/// measured as the lane's spawn-count delta and monotonic elapsed time around
/// the step. Reused across passes so steady-state ticks do not allocate.
#[derive(Debug, Default)]
pub(crate) struct PassSteps {
    steps: Vec<(&'static str, StepWork)>,
}

impl Clone for PassSteps {
    fn clone(&self) -> Self {
        Self {
            steps: self.steps.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        // `#[derive(Clone)]` uses `*self = source.clone()`, which reallocates;
        // `Vec::clone_from` reuses the existing buffer in place.
        self.steps.clone_from(&source.steps);
    }
}

impl PassSteps {
    pub(super) fn clear(&mut self) {
        self.steps.clear();
    }

    pub(super) fn step<T>(&mut self, name: &'static str, run: impl FnOnce() -> T) -> T {
        let lane = crate::lane::current();
        let before = crate::lane::spawn_count(lane);
        let started_at = Instant::now();
        let value = run();
        let wall = started_at.elapsed();
        let spawns = crate::lane::spawn_count(lane).saturating_sub(before);
        self.steps.push((name, StepWork { spawns, wall }));
        value
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.steps.len()
    }

    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.steps.capacity()
    }
}

impl TickMeter {
    /// The wall budget is one configured data tick. At the default one-second
    /// tick this bounds RimZ in-process work. Mux subprocess wait has its own
    /// fixed budget so mux stalls do not hide real fold/enrich regressions.
    pub(crate) fn new(tick_loop: TickLoop, tick: Duration) -> Self {
        Self {
            tick_loop,
            work_lane: work_lane(tick_loop),
            budget_wall_ms: duration_ms(tick),
            streak: 0,
            under_streak: 0,
            since_ms: 0,
            last: TickSample::default(),
            worst: TickSample::default(),
            worst_spawn_pass: PassSteps::default(),
            worst_wall_pass: PassSteps::default(),
        }
    }

    pub(crate) fn begin(&self) -> TickStart {
        TickStart {
            started_at: Instant::now(),
            bytes_read: crate::lane::event_log_bytes_read(self.work_lane),
            spawns: crate::lane::spawn_count(self.work_lane),
            mux_wait_ms: crate::lane::mux_wait_ms(self.work_lane),
        }
    }

    /// `steps` is the pass's named-step spawn and wall breakdown; only the
    /// cache-refresh loop reports it, and work outside any named step (plus
    /// per-step millisecond truncation for wall time) joins each map as `other`.
    pub(crate) fn finish(
        &mut self,
        start: TickStart,
        at_ms: u64,
        steps: &PassSteps,
    ) -> Option<DiagEvent> {
        let sample = TickSample {
            wall_ms: duration_ms(start.started_at.elapsed()),
            mux_wait_ms: crate::lane::mux_wait_ms(self.work_lane).saturating_sub(start.mux_wait_ms),
            fold_bytes: crate::lane::event_log_bytes_read(self.work_lane)
                .saturating_sub(start.bytes_read),
            spawns: crate::lane::spawn_count(self.work_lane).saturating_sub(start.spawns),
        };
        self.finish_sample(sample, steps, at_ms)
    }

    fn finish_sample(
        &mut self,
        sample: TickSample,
        steps: &PassSteps,
        at_ms: u64,
    ) -> Option<DiagEvent> {
        self.last = sample;
        if !sample.exceeds_budget(self.budget_wall_ms) {
            return self.finish_under_budget(at_ms);
        }

        self.under_streak = 0;
        if self.streak == 0 {
            self.since_ms = at_ms;
            self.worst = sample;
            self.worst_spawn_pass.clone_from(steps);
            self.worst_wall_pass.clone_from(steps);
        } else {
            if sample.spawns > self.worst.spawns {
                self.worst_spawn_pass.clone_from(steps);
            }
            if sample.wall_ms > self.worst.wall_ms {
                self.worst_wall_pass.clone_from(steps);
            }
            self.worst = self.worst.max(sample);
        }
        self.streak = self.streak.saturating_add(1);

        (self.streak >= TICK_BUDGET_BREACH_TICKS).then(|| self.event(None))
    }

    fn finish_under_budget(&mut self, at_ms: u64) -> Option<DiagEvent> {
        if self.streak < TICK_BUDGET_BREACH_TICKS {
            self.reset();
            return None;
        }
        self.under_streak = self.under_streak.saturating_add(1);
        if self.under_streak < TICK_BUDGET_BREACH_TICKS {
            return None;
        }
        let event = self.event(Some(at_ms.saturating_sub(self.since_ms)));
        self.reset();
        Some(event)
    }

    fn event(&self, recovered_after_ms: Option<u64>) -> DiagEvent {
        DiagEvent::TickBudgetBreach {
            tick_loop: self.tick_loop,
            over_ticks: self.streak,
            last_wall_ms: self.last.wall_ms,
            last_mux_wait_ms: self.last.mux_wait_ms,
            last_fold_bytes: self.last.fold_bytes,
            last_spawns: self.last.spawns,
            wall_ms: self.worst.wall_ms,
            mux_wait_ms: self.worst.mux_wait_ms,
            fold_bytes: self.worst.fold_bytes,
            spawns: self.worst.spawns,
            budget_wall_ms: self.budget_wall_ms,
            budget_mux_wait_ms: TICK_MUX_WAIT_BUDGET_MS,
            budget_fold_bytes: TICK_FOLD_BYTES_BUDGET,
            budget_spawns: TICK_SPAWN_BUDGET,
            since_ms: self.since_ms,
            recovered_after_ms,
            spawns_by_step: self.step_breakdown(
                &self.worst_spawn_pass,
                self.worst.spawns,
                |work| work.spawns,
            ),
            wall_ms_by_step: self.step_breakdown(
                &self.worst_wall_pass,
                self.worst.wall_ms,
                |work| duration_ms(work.wall),
            ),
        }
    }

    fn step_breakdown(
        &self,
        pass: &PassSteps,
        total: u64,
        metric: impl Fn(StepWork) -> u64,
    ) -> BTreeMap<String, u64> {
        if self.tick_loop != TickLoop::CacheRefresh {
            return BTreeMap::new();
        }
        let mut map = BTreeMap::new();
        let mut named_sum = 0_u64;
        for &(name, work) in &pass.steps {
            let value = metric(work);
            if value > 0 {
                *map.entry(name.to_owned()).or_default() += value;
                named_sum = named_sum.saturating_add(value);
            }
        }
        let other = total.saturating_sub(named_sum);
        if other > 0 {
            *map.entry("other".to_owned()).or_default() += other;
        }
        map
    }

    fn reset(&mut self) {
        self.streak = 0;
        self.under_streak = 0;
        self.since_ms = 0;
        self.last = TickSample::default();
        self.worst = TickSample::default();
        self.worst_spawn_pass.clear();
        self.worst_wall_pass.clear();
    }
}

pub(crate) fn report(diag: &DiagSink, event: DiagEvent) {
    match &event {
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
            recovered_after_ms: None,
            ..
        } if *over_ticks == TICK_BUDGET_BREACH_TICKS => {
            tracing::warn!(
                tick_loop = ?tick_loop,
                last_wall_ms = *last_wall_ms,
                last_mux_wait_ms = *last_mux_wait_ms,
                last_fold_bytes = *last_fold_bytes,
                last_spawns = *last_spawns,
                wall_ms = *wall_ms,
                mux_wait_ms = *mux_wait_ms,
                fold_bytes = *fold_bytes,
                spawns = *spawns,
                "sidebar tick budget breached"
            );
        }
        _ => {}
    }
    diag.emit(event);
}

fn work_lane(tick_loop: TickLoop) -> WorkLane {
    match tick_loop {
        TickLoop::Fetch => WorkLane::Fetch,
        TickLoop::CacheRefresh => WorkLane::CacheRefresh,
    }
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
