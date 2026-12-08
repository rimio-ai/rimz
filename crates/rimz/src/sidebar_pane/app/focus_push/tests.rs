use super::*;
use crate::diag::focus_trace::log_path;
use crate::sidebar_pane::app::fixtures::{serve_config, workspace};
use crate::sidebar_pane::app::plane::DataPlane;
use std::cell::Cell;

/// How long a test waits on a thread it drives. It stands in for the product's paint wait in
/// tests that hold the clock still, so a host that stalls the test slows it instead of failing it.
const SETTLE: Duration = Duration::from_secs(10);

#[test]
fn local_focus_dispatch_never_waits_for_a_peer_paint() {
    let rig = TraceRig::new();
    let clicked = Instant::now();
    let anchor = rig.anchor();
    let lease = rig
        .peers
        .clone()
        .without_push()
        .arm(anchor.pane_id.clone(), clicked);
    let waited = Cell::new(false);
    let result = lease.dispatch_with(
        anchor,
        clicked,
        || 17,
        || clicked,
        |_, _| {
            waited.set(true);
            Err(RecvTimeoutError::Disconnected)
        },
    );
    assert_eq!(result, Some(17));
    assert!(
        !waited.get(),
        "same-tab focus must bypass the paint handshake"
    );
}

#[test]
fn lease_superseded_while_waiting_for_anchor_lock_never_dispatches() {
    let rig = TraceRig::new();
    let clicked = Instant::now();
    let anchor = rig.anchor();
    let runtime = crate::RuntimePaths::under(workspace(), rig.dir.path()).unwrap();
    crate::mux::focus_anchor::store(&runtime, &anchor).unwrap();
    let first = rig.peers.arm(anchor.pane_id.clone(), clicked);
    let guard = crate::disk::lock::WorkspaceLock::acquire(&runtime.focus_anchor_lock()).unwrap();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            first.dispatch_with(
                anchor.clone(),
                clicked,
                || {
                    started_tx.send(()).unwrap();
                    // A mismatched backend rejects before spawning if the fence fails to stop it.
                    let backend = crate::mux::backend_for(match anchor.pane_id.mux() {
                        crate::MuxName::Tmux => crate::MuxName::Zellij,
                        crate::MuxName::Zellij => crate::MuxName::Tmux,
                    });
                    crate::mux::focus_anchor::dispatch_action_if_current(
                        backend.as_ref(),
                        &runtime,
                        &anchor.session_name,
                        &anchor.pane_id,
                        None,
                        anchor.nonce,
                        Default::default(),
                        || first.is_current(),
                    )
                },
                || clicked,
                |_, _| Err(RecvTimeoutError::Disconnected),
            )
        });
        started_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let _newest = rig.peers.arm(anchor.pane_id.clone(), clicked);
        drop(guard);
        let result = waiting.join().unwrap();
        assert_eq!(
            crate::mux::focus_anchor::load(&runtime),
            Some(anchor.clone()),
            "an obsolete lease must not dispatch or clear its still-matching anchor"
        );
        assert!(
            matches!(result, Some(Ok(false))),
            "a lease superseded during the lock wait must be refused: {result:?}"
        );
    });
}

#[test]
fn pre_push_stops_keep_the_click_sequence_and_stage() {
    let rig = TraceRig::new();
    let clicked = Instant::now();
    let anchor = rig.anchor();
    let first = rig.peers.arm(anchor.pane_id.clone(), clicked);
    let last = rig.peers.arm(anchor.pane_id.clone(), clicked);
    assert_eq!(first.request(|| panic!("superseded request")), None);
    assert_eq!(last.request(|| 17), Some(17));
    super::super::focus::finish_focus_request(
        &anchor.pane_id,
        None,
        Some(Err(
            crate::mux::focus_anchor::FocusActionError::ClientSample(
                crate::mux::MuxErr::SessionNotFound {
                    session: rig.source.room.session_name.clone(),
                },
            ),
        )),
        Some(&last),
        None,
        None,
        |_| panic!("failed request cannot dispatch"),
    );
    assert_eq!(
        first.dispatch_with(
            anchor.clone(),
            clicked,
            || (),
            || clicked,
            |_, _| { panic!("superseded push cannot wait") }
        ),
        None
    );
    let rows = rig.all_records();
    let progress: Vec<_> = rows
        .iter()
        .filter(|row| row["event"]["kind"] == "jump_progress")
        .collect();
    assert_eq!(
        progress.len(),
        8,
        "every armed click and pre-push stop must remain observable"
    );
    let stages: Vec<_> = progress
        .iter()
        .map(|row| {
            (
                row["event"]["sequence"].as_u64().unwrap(),
                row["event"]["stage"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        stages,
        [
            (1, "armed"),
            (2, "armed"),
            (1, "request_waiting"),
            (1, "request_superseded"),
            (2, "request_waiting"),
            (2, "request_started"),
            (2, "request_failed"),
            (1, "push_superseded")
        ]
    );
    for row in progress {
        assert_eq!(row["instance_id"], rig.source.instance_id.as_str());
        assert_eq!(row["event"]["target"], anchor.pane_id.to_string());
        assert!(row["event"]["elapsed_ms"].is_u64());
        let event: FocusTraceEvent = serde_json::from_value(row["event"].clone()).unwrap();
        assert_eq!(serde_json::to_value(event).unwrap(), row["event"]);
    }
}

#[test]
fn request_threads_in_reverse_order_cannot_overwrite_the_latest_click() {
    let rig = TraceRig::new();
    let clicked = Instant::now();
    let a = rig.anchor().pane_id;
    let first = rig.peers.arm(a.clone(), clicked);
    let middle = rig.peers.arm(PaneId::from_parts(a.mux(), "%7"), clicked);
    let last = rig.peers.arm(a.clone(), clicked);
    let stored = std::sync::Mutex::new(Vec::new());
    let runtime = crate::RuntimePaths::under(workspace(), rig.dir.path()).unwrap();
    let request = |label| {
        let nonce = crate::mux::focus_anchor::request_action_with_test_sample(
            &runtime,
            &rig.source.room.session_name,
            crate::mux::focus_anchor::FocusActionRequest {
                pane_id: a.clone(),
                source_pane: None,
                origin: crate::mux::focus_anchor::FocusOrigin::User,
                input_at_ms: None,
                repair_generation: None,
                expected_pre_action: None,
                placement: None,
                order: None,
            },
            || Ok(Vec::new()),
            crate::utils::time::unix_now_ms,
        )
        .unwrap();
        stored.lock().unwrap().push(label);
        nonce
    };
    let nonce = std::thread::scope(|scope| {
        // Both detached threads exist, but the newest reaches request_action first.
        let (go, ready) = std::sync::mpsc::channel();
        let request = &request;
        let first = first.clone();
        let old = scope.spawn(move || {
            ready.recv().unwrap();
            first.request(|| request("first"))
        });
        let newest = scope.spawn(|| last.request(|| request("last")));
        let nonce = newest
            .join()
            .unwrap()
            .expect("latest click stores its anchor");
        go.send(()).unwrap();
        assert_eq!(
            old.join().unwrap(),
            None,
            "old click must never store its anchor"
        );
        nonce
    });
    assert_eq!(middle.request(|| request("middle")), None);
    assert_eq!(*stored.lock().unwrap(), ["last"]);
    let anchor = crate::mux::focus_anchor::load(&runtime).unwrap();
    assert_eq!(
        anchor.nonce, nonce,
        "stored nonce order must follow click order"
    );
    let destination = serve_config(&workspace());
    let (tx, _rx) = std::sync::mpsc::sync_channel(1);
    tx.send(Wakeup::Snapshot).unwrap();
    let _subscription = rig.plane.subscribe(&destination, tx);
    rig.place_target(&[&destination.own_pane]);
    let target = rig
        .plane
        .focus_peers(destination.instance_id.clone(), DiagSink::disabled());
    let dispatches = Cell::new(0);
    let landings = Cell::new(0);
    for peers in [&first, &middle, &last] {
        let result = peers.dispatch_with(
            anchor.clone(),
            clicked,
            || {
                assert!(last.is_current(), "lease lasts through dispatch");
                dispatches.set(dispatches.get() + 1);
            },
            || clicked,
            |ack, _| {
                if let Some(push) = target.take_push() {
                    assert_eq!(push.anchor.pane_id, a, "B must never reach a landing");
                    landings.set(landings.get() + 1);
                    push.finish_painted(PushVerdict::Painted, clicked, Instant::now());
                }
                ack.try_recv().map_err(|_| RecvTimeoutError::Disconnected)
            },
        );
        assert_eq!(result.is_some(), std::ptr::eq(peers, &last));
    }
    assert_eq!((dispatches.get(), landings.get()), (1, 1));
    assert!(!last.is_current(), "dispatch releases before late reports");

    for during_fit in [false, true] {
        let rig = TraceRig::new();
        let anchor = rig.anchor();
        let destination = serve_config(&workspace());
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let _subscription = rig.plane.subscribe(&destination, tx);
        rig.place_target(&[&destination.own_pane]);
        let newer = Arc::new(std::sync::Mutex::new(None));
        let fit_newer = newer.clone();
        let owner = rig.peers.clone();
        let target = anchor.pane_id.clone();
        let peers = rig
            .peers
            .arm(target.clone(), clicked)
            .with_fit(during_fit.then(|| {
                Arc::new(move |_: &FocusAnchor| {
                    *fit_newer.lock().unwrap() = Some(owner.arm(target.clone(), clicked));
                    None
                }) as FitView
            }));
        let mut received = false;
        assert_eq!(
            peers.dispatch_with(
                anchor.clone(),
                clicked,
                || panic!("superseded jump must not dispatch"),
                || clicked,
                |ack, _| {
                    if !std::mem::replace(&mut received, true) {
                        *newer.lock().unwrap() =
                            Some(rig.peers.arm(anchor.pane_id.clone(), clicked));
                    }
                    ack.try_recv().map_err(|_| RecvTimeoutError::Disconnected)
                }
            ),
            None
        );
        let rows = rig.records();
        if during_fit {
            assert!(
                rows.is_empty(),
                "supersession during fit must stop before push"
            );
        } else {
            assert_eq!(rows[0]["event"]["outcome"], "superseded");
            assert!(rows[0]["event"].get("dispatched_ms").is_none());
        }
    }
}

#[test]
fn stale_release_and_unwinding_cannot_leave_or_clear_the_wrong_lease() {
    let rig = TraceRig::new();
    let now = Instant::now();
    let first = rig.peers.arm(rig.anchor().pane_id, now);
    assert!(first.is_current());
    let newest = rig.peers.arm(rig.anchor().pane_id, now);
    first.release();
    assert!(
        newest.is_current(),
        "stale release must not clear the newest click"
    );
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = newest;
        panic!("injected dispatch panic");
    }));
    assert!(
        rig.peers.accepts(None, now)
            && rig.peers.accepts_intent(crate::ids::FocusNonce::new(), now),
        "unwinding must release the nonce fence"
    );

    let lease = rig.peers.arm(rig.anchor().pane_id, Instant::now());
    let destination = serve_config(&workspace());
    let (tx, _rx) = std::sync::mpsc::sync_channel(1);
    tx.send(Wakeup::Snapshot).unwrap();
    let _subscription = rig.plane.subscribe(&destination, tx);
    rig.place_target(&[&destination.own_pane]);
    let target = rig
        .plane
        .focus_peers(destination.instance_id, DiagSink::disabled());
    let (_, _, _, ack, _) = lease
        .push(&rig.anchor(), lease.clicked().unwrap(), Instant::now)
        .unwrap();
    target
        .take_push()
        .expect("a full ordinary inbox cannot lose the priority slot")
        .finish(PushVerdict::NotDestination, Instant::now());
    let report = ack
        .try_recv()
        .expect("push receipt must not wait for the lease deadline");
    assert_eq!(report.verdict, Some(PushVerdict::NotDestination));
}

