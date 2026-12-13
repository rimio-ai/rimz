use super::*;
use crate::sidebar_pane::app::fetch::{FetchMode, FetchPhase, FetchUpdate, SnapshotSource};
use crate::sidebar_pane::app::views::Views;
use crate::testkit::host_pass::{Counter, thread_counters};
use std::cell::Cell;
use std::sync::mpsc::channel;

fn fold(sampled_at: Instant) -> Arc<WorkspaceFold> {
    Arc::new(WorkspaceFold {
        sampled_at,
        workspace: crate::sidebar::enrich::WorkspaceSnapshot(
            super::super::fixtures::agent_snapshot(&super::super::fixtures::workspace()),
        ),
        frame: None,
    })
}

fn publish(views: &mut Views, fold: Arc<WorkspaceFold>) {
    views.publish(
        FetchUpdate::Fold {
            fold,
            phase: FetchPhase::Interim,
            source: SnapshotSource::Cached,
        },
        Instant::now(),
    );
}

#[test]
fn fold_freshness_excludes_tick_equality() {
    let tick = Duration::from_secs(1);
    let now = Instant::now();
    let mut views = Views::default();
    for (watched, limit) in [(false, 6 * tick), (true, 2 * tick)] {
        let fresh: Vec<_> = [limit - Duration::from_nanos(1), limit, limit + tick]
            .into_iter()
            .map(|age| {
                publish(&mut views, fold(now - age));
                views.fresh_fold(now, tick, watched).is_some()
            })
            .collect();
        assert_eq!(fresh, [true, false, false], "watched={watched}");
    }
}

#[test]
fn folds_inside_the_room_interval_plus_tick_need_no_request() {
    let tick = Duration::from_secs(1);
    let accepted: Vec<_> = [(false, 5_500), (true, 1_500)]
        .into_iter()
        .map(|(watched, age_ms)| {
            let data = Mutex::new(HostData::default());
            let views = data.lock().unwrap().views.clone();
            if watched {
                views.lock().presentation(
                    &crate::PaneId::from_parts(crate::MuxName::Zellij, "sidebar"),
                    Instant::now(),
                    true,
                );
            }
            let retained = fold(Instant::now() - Duration::from_millis(age_ms));
            publish(&mut views.lock(), retained.clone());
            let (requests, pending) = channel();
            let result = acquire_fold(&data, &requests, tick);
            (
                result.is_ok_and(|acquired| Arc::ptr_eq(&acquired, &retained)),
                pending.try_iter().count(),
            )
        })
        .collect();
    assert_eq!(accepted, [(true, 0), (true, 0)]);
}

#[test]
fn fresh_fold_runs_heavy_lanes_without_another_fold_or_request() {
    let data = Mutex::new(HostData::default());
    let retained = fold(Instant::now());
    publish(&mut data.lock().unwrap().views.lock(), retained.clone());
    let (requests, pending) = channel();
    let refreshed = Cell::new(false);
    let maintained = Cell::new(false);
    let counts = thread_counters();
    let before = counts.get(Counter::HostFold);
    let result = refresh_pass(
        &data,
        &requests,
        Duration::from_secs(60),
        |acquired| {
            refreshed.set(std::ptr::eq(acquired, retained.as_ref()));
            Ok(())
        },
        || maintained.set(true),
    );
    assert!(result.is_ok(), "refresh failed: {result:?}");
    assert!(
        refreshed.get(),
        "heavy lanes must consume the retained fold"
    );
    assert!(maintained.get(), "timers and daemon repair must run");
    assert_eq!(counts.get(Counter::HostFold) - before, 0);
    assert_eq!(pending.try_iter().count(), 0);
}

