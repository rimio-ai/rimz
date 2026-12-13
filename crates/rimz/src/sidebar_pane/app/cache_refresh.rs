//! Host cache refresher: heavy enrichment lanes off the fetch worker.
//!
//! The fetch worker publishes on requests, attention dues and the room backstop.
//! This thread consumes those sampled folds for TTL-gated spending, account,
//! usage, auto-continue and diff-stats refreshes. Timers and daemon repair run
//! even when no fresh fold arrives, so a status flip never waits behind them.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{debug, error};

use crate::diag::record::TickLoop;
use crate::sidebar::meter::TickMeter;
use crate::{RuntimePaths, StatePaths};

use super::RoomConfig;
use super::fetch::{FetchRequest, HostData, Subscribers, WorkspaceFold, room_tick};
use super::timing::tick_for;

const DAEMON_VIEW_REPAIR_TTL: Duration = Duration::from_secs(30);

fn acquire_fold(
    data: &Mutex<HostData>,
    requests: &Sender<FetchRequest>,
    tick: Duration,
) -> std::result::Result<Arc<WorkspaceFold>, String> {
    let views = data
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .views
        .clone();
    let (receiver, requested_at) = {
        let mut locked = views.lock();
        let watched = views.read().watched();
        if let Some(fold) = locked.fresh_fold(Instant::now(), tick, watched) {
            return Ok(fold);
        }
        let requested_at = Instant::now();
        requests
            .send(FetchRequest::default())
            .map_err(|error| error.to_string())?;
        let receiver = locked.wait_for_fold(requested_at);
        (receiver, requested_at)
    };
    receiver
        .recv_timeout(tick.saturating_sub(requested_at.elapsed()))
        .map_err(|error| format!("waiting for sidebar fold: {error}"))?
}

struct PassMeter<'a> {
    meter: &'a mut TickMeter,
    diag: &'a crate::diag::DiagSink,
    state: &'a mut crate::sidebar::refresh::ProducerRefreshState,
}

fn metered_refresh_pass(
    data: &Mutex<HostData>,
    requests: &Sender<FetchRequest>,
    tick: Duration,
    pass_meter: &mut PassMeter<'_>,
    refresh: impl FnOnce(
        &WorkspaceFold,
        &mut crate::sidebar::refresh::ProducerRefreshState,
    ) -> crate::sidebar::produce::Result<()>,
    fire_timers: impl FnOnce(),
    daemon_view_repair: impl FnOnce(),
) -> std::result::Result<(), String> {
    let fold = match acquire_fold(data, requests, tick) {
        Ok(fold) => fold,
        Err(err) => {
            pass_meter.state.clear_pass_steps();
            fire_timers();
            daemon_view_repair();
            return Err(err);
        }
    };
    pass_meter.state.clear_pass_steps();
    let tick_start = pass_meter.meter.begin();
    let outcome = super::with_produce_panic_diagnostic_suppressed(|| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            refresh(&fold, pass_meter.state)
        }))
    });
    match outcome {
        Ok(result) => {
            pass_meter.state.step_pass("fire_timers", fire_timers);
            pass_meter
                .state
                .step_pass("daemon_view_repair", daemon_view_repair);
            if let Some(event) = pass_meter.meter.finish(
                tick_start,
                crate::utils::time::unix_now_ms(),
                pass_meter.state.pass_steps(),
            ) {
                crate::sidebar::meter::report(pass_meter.diag, event);
            }
            result.map_err(|err| err.to_string())
        }
        Err(payload) => {
            let message = super::panic_payload_message(payload.as_ref(), "unknown panic payload");
            error!(panic = %message, "sidebar spending cache refresh panicked");
            pass_meter.state.clear_pass_steps();
            fire_timers();
            daemon_view_repair();
            Err(format!("sidebar cache refresh panicked: {message}"))
        }
    }
}

#[cfg(test)]
fn refresh_pass(
    data: &Mutex<HostData>,
    requests: &Sender<FetchRequest>,
    tick: Duration,
    refresh: impl FnOnce(&WorkspaceFold) -> crate::sidebar::produce::Result<()>,
    maintain: impl FnOnce(),
) -> std::result::Result<(), String> {
    let mut meter = TickMeter::new(TickLoop::CacheRefresh, tick);
    let diag = crate::diag::DiagSink::disabled();
    let mut refresh_state = crate::sidebar::refresh::ProducerRefreshState::default();
    let mut pass_meter = PassMeter {
        meter: &mut meter,
        diag: &diag,
        state: &mut refresh_state,
    };
    metered_refresh_pass(
        data,
        requests,
        tick,
        &mut pass_meter,
        |fold, _| refresh(fold),
        maintain,
        || (),
    )
}