#[test]
fn cross_tab_push_reaches_the_other_attachment_before_dispatch() {
    for (outcome, stale) in ["painted", "released", "capped", "superseded"]
        .into_iter()
        .flat_map(|outcome| [false, true].map(|stale| (outcome, stale)))
    {
        let plane = DataPlane::detached();
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let runtime = crate::RuntimePaths::under(workspace(), dir.path()).unwrap();
        let mut source = serve_config(&workspace());
        source.own_pane = crate::ids::PaneId::from_parts(crate::MuxName::Zellij, "terminal_10");
        let mut destination = serve_config(&workspace());
        destination.own_pane =
            crate::ids::PaneId::from_parts(crate::MuxName::Zellij, "terminal_20");
        place(
            &plane,
            &[
                &[
                    &destination.own_pane,
                    &crate::ids::PaneId::from_parts(crate::MuxName::Zellij, "terminal_2"),
                ],
                &[&source.own_pane],
            ],
            &[&source.own_pane, &destination.own_pane],
        );
        let (source_tx, source_rx) = std::sync::mpsc::sync_channel(64);
        let (destination_tx, destination_rx) = std::sync::mpsc::sync_channel(64);
        let _source = plane.subscribe(&source, source_tx);
        let _destination = plane.subscribe(&destination, destination_tx);
        let peers = plane
            .focus_peers(source.instance_id, crate::diag::DiagSink::disabled())
            .with_fit(Some(Arc::new(move |anchor| {
                stale.then(|| {
                    std::collections::HashMap::from([(
                        anchor.pane_id.clone(),
                        crate::mux::FittedPane {
                            rows: 70,
                            cols: None,
                        },
                    )])
                })
            })));
        let anchor = crate::mux::focus_anchor::FocusAnchor {
            nonce: crate::ids::FocusNonce::new(),
            session_name: source.room.session_name,
            pane_id: crate::ids::PaneId::from_parts(crate::MuxName::Zellij, "terminal_2"),
            origin: crate::mux::focus_anchor::FocusOrigin::User,
            repair_generation: None,
            input_at_ms: None,
            issued_at_ms: crate::utils::time::unix_now_ms(),
            applied_at_ms: None,
            state: crate::mux::focus_anchor::FocusIntentState::Requested,
            pre_action: Vec::new(),
            source_pane: None,
            placement: None,
            order: None,
        };
        let expected = anchor.clone();
        crate::mux::focus_anchor::store(&runtime, &anchor).unwrap();
        let nonce = anchor.nonce;
        let target = anchor.pane_id.clone();
        let session = anchor.session_name.clone();
        let (painted_tx, painted_rx) = std::sync::mpsc::channel();
        let (dispatched_tx, dispatched_rx) = std::sync::mpsc::channel();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let peer_runtime = runtime.clone();
        let started = Instant::now();
        let peers = peers.arm(anchor.pane_id.clone(), started);
        let destination_peers =
            plane.focus_peers(destination.instance_id, crate::diag::DiagSink::disabled());
        let destination = std::thread::spawn(move || {
            assert_eq!(destination_rx.recv_timeout(SETTLE).unwrap(), Wakeup::Tick);
            let push = destination_peers
                .take_push()
                .expect("destination must receive the focus push");
            assert_eq!(push.anchor, expected);
            assert_eq!(
                push.expected_panes.as_deref(),
                stale
                    .then(|| std::collections::HashMap::from([(
                        expected.pane_id.clone(),
                        crate::mux::FittedPane {
                            rows: 70,
                            cols: None
                        }
                    )]))
                    .as_ref()
            );
            if outcome == "superseded" {
                let mut newer = expected;
                newer.nonce = crate::ids::FocusNonce::new();
                crate::mux::focus_anchor::store(&peer_runtime, &newer).unwrap();
            }
            painted_tx.send(()).unwrap();
            match outcome {
                "painted" | "superseded" => push.finish(
                    crate::diag::focus_trace::PushVerdict::Painted,
                    Instant::now(),
                ),
                "capped" => {
                    held_tx.send(()).unwrap();
                    dispatched_rx.recv_timeout(SETTLE).unwrap();
                    drop(push);
                }
                _ => drop(push),
            }
        });
        // The clock moves only when the capped destination holds its push past the paint
        // wait; every other case waits as long as the destination thread takes, so a stalled
        // host cannot cap it first.
        let capped = outcome == "capped";
        let clock = Cell::new(started);
        let dispatch = || {
            assert!(
                painted_rx.try_recv().is_ok(),
                "dispatch must follow destination paint, release, or cap"
            );
            assert_eq!(
                source_rx.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty),
                "the source must not receive its own push"
            );
            if capped {
                assert!(clock.get() >= started + Duration::from_millis(500));
                dispatched_tx.send(()).unwrap();
            }
            if outcome == "superseded" {
                let backend = crate::mux::backend_for(target.mux());
                assert!(
                    !crate::mux::focus_anchor::dispatch_action(
                        backend.as_ref(),
                        &runtime,
                        &session,
                        &target,
                        nonce,
                        Default::default()
                    )
                    .unwrap(),
                    "the post-wait nonce check must still prevent dispatch"
                );
            }
        };
        peers.dispatch_with(
            anchor,
            started,
            dispatch,
            || clock.get(),
            |rx, timeout| {
                if capped && clock.get() < started + PAINT_WAIT {
                    held_rx.recv_timeout(SETTLE).unwrap();
                    clock.set(clock.get() + timeout);
                    return Err(RecvTimeoutError::Timeout);
                }
                rx.recv_timeout(SETTLE)
            },
        );
        destination.join().unwrap();
    }
}