#[test]
fn stale_fold_waits_for_the_first_post_request_sample() {
    let data = Arc::new(Mutex::new(HostData::default()));
    let tick = Duration::from_secs(1);
    let old = fold(Instant::now() - 6 * tick);
    publish(&mut data.lock().unwrap().views.lock(), old.clone());
    let (requests, pending) = channel::<FetchRequest>();
    let worker_data = data.clone();
    let worker = std::thread::spawn(move || {
        let Ok(request) = pending.recv_timeout(Duration::from_secs(2)) else {
            return None;
        };
        assert_eq!(request.mode(), FetchMode::Normal);
        let first = fold(Instant::now());
        let views = worker_data.lock().unwrap().views.clone();
        let mut views = views.lock();
        publish(&mut views, old);
        publish(&mut views, first.clone());
        publish(&mut views, fold(Instant::now()));
        assert_eq!(pending.try_iter().count(), 0, "request only once per pass");
        Some(first)
    });
    let acquired = acquire_fold(&data, &requests, tick);
    let first = worker.join().unwrap();
    assert!(
        acquired.is_ok(),
        "stale fold was not refreshed: {:?}",
        acquired.as_ref().err()
    );
    assert!(Arc::ptr_eq(&acquired.unwrap(), &first.unwrap()));
}

#[test]
fn cold_host_uses_the_workers_first_frameless_fold() {
    let data = Arc::new(Mutex::new(HostData::default()));
    let (requests, pending) = channel();
    let worker_data = data.clone();
    let worker = std::thread::spawn(move || {
        if pending.recv_timeout(Duration::from_secs(2)).is_err() {
            return;
        }
        publish(
            &mut worker_data.lock().unwrap().views.lock(),
            fold(Instant::now()),
        );
    });
    let acquired = acquire_fold(&data, &requests, Duration::from_secs(1));
    worker.join().unwrap();
    assert!(
        acquired.is_ok(),
        "cold host did not acquire a fold: {:?}",
        acquired.as_ref().err()
    );
    assert!(acquired.unwrap().frame.is_none());
}

#[test]
fn failure_skips_heavy_lanes_but_not_maintenance_even_if_success_follows() {
    let data = Arc::new(Mutex::new(HostData::default()));
    let (requests, pending) = channel();
    let worker_data = data.clone();
    let worker = std::thread::spawn(move || {
        if pending.recv_timeout(Duration::from_secs(2)).is_err() {
            return;
        }
        let views = worker_data.lock().unwrap().views.clone();
        let mut views = views.lock();
        views.publish(
            FetchUpdate::Failed {
                error: "worker failed".into(),
            },
            Instant::now(),
        );
        publish(&mut views, fold(Instant::now()));
    });
    let refreshed = Cell::new(false);
    let maintained = Cell::new(false);
    let result = refresh_pass(
        &data,
        &requests,
        Duration::from_secs(1),
        |_| {
            refreshed.set(true);
            Ok(())
        },
        || maintained.set(true),
    );
    worker.join().unwrap();
    assert_eq!(result, Err("worker failed".into()));
    assert!(!refreshed.get(), "a failed publication skips heavy lanes");
    assert!(maintained.get(), "timers and daemon repair must still run");
}

#[test]
fn missing_publication_waits_one_tick_and_still_runs_maintenance() {
    let data = Mutex::new(HostData::default());
    let (requests, pending) = channel();
    let tick = Duration::from_millis(30);
    let refreshed = Cell::new(false);
    let maintained = Cell::new(false);
    let started = Instant::now();
    let result = refresh_pass(
        &data,
        &requests,
        tick,
        |_| {
            refreshed.set(true);
            Ok(())
        },
        || maintained.set(true),
    );
    assert!(result.is_err(), "a timeout must skip the pass");
    assert!(
        started.elapsed() >= tick,
        "giving up must wait the full tick"
    );
    assert!(!refreshed.get());
    assert!(maintained.get(), "timers and daemon repair must still run");
    assert_eq!(pending.try_iter().count(), 1);
}

#[test]
fn heavy_lane_panic_does_not_stop_maintenance_or_the_next_pass() {
    let data = Mutex::new(HostData::default());
    publish(&mut data.lock().unwrap().views.lock(), fold(Instant::now()));
    let (requests, _pending) = channel();
    let maintained = Cell::new(0);
    let failed = refresh_pass(
        &data,
        &requests,
        Duration::from_secs(60),
        |_| panic!("heavy lane panic"),
        || maintained.set(maintained.get() + 1),
    );
    assert!(
        failed
            .as_ref()
            .is_err_and(|error| error.contains("heavy lane panic")),
        "panic must be isolated: {failed:?}"
    );
    let next = refresh_pass(
        &data,
        &requests,
        Duration::from_secs(60),
        |_| Ok(()),
        || maintained.set(maintained.get() + 1),
    );
    assert!(next.is_ok(), "next pass must recover: {next:?}");
    assert_eq!(maintained.get(), 2);
}