/// Read the room's live data tick, or skip work while no pane subscribes.
pub(super) fn spawn(
    config: RoomConfig,
    runtime: RuntimePaths,
    diag: crate::diag::DiagSink,
    data: Arc<Mutex<HostData>>,
    requests: Sender<FetchRequest>,
    subscribers: Subscribers,
) -> JoinHandle<()> {
    std::thread::spawn(move || refresh_loop(config, runtime, diag, data, requests, subscribers))
}

fn refresh_tick(subscribers: &Subscribers) -> Option<Duration> {
    room_tick(
        subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values(),
    )
}

fn refresh_loop(
    config: RoomConfig,
    runtime: RuntimePaths,
    diag: crate::diag::DiagSink,
    data: Arc<Mutex<HostData>>,
    requests: Sender<FetchRequest>,
    subscribers: Subscribers,
) {
    crate::lane::set(crate::lane::WorkLane::CacheRefresh);
    let mut meter = TickMeter::new(TickLoop::CacheRefresh, tick_for(config.tick_seconds));
    let daemon_backend = crate::mux::backend_for(config.mux);
    let mut daemon_tracker = crate::daemon_view::DaemonRepairTracker::new(
        config.workspace_id.clone(),
        config.session_name.clone(),
    );
    let mut daemon_checked_at = Instant::now() - DAEMON_VIEW_REPAIR_TTL;
    let mut refresh_state = crate::sidebar::refresh::ProducerRefreshState::default();
    let mut last_message_sweep = None;
    let idle_interval = tick_for(config.tick_seconds);
    let mut interval = refresh_tick(&subscribers).unwrap_or(idle_interval);
    loop {
        std::thread::sleep(interval);
        // Read after the sleep: membership may have changed during it, and this
        // read sets both the pass's budget and the next sleep.
        let Some(tick) = refresh_tick(&subscribers) else {
            interval = idle_interval;
            continue;
        };
        interval = tick;
        let state = StatePaths::for_workspace(config.workspace_id.clone());
        let mut pass_meter = PassMeter {
            meter: &mut meter,
            diag: &diag,
            state: &mut refresh_state,
        };
        let result = metered_refresh_pass(
            &data,
            &requests,
            interval,
            &mut pass_meter,
            |fold, refresh_state| {
                let state = state?;
                crate::sidebar::produce::refresh_producer_caches(
                    fold.workspace.clone(),
                    fold.frame.as_deref(),
                    &state,
                    &runtime,
                    &diag,
                    refresh_state,
                )
            },
            || {
                let now = jiff::Timestamp::now().to_zoned_datetime(config.timezone.clone());
                fire_timers(&runtime, config.mux, &now, &mut last_message_sweep);
            },
            || {
                if daemon_checked_at.elapsed() >= DAEMON_VIEW_REPAIR_TTL {
                    daemon_checked_at = Instant::now();
                    let inputs = data
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .inputs
                        .clone();
                    daemon_tracker.maintain(
                        daemon_backend.as_ref(),
                        inputs.as_ref().map(|inputs| inputs.frame.as_ref()),
                    );
                }
            },
        );
        if let Err(err) = result {
            debug!(error = %err, "sidebar cache refresh skipped or failed");
        }
    }
}

pub(super) fn fire_timers(
    runtime: &RuntimePaths,
    mux: crate::ids::MuxName,
    now: &jiff::ZonedDateTime,
    last_message_sweep: &mut Option<(jiff::Timestamp, jiff::Timestamp)>,
) {
    let ci_source = crate::harness::when::CiSource::read(runtime);
    crate::harness::schedule::fire::fire_due_tasks(
        runtime,
        None,
        now,
        crate::harness::schedule::fire::LoopRunHost::Detached,
        Some(&ci_source),
    );
    crate::message::fire::wake_due_messages(runtime, mux, now, last_message_sweep);
}

#[cfg(test)]
mod tests;