fn report(verdict: PushVerdict) -> PushPeer {
    let mut peer = PushPeer::new(SidebarInstanceId::new());
    peer.verdict = Some(verdict);
    peer
}

#[test]
fn paint_wait_returns_on_first_painted_without_waiting_for_other_peers() {
    let now = Instant::now();
    let mut reports = Vec::new();
    let outcome = wait_for_paint(
        now + PAINT_WAIT,
        || now,
        |timeout| {
            assert_eq!(timeout, PAINT_WAIT);
            Ok(report(PushVerdict::Painted))
        },
        &mut reports,
    );
    assert_eq!(outcome, PushOutcome::Painted);
    assert_eq!(reports.len(), 1);
}

#[test]
fn paint_wait_returns_on_a_displaced_landing() {
    let now = Instant::now();
    let mut reports = Vec::new();
    let mut first = true;
    let outcome = wait_for_paint(
        now + PAINT_WAIT,
        || now,
        |_| {
            if std::mem::take(&mut first) {
                Ok(report(PushVerdict::Displaced))
            } else {
                Err(RecvTimeoutError::Disconnected)
            }
        },
        &mut reports,
    );
    assert_eq!(outcome, PushOutcome::Painted);
    assert_eq!(reports.len(), 1);
}

#[test]
fn paint_wait_keeps_listening_through_every_non_painted_verdict() {
    let now = Instant::now();
    let mut verdicts = [
        PushVerdict::NotDestination,
        PushVerdict::Exiting,
        PushVerdict::Expired,
        PushVerdict::Superseded,
        PushVerdict::Painted,
    ]
    .into_iter();
    let mut reports = Vec::new();
    assert_eq!(
        wait_for_paint(
            now + PAINT_WAIT,
            || now,
            |_| Ok(report(verdicts.next().unwrap())),
            &mut reports
        ),
        PushOutcome::Painted
    );
    assert_eq!(reports.len(), 5, "only a painted verdict ends the wait");
}

#[test]
fn paint_wait_returns_when_all_peers_release() {
    let now = Instant::now();
    let receives = Cell::new(0);
    assert_eq!(
        wait_for_paint(
            now + PAINT_WAIT,
            || now,
            |_| {
                receives.set(receives.get() + 1);
                Err(RecvTimeoutError::Disconnected)
            },
            &mut Vec::new()
        ),
        PushOutcome::Released
    );
    assert_eq!(receives.get(), 1);
}

#[test]
fn paint_wait_is_capped_even_when_a_peer_retains_its_ack() {
    let start = Instant::now();
    let clock = Cell::new(start);
    assert_eq!(
        wait_for_paint(
            start + PAINT_WAIT,
            || clock.get(),
            |timeout| {
                assert_eq!(timeout, PAINT_WAIT);
                clock.set(start + timeout);
                Err(RecvTimeoutError::Timeout)
            },
            &mut Vec::new()
        ),
        PushOutcome::TimedOut
    );
    assert_eq!(
        wait_for_paint(
            start + PAINT_WAIT,
            || clock.get(),
            |_| panic!("budget is spent"),
            &mut Vec::new()
        ),
        PushOutcome::TimedOut
    );
}

#[test]
fn paint_wait_classifies_release_and_paint_at_or_after_budget_as_timed_out() {
    let start = Instant::now();
    for elapsed in [PAINT_WAIT, PAINT_WAIT + Duration::from_millis(1)] {
        for verdict in [
            None,
            Some(PushVerdict::Painted),
            Some(PushVerdict::Displaced),
        ] {
            let clock = Cell::new(start);
            assert_eq!(
                wait_for_paint(
                    start + PAINT_WAIT,
                    || clock.get(),
                    |_| {
                        clock.set(start + elapsed);
                        if let Some(verdict) = verdict {
                            Ok(report(verdict))
                        } else {
                            Err(RecvTimeoutError::Disconnected)
                        }
                    },
                    &mut Vec::new()
                ),
                PushOutcome::TimedOut,
                "elapsed={elapsed:?}, verdict={verdict:?}"
            );
        }
    }
}

struct TraceRig {
    dir: tempfile::TempDir,
    plane: DataPlane,
    source: super::super::ServeConfig,
    peers: FocusPeers,
}