fn subscriber(id: &str, tick_seconds: u64) -> super::super::fetch::Subscriber {
    super::super::fetch::Subscriber {
        mirror_offer: Arc::default(),
        deferred_revision: Arc::default(),
        instance_id: crate::SidebarInstanceId::parse(&format!("sb_{id:0>32}")).unwrap(),
        own_pane: crate::PaneId::from_parts(crate::MuxName::Zellij, format!("terminal_{id}")),
        tick_seconds,
        completion: Arc::default(),
        wake: std::sync::mpsc::sync_channel(1).0,
    }
}

#[test]
fn a_younger_faster_pane_sets_the_refresh_budget() {
    let subscribers = Subscribers::default();
    for subscriber in [subscriber("01", 60), subscriber("02", 1)] {
        subscribers
            .lock()
            .unwrap()
            .insert(subscriber.instance_id.as_str().to_owned(), subscriber);
    }
    let data = Mutex::new(HostData::default());
    let views = data.lock().unwrap().views.clone();
    views.lock().presentation(
        &crate::PaneId::from_parts(crate::MuxName::Zellij, "terminal_02"),
        Instant::now(),
        true,
    );
    publish(
        &mut views.lock(),
        fold(Instant::now() - Duration::from_secs(3)),
    );
    let (requests, pending) = channel();
    let tick = refresh_tick(&subscribers).expect("a subscribed room has a tick");
    let started = Instant::now();
    let result = refresh_pass(&data, &requests, tick, |_| Ok(()), || ());
    let waited = started.elapsed();
    assert_eq!(
        (result.is_err(), pending.try_iter().count()),
        (true, 1),
        "a 3 s old fold is stale at the room's 1 s tick (budget {tick:?})"
    );
    assert!(waited < Duration::from_secs(2), "waited {waited:?}");
}

#[test]
fn breach_breakdown_names_fire_timers_and_daemon_view_repair() {
    crate::lane::set(crate::lane::WorkLane::CacheRefresh);
    let dir = tempfile::tempdir().unwrap();
    let diag = crate::diag::DiagSink::under(
        dir.path().to_path_buf(),
        super::super::fixtures::workspace(),
        "sess",
        None,
    );
    let data = Mutex::new(HostData::default());
    publish(&mut data.lock().unwrap().views.lock(), fold(Instant::now()));
    let (requests, _pending) = channel();
    let mut meter = TickMeter::new(TickLoop::CacheRefresh, Duration::from_secs(60));
    let mut refresh_state = crate::sidebar::refresh::ProducerRefreshState::default();

    for pass in 0..5 {
        let mut pass_meter = PassMeter {
            meter: &mut meter,
            diag: &diag,
            state: &mut refresh_state,
        };
        let result = metered_refresh_pass(
            &data,
            &requests,
            Duration::from_secs(60),
            &mut pass_meter,
            |_, state| {
                state.step_pass("accounts", || ());
                if pass == 2 {
                    Err(crate::sidebar::produce::ProduceErr::Fixture {
                        path: std::path::PathBuf::from("fixture"),
                        reason: "returned error".into(),
                    })
                } else {
                    Ok(())
                }
            },
            || {
                for _ in 0..20 {
                    crate::lane::count_spawn();
                }
                std::thread::sleep(Duration::from_millis(2));
            },
            || {
                for _ in 0..15 {
                    crate::lane::count_spawn();
                }
                std::thread::sleep(Duration::from_millis(2));
            },
        );
        if pass == 2 {
            assert!(result.is_err());
        } else {
            assert!(result.is_ok(), "pass {pass} failed: {result:?}");
        }
    }

    let log_path = diag.log_path().unwrap();
    let raw = std::fs::read_to_string(&log_path).expect("breach diagnostic must be emitted");
    let envelopes: Vec<crate::diag::record::DiagEnvelope> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(envelopes.len(), 1);
    match &envelopes[0].event {
        crate::diag::record::DiagEvent::TickBudgetBreach {
            tick_loop,
            spawns,
            spawns_by_step,
            wall_ms_by_step,
            ..
        } => {
            assert_eq!(*tick_loop, TickLoop::CacheRefresh);
            assert_eq!(*spawns, 35);
            assert_eq!(spawns_by_step.get("fire_timers"), Some(&20));
            assert_eq!(spawns_by_step.get("daemon_view_repair"), Some(&15));
            assert!(
                wall_ms_by_step
                    .get("fire_timers")
                    .is_some_and(|&ms| ms >= 1),
                "fire_timers wall_ms missing: {wall_ms_by_step:?}"
            );
            assert!(
                wall_ms_by_step
                    .get("daemon_view_repair")
                    .is_some_and(|&ms| ms >= 1),
                "daemon_view_repair wall_ms missing: {wall_ms_by_step:?}"
            );
        }
        other => panic!("unexpected diagnostic: {other:?}"),
    }
}