impl TraceRig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let source = serve_config(&workspace());
        let diag = DiagSink::under(
            dir.path().to_owned(),
            workspace(),
            &source.room.session_name,
            Some(source.instance_id.clone()),
        );
        let plane = DataPlane::detached();
        let peers = plane.focus_peers(source.instance_id.clone(), diag);
        Self {
            dir,
            plane,
            source,
            peers,
        }
    }

    fn anchor(&self) -> FocusAnchor {
        FocusAnchor {
            nonce: crate::ids::FocusNonce::new(),
            session_name: self.source.room.session_name.clone(),
            pane_id: crate::PaneId::from_parts(crate::MuxName::Tmux, "%3"),
            origin: crate::mux::focus_anchor::FocusOrigin::User,
            repair_generation: None,
            input_at_ms: None,
            issued_at_ms: crate::utils::time::unix_now_ms(),
            applied_at_ms: None,
            state: crate::mux::focus_anchor::FocusIntentState::Requested,
            pre_action: Vec::new(),
            source_pane: None,
            placement: None,
            order: None,
        }
    }

    fn records(&self) -> Vec<serde_json::Value> {
        self.all_records()
            .into_iter()
            .filter(|row| row["event"]["kind"] == "push_handshake")
            .collect()
    }

    fn all_records(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(log_path(self.dir.path()))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

#[test]
fn dispatch_spends_one_click_budget_on_request_work_and_fit() {
    for (lead_ms, fit_ms) in [(42, None), (42, Some(70)), (42, Some(458)), (42, Some(700))] {
        let rig = TraceRig::new();
        let clicked = Instant::now();
        let clock = Arc::new(std::sync::Mutex::new(
            clicked + Duration::from_millis(lead_ms),
        ));
        let fit_clock = clock.clone();
        let anchor = rig.anchor();
        let peers = rig
            .peers
            .arm(anchor.pane_id.clone(), clicked)
            .with_fit(fit_ms.map(|fit_ms| {
                Arc::new(move |_: &FocusAnchor| {
                    *fit_clock.lock().unwrap() += Duration::from_millis(fit_ms);
                    Some(HashMap::new())
                }) as FitView
            }));
        peers.dispatch_with(
            anchor,
            clicked,
            || (),
            || *clock.lock().unwrap(),
            |ack, _| ack.try_recv().map_err(|_| RecvTimeoutError::Disconnected),
        );
        let records = rig.records();
        let event = &records[0]["event"];
        let spent_ms = lead_ms + fit_ms.unwrap_or(0);
        assert_eq!(event["budget_ms"], 500_u64.saturating_sub(spent_ms));
        assert_eq!(event["lead_ms"], spent_ms);
        assert_eq!(event["fit_ms"].as_u64(), fit_ms);
        assert_eq!(
            event["outcome"],
            if spent_ms >= 500 {
                "timed_out"
            } else {
                "released"
            }
        );
    }
}

#[test]
fn dispatch_records_click_lead_and_the_landing_paint_instead_of_receipt_time() {
    for offset in [-17_i64, 23] {
        for verdict in [PushVerdict::Painted, PushVerdict::Displaced] {
            let rig = TraceRig::new();
            let destination = serve_config(&workspace());
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let _subscription = rig.plane.subscribe(&destination, tx);
            rig.place_target(&[&destination.own_pane]);
            let sent = Instant::now();
            let clicked = sent - Duration::from_millis(42);
            let painted = if offset < 0 {
                sent - Duration::from_millis(offset.unsigned_abs())
            } else {
                sent + Duration::from_millis(offset as u64)
            };
            let mut received = false;
            let anchor = rig.anchor();
            rig.peers
                .arm(anchor.pane_id.clone(), clicked)
                .dispatch_with(
                    anchor,
                    clicked,
                    || assert!(rig.records().is_empty()),
                    || sent,
                    |ack, _| {
                        if std::mem::replace(&mut received, true) {
                            return Err(RecvTimeoutError::Disconnected);
                        }
                        assert_eq!(rx.try_recv().unwrap(), Wakeup::Tick);
                        let mut push = rig.plane.take_focus_push(&destination.instance_id).unwrap();
                        push.peer.received_ms = Some(30);
                        push.finish_painted(verdict, painted, sent);
                        ack.try_recv().map_err(|_| RecvTimeoutError::Disconnected)
                    },
                );
            let rows = rig.records();
            let event = &rows[0]["event"];
            assert_eq!(event["lead_ms"], 42);
            assert_eq!(event["peers"][0]["painted_ms"], offset);
            assert_eq!(event["peers"][0]["received_ms"], 30);
        }
    }
}

#[test]
fn dispatch_records_empty_and_failed_deliveries_only_after_the_jump() {
    for with_peers in [false, true] {
        let rig = TraceRig::new();
        let full = serve_config(&workspace());
        let closed = serve_config(&workspace());
        let (full_tx, _full_rx) = std::sync::mpsc::sync_channel(0);
        let (closed_tx, closed_rx) = std::sync::mpsc::sync_channel(1);
        drop(closed_rx);
        let _subscriptions = with_peers.then(|| {
            [
                rig.plane.subscribe(&full, full_tx),
                rig.plane.subscribe(&closed, closed_tx),
            ]
        });
        if with_peers {
            rig.place_target(&[&full.own_pane]);
        }
        let anchor = rig.anchor();
        let clicked = Instant::now();
        let target = rig
            .plane
            .focus_peers(full.instance_id.clone(), DiagSink::disabled());
        assert_eq!(
            rig.peers
                .arm(anchor.pane_id.clone(), clicked)
                .dispatch_with(
                    anchor.clone(),
                    clicked,
                    || {
                        assert!(rig.records().is_empty(), "recording must follow the jump");
                        17
                    },
                    || clicked,
                    |ack, timeout| {
                        drop(target.take_push());
                        ack.recv_timeout(timeout)
                    }
                ),
            Some(17)
        );
        let rows = rig.records();
        assert_eq!(
            rows.len(),
            1,
            "one record per handshake, even without peers"
        );
        let row = &rows[0];
        assert_eq!(row["v"], "rimz.focus_trace.v1");
        assert_eq!(row["instance_id"], rig.source.instance_id.as_str());
        assert_eq!(
            row["workspace_id"],
            serde_json::to_value(workspace()).unwrap()
        );
        assert_eq!(row["session_name"], rig.source.room.session_name);
        let event = &row["event"];
        assert_eq!(event["kind"], "push_handshake");
        assert_eq!(event["nonce"], anchor.nonce.to_string());
        assert_eq!(event["target"], "tmux:%3");
        assert_eq!(event["outcome"], "released");
        let remaining_ms = 500_u64.saturating_sub(event["lead_ms"].as_u64().unwrap());
        assert!(
            (remaining_ms.saturating_sub(1)..=remaining_ms)
                .contains(&event["budget_ms"].as_u64().unwrap())
        );
        assert!(event.get("fit_ms").is_none(), "no fit ran");
        assert!(event["dispatched_ms"].as_u64().unwrap() >= event["decided_ms"].as_u64().unwrap());
        let mut expected = if with_peers {
            vec![
                serde_json::json!({"instance_id": full.instance_id, "delivery": "sent"}),
                serde_json::json!({"instance_id": closed.instance_id, "delivery": "inbox_closed"}),
            ]
        } else {
            Vec::new()
        };
        expected.sort_by(|a, b| a["instance_id"].as_str().cmp(&b["instance_id"].as_str()));
        assert_eq!(event["peers"], serde_json::json!(expected));
    }
}

#[test]
fn dispatch_records_a_successful_paint_after_the_jump() {
    let rig = TraceRig::new();
    let destination = serve_config(&workspace());
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _subscription = rig.plane.subscribe(&destination, tx);
    rig.place_target(&[&destination.own_pane]);
    let target = rig
        .plane
        .focus_peers(destination.instance_id.clone(), DiagSink::disabled());
    let clicked = Instant::now();
    let destination_thread = std::thread::spawn(move || {
        assert_eq!(rx.recv().unwrap(), Wakeup::Tick);
        let mut push = target.take_push().unwrap();
        push.peer.received_ms = Some(push.elapsed_ms(clicked));
        push.finish(PushVerdict::Painted, clicked);
    });
    let anchor = rig.anchor();
    rig.peers
        .arm(anchor.pane_id.clone(), clicked)
        .dispatch_with(
            anchor,
            clicked,
            || assert!(rig.records().is_empty()),
            || clicked,
            |rx, _| rx.recv_timeout(SETTLE),
        );
    destination_thread.join().unwrap();
    let rows = rig.records();
    assert_eq!(rows.len(), 1, "successful handshakes are recorded too");
    assert_eq!(rows[0]["event"]["outcome"], "painted");
    assert_eq!(rows[0]["event"]["peers"][0]["verdict"], "painted");
    assert_eq!(rows[0]["event"]["peers"][0]["delivery"], "sent");
}

#[test]
fn dispatch_records_a_displaced_paint_after_the_jump() {
    let rig = TraceRig::new();
    let destination = serve_config(&workspace());
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _subscription = rig.plane.subscribe(&destination, tx);
    rig.place_target(&[&destination.own_pane]);
    let target = rig
        .plane
        .focus_peers(destination.instance_id.clone(), DiagSink::disabled());
    let clicked = Instant::now();
    let destination_thread = std::thread::spawn(move || {
        assert_eq!(rx.recv().unwrap(), Wakeup::Tick);
        let push = target.take_push().unwrap();
        push.finish(PushVerdict::Displaced, clicked);
    });
    let anchor = rig.anchor();
    rig.peers
        .arm(anchor.pane_id.clone(), clicked)
        .dispatch_with(
            anchor,
            clicked,
            || assert!(rig.records().is_empty()),
            || clicked,
            |rx, _| rx.recv_timeout(SETTLE),
        );
    destination_thread.join().unwrap();
    let rows = rig.records();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["event"]["outcome"], "painted");
    assert_eq!(rows[0]["event"]["peers"][0]["verdict"], "displaced");
}

#[test]
fn dispatch_records_the_fitted_push_budget() {
    let rig = TraceRig::new();
    let anchor = rig.anchor();
    let clicked = Instant::now();
    let peers = rig
        .peers
        .arm(anchor.pane_id.clone(), clicked)
        .with_fit(Some(Arc::new(|anchor| {
            std::thread::sleep(Duration::from_millis(2));
            Some(HashMap::from([(
                anchor.pane_id.clone(),
                crate::mux::FittedPane {
                    rows: 70,
                    cols: None,
                },
            )]))
        })));
    peers.dispatch(
        anchor,
        clicked,
        || None,
        || assert!(rig.records().is_empty()),
    );
    let records = rig.records();
    let event = &records[0]["event"];
    let remaining_ms = 500_u64.saturating_sub(event["lead_ms"].as_u64().unwrap());
    assert!(
        (remaining_ms.saturating_sub(1)..=remaining_ms)
            .contains(&event["budget_ms"].as_u64().unwrap())
    );
    assert!(
        event["fit_ms"].as_u64().is_some_and(|fit_ms| fit_ms >= 2),
        "the fitted push must record the pre-send fit duration"
    );
}

#[test]
fn dispatch_collects_reports_sent_after_the_budget_but_before_the_horizon() {
    let rig = TraceRig::new();
    let destination = serve_config(&workspace());
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _subscription = rig.plane.subscribe(&destination, tx);
    rig.place_target(&[&destination.own_pane]);
    let target = rig
        .plane
        .focus_peers(destination.instance_id.clone(), DiagSink::disabled());
    let anchor = rig.anchor();
    let clicked = Instant::now();
    let clock = Cell::new(clicked);
    let taken = Cell::new(None);
    rig.peers
        .arm(anchor.pane_id.clone(), clicked)
        .dispatch_with(
            anchor,
            clicked,
            || {
                assert!(rig.records().is_empty());
                let push: FocusPush = taken.take().expect("the destination took the push");
                push.finish(PushVerdict::Expired, clock.get());
            },
            || clock.get(),
            |ack, timeout| {
                // The destination takes the push and holds it past the paint wait.
                if let Some(mut push) = target.take_push() {
                    assert_eq!(rx.try_recv().unwrap(), Wakeup::Tick);
                    push.peer.received_ms = Some(push.elapsed_ms(clock.get()));
                    taken.set(Some(push));
                    clock.set(clock.get() + timeout);
                    return Err(RecvTimeoutError::Timeout);
                }
                ack.try_recv().map_err(|_| RecvTimeoutError::Disconnected)
            },
        );
    let rows = rig.records();
    assert_eq!(rows.len(), 1, "a source must write the collected report");
    let event = &rows[0]["event"];
    assert_eq!(event["outcome"], "timed_out");
    assert_eq!(
        event["peers"][0]["instance_id"],
        destination.instance_id.as_str()
    );
    assert_eq!(event["peers"][0]["verdict"], "expired");
    let budget_ms = event["budget_ms"].as_u64().unwrap();
    assert!(event["decided_ms"].as_u64().unwrap() >= budget_ms);
    assert!(event["peers"][0]["finished_ms"].as_u64().unwrap() >= budget_ms);
}

#[test]
fn dispatch_keeps_timely_buffered_reports_after_a_slow_jump() {
    for within_horizon in [true, false] {
        let rig = TraceRig::new();
        let destination = serve_config(&workspace());
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let _subscription = rig.plane.subscribe(&destination, tx);
        rig.place_target(&[&destination.own_pane]);
        let target = rig
            .plane
            .focus_peers(destination.instance_id.clone(), DiagSink::disabled());
        let anchor = rig.anchor();
        let clicked = Instant::now();
        let clock = Cell::new(clicked);
        let taken = Cell::new(None);
        rig.peers
            .arm(anchor.pane_id.clone(), clicked)
            .dispatch_with(
                anchor,
                clicked,
                || {
                    let push: FocusPush = taken.take().expect("the destination took the push");
                    let late = if within_horizon {
                        Duration::ZERO
                    } else {
                        REPORT_HORIZON
                    };
                    push.finish(PushVerdict::Expired, clock.get() + late);
                    // The mux dispatch outlasts the report horizon.
                    clock.set(clock.get() + REPORT_HORIZON);
                    assert!(
                        rig.records().is_empty(),
                        "no logging while the mux dispatch is running"
                    );
                },
                || clock.get(),
                |ack, timeout| {
                    // The destination takes the push and holds it past the paint wait.
                    if let Some(mut push) = target.take_push() {
                        assert_eq!(rx.try_recv().unwrap(), Wakeup::Tick);
                        push.peer.received_ms = Some(push.elapsed_ms(clock.get()));
                        taken.set(Some(push));
                        clock.set(clock.get() + timeout);
                        return Err(RecvTimeoutError::Timeout);
                    }
                    ack.try_recv().map_err(|_| RecvTimeoutError::Disconnected)
                },
            );
        let rows = rig.records();
        assert_eq!(rows.len(), 1);
        let peer = &rows[0]["event"]["peers"][0];
        assert_eq!(
            peer["verdict"].as_str(),
            within_horizon.then_some("expired"),
            "drain reports buffered within the horizon, even if mux dispatch ends later"
        );
        assert!(rows[0]["event"]["dispatched_ms"].as_u64().unwrap() >= 1000);
    }
}

#[test]
fn stale_push_carries_rows_and_spends_fit_time_from_the_click_deadline() {
    use crate::mux::focus_anchor::{FocusIntentState, FocusOrigin};
    use crate::sidebar_pane::app::fixtures::{serve_config, workspace};
    use crate::sidebar_pane::app::plane::DataPlane;
    use std::sync::Mutex;

    for (painted, fit_time) in [
        (true, Duration::ZERO),
        (true, Duration::from_millis(200)),
        (false, Duration::from_millis(200)),
        (true, Duration::from_secs(2)),
        (false, Duration::from_secs(2)),
    ] {
        let plane = DataPlane::detached();
        let destination = serve_config(&workspace());
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        let _subscription = plane.subscribe(&destination, tx);
        let target = PaneId::from_parts(crate::MuxName::Tmux, "%1");
        place(
            &plane,
            &[&[&destination.own_pane, &target]],
            &[&destination.own_pane],
        );
        let start = Instant::now();
        let returned = start + fit_time;
        let clock = Arc::new(Mutex::new(start));
        let fit_clock = clock.clone();
        let rows = HashMap::from([(
            PaneId::from_parts(crate::MuxName::Tmux, "%2"),
            crate::mux::FittedPane {
                rows: 70,
                cols: None,
            },
        )]);
        let fitted_rows = rows.clone();
        let peers = plane
            .focus_peers(SidebarInstanceId::new(), DiagSink::disabled())
            .with_fit(Some(Arc::new(move |_| {
                *fit_clock.lock().unwrap() = returned;
                Some(fitted_rows.clone())
            })));
        let anchor = FocusAnchor {
            nonce: crate::ids::FocusNonce::new(),
            session_name: destination.room.session_name,
            pane_id: PaneId::from_parts(crate::MuxName::Tmux, "%1"),
            origin: FocusOrigin::User,
            repair_generation: None,
            input_at_ms: None,
            issued_at_ms: 1,
            applied_at_ms: None,
            state: FocusIntentState::Requested,
            pre_action: Vec::new(),
            source_pane: None,
            placement: None,
            order: None,
        };
        let peers = peers.arm(anchor.pane_id.clone(), start);
        let (sent, until, fit_ms, ack, _) = peers
            .push(&anchor, start, || *clock.lock().unwrap())
            .unwrap();
        assert_eq!(
            fit_ms,
            (fit_time != Duration::ZERO).then_some(duration_millis(fit_time))
        );
        assert_eq!(sent, returned, "send timing starts only after the fit");
        assert_eq!(
            until,
            start + Duration::from_millis(500),
            "fit time spends the same click budget as request work and paint"
        );
        assert_eq!(rx.try_recv().unwrap(), Wakeup::Tick);
        let push = plane.take_focus_push(&destination.instance_id).unwrap();
        assert_eq!(push.expected_panes.as_deref(), Some(&rows));
        assert_eq!(push.until, until);
        let mut push = Some(push);
        let outcome = wait_for_paint(
            until,
            || *clock.lock().unwrap(),
            |timeout| {
                assert_eq!(timeout, Duration::from_millis(500).saturating_sub(fit_time));
                if painted {
                    push.take()
                        .unwrap()
                        .finish(PushVerdict::Painted, Instant::now());
                    Ok(ack.try_recv().unwrap())
                } else {
                    Err(RecvTimeoutError::Timeout)
                }
            },
            &mut Vec::new(),
        );
        assert_eq!(
            outcome,
            if painted && fit_time < Duration::from_millis(500) {
                PushOutcome::Painted
            } else {
                PushOutcome::TimedOut
            }
        );
    }
}

fn tmux(raw: &str) -> PaneId {
    PaneId::from_parts(crate::MuxName::Tmux, raw)
}

/// A frame whose tabs list `tabs` in order; panes in `sidebars` run the sidebar command.
fn frame(tabs: &[&[&PaneId]], sidebars: &[&PaneId]) -> crate::sidebar::frame::PaneFrame {
    let panes = tabs
        .iter()
        .enumerate()
        .flat_map(|(index, tab)| {
            tab.iter().map(move |id| {
                let mut pane =
                    crate::sidebar_pane::app::fixtures::pane(id.raw(), &format!("tab_{index}"));
                pane.pane_id = (*id).clone();
                if sidebars.contains(id) {
                    pane.command = Some("rimz-sidebar".into());
                }
                pane
            })
        })
        .collect();
    crate::sidebar::frame::assemble_frame(panes, 1, "rimz-test")
}

/// Publish the host fold a push resolves its owners from.
fn place_frame(plane: &DataPlane, frame: crate::sidebar::frame::PaneFrame) {
    crate::sidebar_pane::app::fixtures::remember_fold(
        plane,
        crate::sidebar_pane::app::fixtures::snapshot(&workspace()),
        frame,
    );
}

fn place(plane: &DataPlane, tabs: &[&[&PaneId]], sidebars: &[&PaneId]) {
    place_frame(plane, frame(tabs, sidebars));
}

struct Peer {
    config: super::super::ServeConfig,
    wake: Receiver<Wakeup>,
    _subscription: super::super::plane::Subscription,
}

impl Peer {
    fn pane(&self) -> &PaneId {
        &self.config.own_pane
    }

    fn take(&self, rig: &TraceRig) -> Option<FocusPush> {
        rig.plane.take_focus_push(&self.config.instance_id)
    }
}