#[test]
fn no_fold_and_panicked_passes_run_maintenance_without_tick_or_step_growth() {
    crate::lane::set(crate::lane::WorkLane::CacheRefresh);
    let dir = tempfile::tempdir().unwrap();
    let diag = crate::diag::DiagSink::under(
        dir.path().to_path_buf(),
        super::super::fixtures::workspace(),
        "sess",
        None,
    );
    let data = Mutex::new(HostData::default());
    publish(&mut data.lock().unwrap().views.lock(), fold(Instant::now()));
    let (requests, _pending) = channel();
    let mut meter = TickMeter::new(TickLoop::CacheRefresh, Duration::from_secs(60));
    let mut refresh_state = crate::sidebar::refresh::ProducerRefreshState::default();

    {
        let mut pass_meter = PassMeter {
            meter: &mut meter,
            diag: &diag,
            state: &mut refresh_state,
        };
        metered_refresh_pass(
            &data,
            &requests,
            Duration::from_secs(60),
            &mut pass_meter,
            |_, state| {
                state.step_pass("accounts", || ());
                Ok(())
            },
            || (),
            || (),
        )
        .unwrap();
    }
    assert_eq!(refresh_state.pass_steps().len(), 3);
    let retained_capacity = refresh_state.pass_steps().capacity();
    assert!(retained_capacity >= 3);

    let empty_data = Mutex::new(HostData::default());
    let (closed_requests, pending) = channel();
    drop(pending);
    let timers_ran = Cell::new(0);
    let repairs_ran = Cell::new(0);

    for _ in 0..6 {
        let mut pass_meter = PassMeter {
            meter: &mut meter,
            diag: &diag,
            state: &mut refresh_state,
        };
        let result = metered_refresh_pass(
            &empty_data,
            &closed_requests,
            Duration::from_millis(5),
            &mut pass_meter,
            |_, _| Ok(()),
            || {
                timers_ran.set(timers_ran.get() + 1);
                for _ in 0..40 {
                    crate::lane::count_spawn();
                }
            },
            || repairs_ran.set(repairs_ran.get() + 1),
        );
        assert!(result.is_err());
        assert_eq!(refresh_state.pass_steps().len(), 0);
        assert_eq!(refresh_state.pass_steps().capacity(), retained_capacity);
    }

    for _ in 0..6 {
        let mut pass_meter = PassMeter {
            meter: &mut meter,
            diag: &diag,
            state: &mut refresh_state,
        };
        let result = metered_refresh_pass(
            &data,
            &requests,
            Duration::from_secs(60),
            &mut pass_meter,
            |_, state| {
                state.step_pass("pre_panic", || ());
                panic!("boom");
            },
            || {
                timers_ran.set(timers_ran.get() + 1);
                for _ in 0..40 {
                    crate::lane::count_spawn();
                }
            },
            || repairs_ran.set(repairs_ran.get() + 1),
        );
        assert!(
            result.as_ref().is_err_and(|error| error.contains("boom")),
            "{result:?}"
        );
        assert_eq!(refresh_state.pass_steps().len(), 0);
        assert_eq!(refresh_state.pass_steps().capacity(), retained_capacity);
    }

    assert_eq!(timers_ran.get(), 12);
    assert_eq!(repairs_ran.get(), 12);
    assert!(
        !diag.log_path().unwrap().exists(),
        "no-fold and panicked passes must record no tick"
    );
}