impl TraceRig {
    fn peer(&self, raw: &str) -> Peer {
        let mut config = serve_config(&workspace());
        config.own_pane = tmux(raw);
        let (tx, wake) = std::sync::mpsc::sync_channel(8);
        let _subscription = self.plane.subscribe(&config, tx);
        Peer {
            config,
            wake,
            _subscription,
        }
    }

    /// Put `sidebars`, in order, in one tab with the anchor's target.
    fn place_target(&self, sidebars: &[&PaneId]) {
        let target = self.anchor().pane_id;
        let mut tab = sidebars.to_vec();
        tab.push(&target);
        place(&self.plane, &[&tab], sidebars);
    }

    fn anchor_to(&self, target: &PaneId) -> FocusAnchor {
        FocusAnchor {
            pane_id: target.clone(),
            ..self.anchor()
        }
    }

    fn stages(&self, stage: &str) -> usize {
        self.all_records()
            .iter()
            .filter(|row| row["event"]["kind"] == "jump_progress" && row["event"]["stage"] == stage)
            .count()
    }
}

fn offered(traces: &[PushPeer]) -> Vec<SidebarInstanceId> {
    traces
        .iter()
        .map(|trace| trace.instance_id.clone())
        .collect()
}

#[test]
fn a_push_reaches_only_the_sidebar_in_the_targets_tab() {
    let rig = TraceRig::new();
    let peers = ["%10", "%20", "%30"].map(|raw| rig.peer(raw));
    let target = tmux("%21");
    place(
        &rig.plane,
        &[
            &[peers[0].pane(), &tmux("%11")],
            &[peers[1].pane(), &target],
            &[peers[2].pane(), &tmux("%31")],
        ],
        &[peers[0].pane(), peers[1].pane(), peers[2].pane()],
    );
    let clicked = Instant::now();
    let mut checked = false;
    let result = rig.peers.arm(target.clone(), clicked).dispatch_with(
        rig.anchor_to(&target),
        clicked,
        || 17,
        || clicked,
        |ack, timeout| {
            if !std::mem::replace(&mut checked, true) {
                for (index, peer) in peers.iter().enumerate() {
                    if index == 1 {
                        assert_eq!(peer.wake.try_recv(), Ok(Wakeup::Tick));
                        peer.take(&rig)
                            .expect("the target tab's sidebar takes the push")
                            .finish(PushVerdict::Painted, Instant::now());
                    } else {
                        assert!(peer.take(&rig).is_none(), "peer {index} is offered nothing");
                        assert!(peer.wake.try_recv().is_err(), "peer {index} is not woken");
                    }
                }
            }
            ack.recv_timeout(timeout)
        },
    );
    assert_eq!(result, Some(17));
    let rows = rig.records();
    assert_eq!(rows[0]["event"]["outcome"], "painted");
    let event_peers = rows[0]["event"]["peers"].as_array().unwrap();
    assert_eq!(event_peers.len(), 1, "peers lists the receiver alone");
    assert_eq!(
        event_peers[0]["instance_id"],
        peers[1].config.instance_id.as_str()
    );
    assert!(rig.peers.lands_on(peers[1].pane(), clicked));
    assert_eq!(rig.stages("owner_unresolved"), 0);
}

#[test]
fn a_push_with_no_resolved_owner_is_offered_to_nobody_and_dispatches_at_once() {
    for case in ["no_frame", "no_tab", "carried", "no_sidebar", "source_only"] {
        let rig = TraceRig::new();
        let peer = rig.peer("%10");
        let (work, target, unattached) = (tmux("%11"), tmux("%21"), tmux("%20"));
        let (source_tx, _source_rx) = std::sync::mpsc::sync_channel(8);
        let _source = (case == "source_only").then(|| rig.plane.subscribe(&rig.source, source_tx));
        let home: &[&PaneId] = &[peer.pane(), &work];
        match case {
            "no_frame" => rig.plane.remember(crate::sidebar_pane::app::fixtures::fold(
                crate::sidebar_pane::app::fixtures::snapshot(&workspace()),
                Some(peer.pane()),
                Vec::new(),
            )),
            "no_tab" => place(&rig.plane, &[home], &[peer.pane()]),
            "carried" => {
                let mut frame = frame(&[home], &[peer.pane()]);
                frame
                    .carried_panes
                    .push(crate::sidebar::frame::CarriedPane {
                        pane_id: target.clone(),
                        pid: None,
                        start_ticks: None,
                        carried_since_ms: 1,
                    });
                place_frame(&rig.plane, frame);
            }
            "no_sidebar" => place(
                &rig.plane,
                &[home, &[&unattached, &target]],
                &[peer.pane(), &unattached],
            ),
            _ => place(
                &rig.plane,
                &[home, &[&rig.source.own_pane, &target]],
                &[peer.pane(), &rig.source.own_pane],
            ),
        }
        let clicked = Instant::now();
        let result = rig.peers.arm(target.clone(), clicked).dispatch_with(
            rig.anchor_to(&target),
            clicked,
            || 17,
            || clicked,
            |ack, timeout| {
                assert!(
                    peer.take(&rig).is_none(),
                    "{case}: nobody is offered the push"
                );
                ack.recv_timeout(timeout)
            },
        );
        assert_eq!(result, Some(17), "{case}: dispatch runs");
        let rows = rig.records();
        assert_eq!(rows.len(), 1, "{case}");
        assert_eq!(rows[0]["event"]["outcome"], "released", "{case}");
        assert_eq!(rows[0]["event"]["peers"], serde_json::json!([]), "{case}");
        assert_eq!(rig.stages("owner_unresolved"), 1, "{case}");
        for pane in [
            peer.pane(),
            &work,
            &target,
            &unattached,
            &rig.source.own_pane,
        ] {
            assert!(
                !rig.peers.lands_on(pane, Instant::now()),
                "{case}: {pane} lands nothing"
            );
        }
    }
}

#[test]
fn two_sidebars_in_the_targets_tab_both_take_the_push_and_the_first_lands() {
    let rig = TraceRig::new();
    let (first, second, other) = (rig.peer("%22"), rig.peer("%20"), rig.peer("%10"));
    let target = tmux("%21");
    place(
        &rig.plane,
        &[
            &[other.pane(), &tmux("%11")],
            &[first.pane(), &target, second.pane()],
        ],
        &[other.pane(), first.pane(), second.pane()],
    );
    let clicked = Instant::now();
    let jump = rig.peers.arm(target.clone(), clicked);
    let (_, _, _, _ack, traces) = jump
        .push(&rig.anchor_to(&target), clicked, || clicked)
        .unwrap();
    assert_eq!(
        offered(&traces),
        [
            first.config.instance_id.clone(),
            second.config.instance_id.clone()
        ],
        "both are offered, in the tab's pane order"
    );
    assert!(first.take(&rig).is_some());
    assert!(second.take(&rig).is_some());
    assert!(other.take(&rig).is_none());
    assert!(rig.peers.lands_on(first.pane(), clicked));
    assert!(!rig.peers.lands_on(second.pane(), clicked));
}

#[test]
fn the_hosts_owner_set_is_the_peer_rule_for_every_subscriber() {
    use crate::sidebar_pane::app::loop_state::own_tab_viewed;
    use crate::store::snapshot::SidebarOwnView;

    let rig = TraceRig::new();
    // A duplicate sidebar beside the first, an own pane that runs a shell, and a daemon tab.
    let peers = ["%10", "%12", "%20", "%30"].map(|raw| rig.peer(raw));
    let mut frame = frame(
        &[
            &[peers[0].pane(), &tmux("%11"), peers[1].pane()],
            &[peers[2].pane(), &tmux("%21")],
            &[peers[3].pane(), &tmux("%31")],
        ],
        &[peers[0].pane(), peers[1].pane(), peers[3].pane()],
    );
    frame.tabs[2].name = Some(crate::pane::DAEMONS_VIEW_NAME.to_owned());
    place_frame(&rig.plane, frame.clone());
    let targets = frame
        .tabs
        .iter()
        .flat_map(|tab| tab.panes.iter().map(|pane| pane.pane_id.clone()))
        .chain([tmux("%99")]);
    for target in targets {
        let clicked = Instant::now();
        let jump = rig.peers.arm(target.clone(), clicked);
        jump.push(&rig.anchor_to(&target), clicked, Instant::now)
            .unwrap();
        for peer in &peers {
            let rule = SidebarOwnView::from_frame(peer.pane(), &frame).is_some_and(|view| {
                own_tab_viewed(std::slice::from_ref(&target), &view, peer.pane())
            });
            assert_eq!(
                peer.take(&rig).is_some(),
                rule,
                "{} owning {target}",
                peer.pane()
            );
        }
    }
}

#[test]
fn a_later_jumps_landing_replaces_the_earlier_one_and_dispatch_keeps_it() {
    let rig = TraceRig::new();
    let (first, second) = (rig.peer("%10"), rig.peer("%20"));
    let (first_target, second_target) = (tmux("%11"), tmux("%21"));
    place(
        &rig.plane,
        &[
            &[first.pane(), &first_target],
            &[second.pane(), &second_target],
        ],
        &[first.pane(), second.pane()],
    );
    let now = Instant::now();
    let earlier = rig.peers.arm(first_target.clone(), now);
    earlier
        .push(&rig.anchor_to(&first_target), now, || now)
        .unwrap();
    assert!(rig.peers.lands_on(first.pane(), now));
    earlier.release();
    assert!(
        rig.peers.lands_on(first.pane(), now),
        "a dispatched jump keeps its landing"
    );
    let later = rig.peers.arm(second_target.clone(), now);
    assert!(
        rig.peers.lands_on(first.pane(), now),
        "arming over a dispatched jump leaves its landing"
    );
    later
        .push(&rig.anchor_to(&second_target), now, || now)
        .unwrap();
    assert!(rig.peers.lands_on(second.pane(), now));
    assert!(
        !rig.peers.lands_on(first.pane(), now),
        "one landing host-wide"
    );
}

#[test]
fn a_jump_superseded_before_dispatch_ends_its_landing() {
    let rig = TraceRig::new();
    let destination = rig.peer("%10");
    rig.place_target(&[destination.pane()]);
    let now = Instant::now();
    let pane = destination.pane();
    let jump = rig.peers.arm(rig.anchor().pane_id, now);
    jump.push(&rig.anchor(), now, || now).unwrap();
    assert!(rig.peers.lands_on(pane, now));
    let _newer = rig.peers.arm(rig.anchor().pane_id, now);
    assert!(!rig.peers.lands_on(pane, now), "arming over an active jump");
    jump.push(&rig.anchor(), now, || now).unwrap();
    assert!(
        !rig.peers.lands_on(pane, now),
        "a jump that is no longer current names no landing"
    );

    let jump = rig.peers.arm(rig.anchor().pane_id, now);
    jump.push(&rig.anchor(), now, || now).unwrap();
    assert!(rig.peers.lands_on(pane, now));
    rig.peers.supersede();
    assert!(!rig.peers.lands_on(pane, now), "input supersedes the jump");
}

#[test]
fn a_landing_ends_at_its_deadline_from_the_send_instant() {
    let rig = TraceRig::new();
    let destination = rig.peer("%10");
    rig.place_target(&[destination.pane()]);
    let clicked = Instant::now();
    let sent = clicked + Duration::from_millis(40);
    let jump = rig.peers.arm(rig.anchor().pane_id, clicked);
    jump.push(&rig.anchor(), clicked, || sent).unwrap();
    let deadline = sent + crate::sidebar_pane::app::timing::FOCUS_RESUME_WATCH_WINDOW;
    assert!(
        rig.peers
            .lands_on(destination.pane(), deadline - Duration::from_millis(1))
    );
    assert!(!rig.peers.lands_on(destination.pane(), deadline));
}

#[test]
fn a_same_tab_card_read_runs_outside_the_click_ordered_gate() {
    let rig = TraceRig::new();
    let clicked = Instant::now();
    let anchor = rig.anchor();
    let first = rig
        .peers
        .clone()
        .without_push()
        .arm(anchor.pane_id.clone(), clicked);
    let (reading_tx, reading_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let (first, anchor, reading_tx) = (&first, &anchor, &reading_tx);
        let held = scope.spawn(move || {
            first.dispatch(
                anchor.clone(),
                clicked,
                || {
                    reading_tx.send(()).unwrap();
                    release_rx.recv_timeout(SETTLE).unwrap();
                    None
                },
                || 17,
            )
        });
        let started = reading_rx.recv_timeout(SETTLE);
        let second = rig
            .peers
            .clone()
            .without_push()
            .arm(anchor.pane_id.clone(), clicked);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        scope.spawn(move || done_tx.send(second.request(|| 18)).unwrap());
        let requested = done_rx.recv_timeout(SETTLE);
        let _ = release_tx.send(());
        assert_eq!(
            started,
            Ok(()),
            "a keyed same-tab focus reads before its request"
        );
        assert_eq!(
            requested,
            Ok(Some(18)),
            "a held read must not hold the next click's request"
        );
        assert_eq!(
            held.join().unwrap(),
            None,
            "the click superseded during its read dispatches nothing"
        );
    });
}

#[test]
fn a_cross_tab_card_read_runs_after_the_paint_wait_and_before_the_dispatch() {
    for refused in [false, true] {
        let rig = TraceRig::new();
        let clicked = Instant::now();
        let anchor = rig.anchor();
        let peers = rig.peers.arm(anchor.pane_id.clone(), clicked);
        let order = std::cell::RefCell::new(Vec::new());
        let result = peers.vetted_dispatch_with(
            anchor,
            clicked,
            || {
                order.borrow_mut().push("read");
                refused.then_some(5)
            },
            || {
                order.borrow_mut().push("dispatch");
                17
            },
            || clicked,
            |_, _| {
                order.borrow_mut().push("wait");
                Err(RecvTimeoutError::Disconnected)
            },
            false,
        );
        let order = order.into_inner();
        if refused {
            assert_eq!(result, Some(5));
            assert_eq!(order[..2], ["wait", "read"], "{order:?}");
            assert!(!order.contains(&"dispatch"), "{order:?}");
        } else {
            assert_eq!(result, Some(17));
            assert_eq!(order[..3], ["wait", "read", "dispatch"], "{order:?}");
        }
        assert!(!peers.is_current(), "the jump releases its lease");
    }
}

#[test]
fn a_card_focus_superseded_before_its_read_takes_no_read() {
    let rig = TraceRig::new();
    let clicked = Instant::now();
    let anchor = rig.anchor();
    for push in [false, true] {
        let peers = if push {
            rig.peers.clone()
        } else {
            rig.peers.clone().without_push()
        };
        let first = peers.arm(anchor.pane_id.clone(), clicked);
        let _last = peers.arm(anchor.pane_id.clone(), clicked);
        assert_eq!(
            first.dispatch(
                anchor.clone(),
                clicked,
                || -> Option<()> { panic!("a superseded click takes no read") },
                || panic!("a superseded click dispatches nothing"),
            ),
            None
        );
    }
}

#[test]
fn source_non_destination_and_same_tab_jumps_never_gate_paints() {
    let rig = TraceRig::new();
    let clicked = Instant::now();
    let anchor = rig.anchor();
    let dest_cfg = serve_config(&workspace());
    let mut bystander_cfg = serve_config(&workspace());
    bystander_cfg.own_pane = PaneId::from_parts(crate::ids::MuxName::Tmux, "%88");
    let bystander_work = PaneId::from_parts(crate::ids::MuxName::Tmux, "%89");
    let (dest_tx, _dest_rx) = std::sync::mpsc::sync_channel(8);
    let (bystander_tx, _bystander_rx) = std::sync::mpsc::sync_channel(8);
    let _dest_sub = rig.plane.subscribe(&dest_cfg, dest_tx);
    let _bystander_sub = rig.plane.subscribe(&bystander_cfg, bystander_tx);
    place(
        &rig.plane,
        &[
            &[&dest_cfg.own_pane, &anchor.pane_id],
            &[&bystander_cfg.own_pane, &bystander_work],
        ],
        &[&dest_cfg.own_pane, &bystander_cfg.own_pane],
    );
    let destination = rig
        .plane
        .focus_peers(dest_cfg.instance_id.clone(), DiagSink::disabled());
    let bystander = rig
        .plane
        .focus_peers(bystander_cfg.instance_id.clone(), DiagSink::disabled());

    // Cross-tab jump: only destination owners are paint-held before folding the jump nonce.
    let stale_nonce = crate::ids::FocusNonce::new();
    let cross = rig.peers.arm(anchor.pane_id.clone(), clicked);
    assert!(
        rig.peers.accepts(None, clicked),
        "source sidebar paints stay ungated before push",
    );
    assert!(
        rig.peers.paint_fence(None, clicked).is_some(),
        "source sidebar paint_fence stays open before push",
    );
    assert!(rig.peers.paint_hold_until(None, clicked).is_none());
    assert!(
        bystander.accepts(None, clicked),
        "unrelated non-destination tab stays ungated before push",
    );
    assert!(
        bystander.paint_fence(None, clicked).is_some(),
        "unrelated non-destination paint_fence stays open before push",
    );
    assert!(bystander.paint_hold_until(None, clicked).is_none());
    assert!(
        !destination.accepts(None, clicked),
        "destination owner paint is held before push",
    );
    assert!(
        destination.paint_fence(None, clicked).is_none(),
        "destination owner paint_fence vetoes stale paints before push",
    );
    assert_eq!(
        destination.paint_hold_until(None, clicked),
        Some(clicked + PAINT_WAIT),
    );
    assert!(
        !rig.peers.accepts_intent(stale_nonce, clicked)
            && !destination.accepts_intent(stale_nonce, clicked)
            && !bystander.accepts_intent(stale_nonce, clicked),
        "obsolete FocusIntent datagrams are fenced on every attachment while a jump is active",
    );

    let (_, _, _, _ack, _) = cross.push(&anchor, clicked, || clicked).unwrap();
    assert!(
        rig.peers.accepts(None, clicked),
        "source sidebar paints stay ungated after push",
    );
    assert!(
        rig.peers.paint_fence(None, clicked).is_some(),
        "source sidebar paint_fence stays open after push",
    );
    assert!(
        bystander.accepts(None, clicked),
        "unrelated non-destination tab stays ungated after push",
    );
    assert!(
        bystander.paint_fence(None, clicked).is_some(),
        "unrelated non-destination paint_fence stays open after push",
    );
    assert!(
        !destination.accepts(None, clicked),
        "destination owner paint stays held until its fold carries the pushed nonce",
    );
    assert!(
        destination.accepts(Some(anchor.nonce), clicked),
        "destination owner paints once it has folded the pushed nonce",
    );
    assert!(
        destination
            .paint_fence(Some(anchor.nonce), clicked)
            .is_some(),
        "destination owner paint_fence opens once it has folded the pushed nonce",
    );
    assert!(
        destination
            .paint_hold_until(Some(anchor.nonce), clicked)
            .is_none(),
    );
    assert!(destination.accepts_intent(anchor.nonce, clicked));
    assert!(!destination.accepts_intent(stale_nonce, clicked));
    cross.release();
    assert!(destination.accepts(None, clicked));
    assert!(destination.paint_hold_until(None, clicked).is_none());

    // Same-tab jump: no attachment's paints are gated, and the recorded nonce passes intent
    // fencing.
    let same = rig
        .peers
        .clone()
        .without_push()
        .arm(anchor.pane_id.clone(), clicked);
    assert!(rig.peers.accepts(None, clicked));
    assert!(rig.peers.paint_fence(None, clicked).is_some());
    assert!(destination.accepts(None, clicked));
    assert!(destination.paint_fence(None, clicked).is_some());
    assert!(bystander.accepts(None, clicked));
    assert!(bystander.paint_fence(None, clicked).is_some());
    assert!(!rig.peers.accepts_intent(stale_nonce, clicked));
    same.record_nonce(anchor.nonce);
    assert!(rig.peers.accepts_intent(anchor.nonce, clicked));
    assert!(!rig.peers.accepts_intent(stale_nonce, clicked));
    same.release();
}

#[test]
fn held_push_ack_does_not_stall_next_click_dispatch() {
    let rig = TraceRig::new();
    let target = rig.anchor().pane_id;
    let mut dest_a = serve_config(&workspace());
    dest_a.own_pane = PaneId::from_parts(crate::MuxName::Tmux, "%40");
    let mut dest_b = serve_config(&workspace());
    dest_b.own_pane = PaneId::from_parts(crate::MuxName::Tmux, "%41");
    let (tx_a, rx_a) = std::sync::mpsc::sync_channel(8);
    let (tx_b, rx_b) = std::sync::mpsc::sync_channel(8);
    let _sub_a = rig.plane.subscribe(&dest_a, tx_a);
    let _sub_b = rig.plane.subscribe(&dest_b, tx_b);
    place(
        &rig.plane,
        &[&[&dest_a.own_pane, &dest_b.own_pane, &target]],
        &[&dest_a.own_pane, &dest_b.own_pane],
    );

    let peers_a = rig
        .plane
        .focus_peers(dest_a.instance_id.clone(), DiagSink::disabled());
    let peers_b = rig
        .plane
        .focus_peers(dest_b.instance_id.clone(), DiagSink::disabled());
    let (release_b_tx, release_b_rx) = std::sync::mpsc::channel();
    let peer_thread = std::thread::spawn(move || {
        assert_eq!(rx_a.recv_timeout(SETTLE).unwrap(), Wakeup::Tick);
        assert_eq!(rx_b.recv_timeout(SETTLE).unwrap(), Wakeup::Tick);
        let push_a = peers_a.take_push().expect("dest_a push");
        let push_b = peers_b.take_push().expect("dest_b push");
        // dest_a paints immediately while dest_b keeps its FocusPush (and PushAck) parked.
        push_a.finish(PushVerdict::Painted, Instant::now());
        release_b_rx.recv_timeout(SETTLE).unwrap();
        push_b.finish(PushVerdict::Expired, Instant::now());
    });

    let anchor_1 = rig.anchor();
    let clicked_1 = Instant::now();
    let first = rig.peers.arm(anchor_1.pane_id.clone(), clicked_1);
    assert_eq!(first.dispatch(anchor_1, clicked_1, || None, || 1), Some(1));

    // A second click queued behind click 1 on the serial focus worker must start well
    // before click 1's REPORT_HORIZON (1 s) even though dest_b still holds PushAck open.
    let second_started = Instant::now();
    let elapsed_before_second = second_started.duration_since(clicked_1);
    let anchor_2 = rig.anchor();
    let second = rig.peers.arm(anchor_2.pane_id.clone(), second_started);
    let second_request_ran = second.request(Instant::now).expect("click 2 request");

    let _ = release_b_tx.send(());
    peer_thread.join().unwrap();

    assert!(
        elapsed_before_second < Duration::from_millis(200)
            && second_request_ran.duration_since(clicked_1) < Duration::from_millis(200),
        "held PushAck stalled click 2 for {elapsed_before_second:?} (request at {:?}, horizon {REPORT_HORIZON:?})",
        second_request_ran.duration_since(clicked_1),
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && rig.records().is_empty() {
        std::thread::sleep(Duration::from_millis(5));
    }
    let rows = rig.records();
    assert_eq!(
        rows.len(),
        1,
        "detached trace collector must still emit PushHandshake"
    );
    assert_eq!(rows[0]["event"]["outcome"], "painted");
    second.release();
}

#[test]
fn arming_a_new_jump_wakes_previous_cross_tab_owners() {
    let rig = TraceRig::new();
    let clicked = Instant::now();
    let pane_a = PaneId::from_parts(crate::MuxName::Tmux, "%50");
    let pane_b = PaneId::from_parts(crate::MuxName::Tmux, "%51");
    let mut dest_a = serve_config(&workspace());
    dest_a.own_pane = PaneId::from_parts(crate::MuxName::Tmux, "%52");
    let mut dest_b = serve_config(&workspace());
    dest_b.own_pane = PaneId::from_parts(crate::MuxName::Tmux, "%53");
    let (tx_a, rx_a) = std::sync::mpsc::sync_channel(8);
    let (tx_b, _rx_b) = std::sync::mpsc::sync_channel(8);
    let _sub_a = rig.plane.subscribe(&dest_a, tx_a);
    let _sub_b = rig.plane.subscribe(&dest_b, tx_b);
    place(
        &rig.plane,
        &[&[&dest_a.own_pane, &pane_a], &[&dest_b.own_pane, &pane_b]],
        &[&dest_a.own_pane, &dest_b.own_pane],
    );
    let peers_a = rig
        .plane
        .focus_peers(dest_a.instance_id.clone(), DiagSink::disabled());

    let _first = rig.peers.arm(pane_a, clicked);
    assert!(
        !peers_a.accepts(None, clicked),
        "first jump holds dest_a paints"
    );
    assert!(
        rx_a.try_recv().is_err(),
        "arming jump 1 does not wake dest_a before push"
    );

    let second = rig.peers.arm(pane_b, clicked);
    assert!(
        peers_a.accepts(None, clicked),
        "second jump to another tab releases dest_a paint hold"
    );
    assert_eq!(
        rx_a.try_recv(),
        Ok(Wakeup::Tick),
        "replacing an active cross-tab jump must wake the previous jump's held owners"
    );
    second.release();
}
