use super::*;
use crate::ids::MuxClientId;
use crate::sidebar_pane::app::clock::LoopClock;

const HOLD: Duration = Duration::from_secs(10);

#[test]
fn card_commands_require_one_view_shared_by_all_attached_clients() {
    let clock = clock();
    let mut views = Views::default();
    assert!(views.command_target().is_err());
    for clients in [&[(1, 11)][..], &[(1, 11), (2, 12)][..]] {
        views.reconcile_frame(&frame(clients), clock.now(), HOLD);
        let (id, target) = views.command_target().expect("one acting view");
        assert_eq!(target, &pane(10));
        assert!(views.clients.values().all(|client| client.view == id));
    }
    views.reconcile_frame(&frame(&[(1, 11), (2, 21)]), clock.now(), HOLD);
    for (id, entry) in &mut views.entries {
        entry.state.selected_pane = Some(pane(id.0 as u32 + 100));
    }
    let selections = || {
        views
            .entries
            .iter()
            .map(|(id, entry)| (*id, entry.state.selected_pane.clone()))
            .collect::<Vec<_>>()
    };
    let before = selections();
    assert!(views.command_target().is_err());
    assert_eq!(selections(), before);
    views.reconcile_frame(&frame(&[(1, 99)]), clock.now(), HOLD);
    assert!(
        views.command_target().is_err(),
        "no sidebar in this client's tab"
    );
    views.reconcile_frame(&frame(&[]), clock.now(), HOLD);
    assert!(
        views.command_target().is_err(),
        "departed clients cannot act"
    );
}

#[test]
fn a_closing_mark_reaches_every_view_and_its_clear_lifts_it_from_each() {
    let clock = clock();
    let mut views = Views::default();
    views.reconcile_frame(&frame(&[(1, 11), (2, 21)]), clock.now(), HOLD);
    assert_eq!(views.entries.len(), 2);
    views.note_closing(&pane(7), Some(5_000));
    assert!(
        views
            .entries
            .values()
            .all(|entry| entry.state.closing.get(&pane(7)) == Some(&5_000))
    );
    views.note_closing(&pane(7), None);
    assert!(
        views
            .entries
            .values()
            .all(|entry| entry.state.closing.is_empty())
    );
}

#[test]
fn only_a_client_new_to_the_session_moves_the_attach_count() {
    let clock = clock();
    let handle = ViewsHandle::default();
    let attaches = |clients: &[(u32, u32)], fresh: bool| {
        let mut frame = frame(clients);
        frame.client_view_fresh = fresh;
        handle.lock().reconcile_frame(&frame, clock.now(), HOLD);
        handle.read().client_attaches
    };
    assert_eq!(attaches(&[(1, 11)], true), 0, "a host's first sample");
    assert_eq!(attaches(&[(1, 11)], true), 0, "the same clients");
    assert_eq!(attaches(&[(1, 11), (2, 12)], false), 0, "a stale sample");
    assert_eq!(attaches(&[(1, 11), (2, 12)], true), 1, "a new client");
    assert_eq!(attaches(&[(1, 11), (2, 21)], true), 1, "a client moving");
    assert_eq!(attaches(&[(2, 21)], true), 1, "a client leaving");
    assert_eq!(attaches(&[(1, 21), (2, 21)], true), 2, "a client back");
}

#[test]
fn an_unrouted_client_new_to_the_session_moves_the_attach_count_once() {
    let clock = clock();
    let handle = ViewsHandle::default();
    let attaches = |unrouted: &[u32]| {
        let mut frame = frame(&[(1, 11)]);
        frame.unrouted_clients = unrouted.iter().map(|&id| MuxClientId::Zellij(id)).collect();
        handle.lock().reconcile_frame(&frame, clock.now(), HOLD);
        handle.read().client_attaches
    };
    assert_eq!(attaches(&[]), 0, "a host's first sample");
    assert_eq!(attaches(&[9]), 1, "a share new to the session");
    assert_eq!(attaches(&[9]), 1, "the same share");
    assert_eq!(attaches(&[]), 1, "the share leaving");
    assert_eq!(attaches(&[9]), 2, "the share back");
    assert!(
        handle.read().on_screen(&pane(10)) && !handle.read().on_screen(&pane(20)),
        "the share routes no view"
    );
}

#[test]
fn record_release_does_not_wait_for_the_subscriber_registry() {
    let handle = Arc::new(ViewsHandle::default());
    let subscribers = handle.lock().subscribers.clone();
    let locked = subscribers.lock().unwrap();
    let publishing = handle.clone();
    let (finished, receive) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        publishing.lock().revision += 1;
        finished.send(()).unwrap();
    });
    let completed = receive.recv_timeout(Duration::from_secs(2));
    drop(locked);
    worker.join().unwrap();
    assert!(
        completed.is_ok(),
        "a views release must not wait for the driver's subscriber registry"
    );
    assert_eq!(handle.read().revision, 1);
}

fn assert_record(handle: &ViewsHandle) {
    let record = handle.read();
    let views = handle.lock();
    assert_eq!(
        record.watched(),
        !views.panes.is_empty() || views.resolved_panes().next().is_some()
    );
    assert_eq!(record.revision, views.revision);
    assert_eq!(record.fold.is_some(), views.fold.is_some());
    if let (Some(record), Some(locked)) = (&record.fold, &views.fold) {
        assert!(Arc::ptr_eq(record, locked));
    }
    for id in [10, 11, 20, 21, 99] {
        let pane = pane(id);
        assert_eq!(
            record.mapped(&pane),
            views.panes.contains_key(&pane),
            "{pane}"
        );
        assert_eq!(record.resolved(&pane), views.resolved(&pane), "{pane}");
        assert_eq!(record.observed(&pane), views.observed(&pane), "{pane}");
        let outcomes = |latest: &Latest| {
            latest
                .unseen(0)
                .map(|update| {
                    (
                        update.is_success(),
                        update.is_final(),
                        update
                            .preview_for(&pane)
                            .map(|(own, viewed)| (own, viewed.to_vec())),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(outcomes(&record.latest), outcomes(&views.latest));
    }
}

#[test]
fn room_watched_tracks_the_last_optimistically_mapped_pane() {
    let clock = clock();
    let handle = ViewsHandle::default();
    assert!(!handle.read().watched());
    handle.lock().presentation(&pane(10), clock.now(), true);
    assert!(handle.read().watched(), "optimism needs no resolved client");
    handle.lock().unpaint(&pane(10), clock.now());
    assert!(!handle.read().watched(), "the last mapped pane left");
}

#[test]
fn room_watched_includes_resolved_clients_without_a_mapped_pane() {
    let clock = clock();
    let handle = ViewsHandle::default();
    sample(&mut handle.lock(), &clock, &[(1, 10)]);
    handle.lock().panes.clear();
    assert!(
        handle.read().watched(),
        "resolved clients still watch the room"
    );
    sample(&mut handle.lock(), &clock, &[]);
    assert!(!handle.read().watched());
}

#[test]
fn record_follows_every_views_writer() {
    let clock = clock();
    let handle = ViewsHandle::default();
    assert_record(&handle);
    let source = handle.lock().presentation(&pane(10), clock.now(), false).0;
    assert_record(&handle);
    handle.lock().land(source, &pane(20), clock.now());
    assert_record(&handle);
    handle.lock().unpaint(&pane(20), clock.now());
    assert_record(&handle);
    sample(&mut handle.lock(), &clock, &[(1, 10)]);
    assert_record(&handle);
    sample(&mut handle.lock(), &clock, &[]);
    assert_record(&handle);
    clock.advance(HOLD);
    handle.lock().expire(clock.now(), HOLD);
    assert_record(&handle);
}

#[test]
fn publication_reconciles_before_any_reader_and_records_latest_outcomes() {
    let clock = clock();
    let handle = ViewsHandle::default();
    let mut snapshot = crate::sidebar_pane::app::fixtures::snapshot(
        &crate::sidebar_pane::app::fixtures::workspace(),
    );
    snapshot.viewed_panes = vec![pane(11)];
    let fold = Arc::new(WorkspaceFold {
        sampled_at: clock.now(),
        workspace: crate::sidebar::enrich::WorkspaceSnapshot(snapshot),
        frame: Some(Arc::new(frame(&[(1, 11)]))),
    });
    handle.lock().publish(
        FetchUpdate::Fold {
            fold,
            phase: super::super::fetch::FetchPhase::Final,
            source: super::super::fetch::SnapshotSource::Produced,
        },
        clock.now(),
    );
    assert!(
        handle.read().resolved(&pane(10)),
        "publication reconciles membership"
    );
    assert_record(&handle);
    handle.lock().publish(
        FetchUpdate::Failed {
            error: "offline".into(),
        },
        clock.now(),
    );
    assert_record(&handle);
}

#[test]
fn focus_holds_include_disagreeing_coviewers_but_not_chrome_or_departed_clients() {
    let clock = clock();
    let mut views = Views::default();
    views.reconcile_frame(
        &frame(&[(1, 11), (2, 12), (3, 21), (4, 10)]),
        clock.now(),
        HOLD,
    );
    assert_eq!(views.focused(&pane(10)), None);
    assert_eq!(views.focused_panes(&pane(10)), [pane(11), pane(12)]);
    assert_eq!(views.focused_panes(&pane(20)), [pane(21)]);
    views.reconcile_frame(&frame(&[(2, 12), (3, 21), (4, 10)]), clock.now(), HOLD);
    assert_eq!(views.focused(&pane(10)), None);
    assert_eq!(views.focused_panes(&pane(10)), [pane(12)]);
    assert_eq!(views.focused_panes(&pane(99)), []);
}

fn clock() -> LoopClock {
    LoopClock::play("2026-06-01T00:00:00Z".parse().unwrap())
}

fn pane(id: u32) -> PaneId {
    PaneId::from_parts(crate::MuxName::Zellij, format!("terminal_{id}"))
}

fn sample(views: &mut Views, clock: &LoopClock, clients: &[(u32, u32)]) {
    let clients: Vec<_> = clients
        .iter()
        .map(|&(client, target)| ClientPaneView {
            client_id: MuxClientId::Zellij(client),
            pane_id: pane(target),
        })
        .collect();
    views.reconcile(&clients, true, clock.now(), HOLD);
}

#[test]
fn colocated_clients_split_and_rejoin_the_destination_view() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 12;
    sample(&mut views, &clock, &[(1, 10), (2, 20)]);
    assert_eq!(views.paint(&pane(20), clock.now()).scroll_offset, 12);
    views.input(&pane(20), clock.now()).scroll_offset = 25;
    assert_eq!(views.paint(&pane(10), clock.now()).scroll_offset, 12);
    sample(&mut views, &clock, &[(1, 20), (2, 20)]);
    assert_eq!(views.paint(&pane(20), clock.now()).scroll_offset, 25);
    sample(&mut views, &clock, &[(1, 10), (2, 20)]);
    assert_eq!(views.paint(&pane(10), clock.now()).scroll_offset, 25);
}

#[test]
fn reconciliation_drops_the_view_left_for_evidence() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 11;
    let source = views.panes[&pane(10)];
    views.input(&pane(20), clock.now()).scroll_offset = 22;
    sample(&mut views, &clock, &[(1, 20)]);
    assert!(
        !views.entries.contains_key(&source),
        "the client left this view for its evidence-routed destination"
    );
    assert_eq!(views.paint(&pane(10), clock.now()).scroll_offset, 22);
}

#[test]
fn reconciliation_drops_the_view_left_for_an_incumbent() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 20)]);
    views.input(&pane(10), clock.now()).scroll_offset = 11;
    views.input(&pane(20), clock.now()).scroll_offset = 22;
    let source = views.panes[&pane(10)];
    let incumbent = views.panes[&pane(20)];
    sample(&mut views, &clock, &[(1, 20), (2, 20)]);
    assert!(
        !views.entries.contains_key(&source),
        "the client joined another view instead of departing"
    );
    assert_eq!(views.panes[&pane(20)], incumbent);
    assert_eq!(views.paint(&pane(20), clock.now()).scroll_offset, 22);
}

#[test]
fn arrival_keeps_evidence_input_despite_newer_coviewer_input() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 10)]);
    let (source, entry) = views.presentation(&pane(10), clock.now(), true);
    entry.state.scroll_offset = 11;
    let (evidence, entry) = views.presentation(&pane(20), clock.now(), true);
    entry.state.scroll_offset = 22;
    assert_ne!(source, evidence);
    views.input(&pane(10), clock.now()).scroll_offset = 33;
    sample(&mut views, &clock, &[(1, 20), (2, 10)]);
    let (arrived, entry) = views.presentation(&pane(20), clock.now(), false);
    assert_eq!((arrived, entry.state.scroll_offset), (evidence, 22));
    assert_eq!(views.paint(&pane(10), clock.now()).scroll_offset, 33);
}

#[test]
fn arrival_keeps_a_later_card_pick_over_an_earlier_landing() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10)]);
    let (source, entry) = views.presentation(&pane(10), clock.now(), true);
    entry.state.selected_pane = Some(pane(21));
    views.land(source, &pane(20), clock.now());
    views.input(&pane(10), clock.now()).selected_pane = Some(pane(11));
    sample(&mut views, &clock, &[(1, 20)]);
    assert_eq!(
        views.paint(&pane(20), clock.now()).selected_pane,
        Some(pane(11)),
        "a late native arrival must not adopt the earlier pick's painted copy"
    );
}

#[test]
fn simultaneous_swaps_carry_each_clients_view_without_joining() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 7;
    sample(&mut views, &clock, &[(1, 10), (2, 20)]);
    views.input(&pane(20), clock.now()).scroll_offset = 19;
    sample(&mut views, &clock, &[(1, 20), (2, 10)]);
    assert_eq!(views.paint(&pane(20), clock.now()).scroll_offset, 7);
    assert_eq!(views.paint(&pane(10), clock.now()).scroll_offset, 19);
}

#[test]
fn a_group_move_keeps_its_hold_and_animation_epoch() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 10)]);
    let state = views.input(&pane(10), clock.now());
    state.scroll_offset = 8;
    state.animation_phase = 123;
    state.freeze = Some(crate::sidebar_pane::render::LayoutFreeze {
        frozen: Default::default(),
        armed_ms: 500,
    });
    clock.advance(Duration::from_secs(1));
    sample(&mut views, &clock, &[(1, 20), (2, 20)]);
    let state = views.paint(&pane(20), clock.now());
    assert_eq!(state.scroll_offset, 8);
    assert_eq!(state.animation_phase, 123);
    assert_eq!(state.freeze.as_ref().map(|hold| hold.armed_ms), Some(500));
}

#[test]
fn departure_retains_a_frozen_copy_not_the_survivors_later_input() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 8;
    sample(&mut views, &clock, &[(1, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 21;
    clock.advance(HOLD - Duration::from_millis(1));
    sample(&mut views, &clock, &[(1, 10), (2, 20)]);
    assert_eq!(views.paint(&pane(20), clock.now()).scroll_offset, 8);
    assert_eq!(views.paint(&pane(10), clock.now()).scroll_offset, 21);
}

#[test]
fn retention_expires_at_the_deadline_not_one_tick_before() {
    for elapsed in [HOLD - Duration::from_millis(1), HOLD] {
        let clock = clock();
        let mut views = Views::default();
        sample(&mut views, &clock, &[(1, 10)]);
        views.input(&pane(10), clock.now()).scroll_offset = 17;
        sample(&mut views, &clock, &[]);
        clock.advance(elapsed);
        sample(&mut views, &clock, &[(1, 10)]);
        assert_eq!(
            views.paint(&pane(10), clock.now()).scroll_offset,
            if elapsed < HOLD { 17 } else { 0 },
            "elapsed {elapsed:?}"
        );
    }
}

#[test]
fn joining_an_incumbent_view_counts_as_arrival_for_recency() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 20), (3, 30)]);
    views.input(&pane(10), clock.now()).scroll_offset = 11;
    views.input(&pane(30), clock.now()).scroll_offset = 33;
    sample(&mut views, &clock, &[(1, 10), (2, 10), (3, 30)]);
    sample(&mut views, &clock, &[(1, 10), (2, 10), (3, 30), (4, 40)]);
    assert_eq!(views.paint(&pane(40), clock.now()).scroll_offset, 11);
}

#[test]
fn a_new_client_takes_the_most_recent_view_and_repeated_samples_do_not_touch_recency() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 20)]);
    views.input(&pane(20), clock.now()).scroll_offset = 22;
    views.input(&pane(10), clock.now()).scroll_offset = 11;
    for _ in 0..3 {
        clock.advance(Duration::from_millis(1));
        sample(&mut views, &clock, &[(1, 10), (2, 20)]);
        views.paint(&pane(20), clock.now());
    }
    sample(&mut views, &clock, &[(1, 10), (2, 20), (3, 30)]);
    assert_eq!(views.paint(&pane(30), clock.now()).scroll_offset, 11);
    views.input(&pane(30), clock.now()).scroll_offset = 33;
    assert_eq!(views.paint(&pane(10), clock.now()).scroll_offset, 11);
}

#[test]
fn unresolved_empty_or_retained_samples_neither_depart_nor_reset_clients() {
    for retained in [false, true] {
        let clock = clock();
        let mut views = Views::default();
        sample(&mut views, &clock, &[(1, 10), (2, 20)]);
        views.input(&pane(10), clock.now()).scroll_offset = 11;
        views.input(&pane(20), clock.now()).scroll_offset = 22;
        let stale = if retained {
            vec![ClientPaneView {
                client_id: MuxClientId::Zellij(1),
                pane_id: pane(10),
            }]
        } else {
            Vec::new()
        };
        views.reconcile(&stale, false, clock.now(), HOLD);
        clock.advance(HOLD + Duration::from_millis(1));
        sample(&mut views, &clock, &[(1, 20), (2, 10)]);
        assert_eq!(views.paint(&pane(20), clock.now()).scroll_offset, 11);
        assert_eq!(views.paint(&pane(10), clock.now()).scroll_offset, 22);
    }
}

#[test]
fn evidence_does_not_take_another_painting_panes_view() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 20)]);
    views.input(&pane(10), clock.now()).scroll_offset = 11;
    views.input(&pane(20), clock.now()).scroll_offset = 22;
    views.input(&pane(30), clock.now()).scroll_offset = 33;
    assert_eq!(views.paint(&pane(10), clock.now()).scroll_offset, 11);
    assert_eq!(views.paint(&pane(20), clock.now()).scroll_offset, 22);
}

#[test]
fn evidence_does_not_take_the_sole_resolved_clients_painting_view() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 11;
    // On Zellij this input may come from a second client no sample lists yet, so the sole
    // resolved client's view must not follow it.
    views.input(&pane(20), clock.now()).scroll_offset = 22;
    assert_eq!(views.paint(&pane(10), clock.now()).scroll_offset, 11);
    assert_eq!(views.clients[&MuxClientId::Zellij(1)].pane, Some(pane(10)));
}

#[test]
fn resolved_arrival_keeps_input_from_before_the_client_sample() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 30)]);
    views.input(&pane(10), clock.now()).scroll_offset = 11;
    views.input(&pane(20), clock.now()).scroll_offset = 22;
    sample(&mut views, &clock, &[(1, 20), (2, 30)]);
    assert_eq!(views.paint(&pane(20), clock.now()).scroll_offset, 22);
}

#[test]
fn a_new_client_does_not_mutate_a_departed_clients_held_copy() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 8;
    sample(&mut views, &clock, &[]);
    sample(&mut views, &clock, &[(2, 20)]);
    views.input(&pane(20), clock.now()).scroll_offset = 21;
    sample(&mut views, &clock, &[(1, 30), (2, 20)]);
    assert_eq!(views.paint(&pane(30), clock.now()).scroll_offset, 8);
}

#[test]
fn anonymous_input_does_not_mutate_a_departed_clients_held_copy() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 8;
    sample(&mut views, &clock, &[]);
    views.input(&pane(20), clock.now()).scroll_offset = 21;
    sample(&mut views, &clock, &[(1, 30)]);
    assert_eq!(views.paint(&pane(30), clock.now()).scroll_offset, 8);
}

#[test]
fn anonymous_views_expire_without_a_new_client_sample() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[]);
    views.input(&pane(10), clock.now()).scroll_offset = 17;
    views.unpaint(&pane(10), clock.now());
    clock.advance(HOLD);
    assert_eq!(views.paint(&pane(20), clock.now()).scroll_offset, 0);
}

#[test]
fn an_anonymous_painted_view_outlives_retention() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[]);
    views.input(&pane(10), clock.now()).scroll_offset = 17;
    clock.advance(HOLD + Duration::from_millis(1));
    assert_eq!(views.paint(&pane(10), clock.now()).scroll_offset, 17);
}

#[test]
fn evidence_does_not_restore_a_paint_only_anonymous_view() {
    let clock = clock();
    let mut views = Views::default();
    views.paint(&pane(10), clock.now()).scroll_offset = 17;
    let (_, anonymous) = views.presentation(&pane(10), clock.now(), false);
    anonymous.last_pane = Some(pane(10));
    views.paint(&pane(20), clock.now());
    sample(&mut views, &clock, &[(1, 20)]);
    views.paint(&pane(20), clock.now()).scroll_offset = 33;
    assert_eq!(
        views.paint(&pane(10), clock.now()).scroll_offset,
        33,
        "a startup attachment's anonymous paint is not a saved viewer's presentation"
    );
}

#[test]
fn evidence_copies_the_clients_painting_view_over_a_newer_paint_only_one() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 20)]);
    views.input(&pane(20), clock.now()).scroll_offset = 33;
    views.paint(&pane(30), clock.now());
    views.paint(&pane(20), clock.now()).scroll_offset = 44;
    assert_eq!(
        views.paint(&pane(10), clock.now()).scroll_offset,
        44,
        "a later attachment's paint does not outrank the client's current view"
    );
}

#[test]
fn evidence_skips_a_departed_coviewers_copy_while_a_client_is_attached() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 11;
    sample(&mut views, &clock, &[(1, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 22;
    assert_eq!(views.paint(&pane(20), clock.now()).scroll_offset, 22);
}

#[test]
fn evidence_skips_a_reattached_clients_old_view_while_a_client_is_attached() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 11;
    sample(&mut views, &clock, &[(2, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 22;
    assert_eq!(views.paint(&pane(20), clock.now()).scroll_offset, 22);
}

#[test]
fn evidence_skips_a_departed_clients_own_view_while_a_client_is_attached() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 20)]);
    views.input(&pane(20), clock.now()).scroll_offset = 11;
    sample(&mut views, &clock, &[(1, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 22;
    assert_eq!(views.paint(&pane(30), clock.now()).scroll_offset, 22);
}

#[test]
fn reconciliation_holds_an_unpainted_anonymous_view_from_its_departure() {
    for elapsed in [HOLD - Duration::from_millis(1), HOLD] {
        let clock = clock();
        let mut views = Views::default();
        sample(&mut views, &clock, &[(1, 10)]);
        views.input(&pane(20), clock.now()).scroll_offset = 17;
        clock.advance(HOLD - Duration::from_millis(1));
        sample(&mut views, &clock, &[(1, 30)]);
        clock.advance(elapsed);
        assert_eq!(
            views.paint(&pane(20), clock.now()).scroll_offset,
            if elapsed < HOLD { 17 } else { 0 },
            "elapsed {elapsed:?}"
        );
    }
}

#[test]
fn simultaneous_arrivals_break_ties_before_any_arrival_bumps_recency() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 10), (3, 10)]);
    views.input(&pane(10), clock.now()).scroll_offset = 8;
    sample(&mut views, &clock, &[(1, 10), (3, 10)]);
    // Geometry write-back does not count as client activity.
    views.paint(&pane(10), clock.now()).scroll_offset = 11;
    sample(&mut views, &clock, &[(1, 20), (2, 30), (3, 30)]);
    assert_eq!(views.paint(&pane(20), clock.now()).scroll_offset, 11);
    assert_eq!(views.paint(&pane(30), clock.now()).scroll_offset, 8);
}

#[test]
fn a_landing_holds_the_displaced_anonymous_view_from_its_departure() {
    for elapsed in [HOLD - Duration::from_millis(1), HOLD] {
        let clock = clock();
        let mut views = Views::default();
        sample(&mut views, &clock, &[]);
        views.input(&pane(10), clock.now()).scroll_offset = 17;
        let displaced = views.panes[&pane(10)];
        views.input(&pane(20), clock.now()).scroll_offset = 29;
        let source = views.panes[&pane(20)];
        clock.advance(HOLD - Duration::from_millis(1));
        views.land(source, &pane(10), clock.now());
        clock.advance(elapsed);
        views.refresh(clock.now());
        assert_eq!(
            views
                .entries
                .get(&displaced)
                .map(|entry| entry.state.scroll_offset),
            (elapsed < HOLD).then_some(17),
            "elapsed {elapsed:?}"
        );
    }
}

fn frame(clients: &[(u32, u32)]) -> PaneFrame {
    use crate::sidebar::frame::assemble_frame;
    let mut panes = Vec::new();
    for (sidebar, working) in [(10, 11), (10, 12), (20, 21)] {
        if !panes
            .iter()
            .any(|p: &crate::pane::PaneRef| p.pane_id == pane(sidebar))
        {
            let mut sidebar_pane = crate::sidebar_pane::app::fixtures::pane(
                &format!("terminal_{sidebar}"),
                &format!("tab_{sidebar}"),
            );
            sidebar_pane.command = Some("rimz-sidebar".into());
            panes.push(sidebar_pane);
        }
        panes.push(crate::sidebar_pane::app::fixtures::pane(
            &format!("terminal_{working}"),
            &format!("tab_{sidebar}"),
        ));
    }
    let clients: Vec<_> = clients
        .iter()
        .map(|&(client, focused)| ClientPaneView {
            client_id: MuxClientId::Zellij(client),
            pane_id: pane(focused),
        })
        .collect();
    let mut frame = assemble_frame(panes, 1, "rimz-test");
    frame.client_views = clients;
    frame.client_view_fresh = true;
    frame
}

#[test]
fn focus_and_parking_are_derived_only_from_the_views_clients() {
    let clock = clock();
    let mut views = Views::default();
    views.reconcile_frame(&frame(&[(1, 11), (2, 20)]), clock.now(), HOLD);
    assert_eq!(views.focused(&pane(10)), Some(pane(11)));
    assert!(!views.parked(&pane(10)));
    assert!(views.parked(&pane(20)));
    assert_eq!(
        views.focused(&pane(20)),
        None,
        "sidebar focus holds the baseline"
    );
}

#[test]
fn disagreeing_coviewers_hold_the_baseline_without_affecting_another_view() {
    let clock = clock();
    let mut views = Views::default();
    views.reconcile_frame(&frame(&[(1, 11), (2, 12), (3, 21)]), clock.now(), HOLD);
    assert_eq!(views.focused(&pane(10)), None);
    assert_eq!(views.focused(&pane(20)), Some(pane(21)));
    views.reconcile_frame(&frame(&[(1, 11), (2, 21), (3, 21)]), clock.now(), HOLD);
    assert_eq!(views.focused(&pane(10)), Some(pane(11)));
}

#[test]
fn a_split_copies_the_runtime_context_and_animation_epoch() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 10)]);
    let initial = crate::sidebar_pane::app::fixtures::snapshot(
        &crate::sidebar_pane::app::fixtures::workspace(),
    );
    let epoch = clock.now();
    let context = views.context(&pane(10), clock.now(), initial.clone());
    context.health.failure_streak = 2;
    context.confirmed_focus_intent_ms = 42;
    clock.advance(Duration::from_secs(1));
    sample(&mut views, &clock, &[(1, 10), (2, 20)]);
    let copy = views.context(&pane(20), clock.now(), initial.clone());
    assert_eq!(copy.anim_start, epoch);
    assert_eq!(copy.health.failure_streak, 2);
    assert_eq!(copy.confirmed_focus_intent_ms, 42);
    copy.health.failure_streak = 7;
    assert_eq!(
        views
            .context(&pane(10), clock.now(), initial)
            .health
            .failure_streak,
        2
    );
}

#[test]
fn a_departed_clients_context_is_frozen_beside_surviving_coviewers() {
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 10)]);
    let initial = crate::sidebar_pane::app::fixtures::snapshot(
        &crate::sidebar_pane::app::fixtures::workspace(),
    );
    views
        .context(&pane(10), clock.now(), initial.clone())
        .health
        .failure_streak = 2;
    sample(&mut views, &clock, &[(1, 10)]);
    views
        .context(&pane(10), clock.now(), initial.clone())
        .health
        .failure_streak = 7;
    sample(&mut views, &clock, &[(1, 10), (2, 20)]);
    assert_eq!(
        views
            .context(&pane(20), clock.now(), initial)
            .health
            .failure_streak,
        2
    );
}

#[test]
fn the_palette_client_is_the_sole_viewer_of_the_pressing_sidebar() {
    let clock = clock();
    let mut views = Views::default();
    views.reconcile_frame(&frame(&[(1, 11), (2, 21)]), clock.now(), HOLD);
    assert_eq!(views.sole_viewer(&pane(10)), Some(&MuxClientId::Zellij(1)));
    views.reconcile_frame(&frame(&[(1, 11), (2, 12)]), clock.now(), HOLD);
    assert_eq!(views.sole_viewer(&pane(10)), None, "two clients view it");
    assert_eq!(views.sole_viewer(&pane(20)), None, "no client views it");
}

#[test]
fn toggle_back_matches_the_cli_rule_on_one_listing() {
    let mut frame = frame(&[]);
    frame.tabs[0].work_pane = Some(pane(12));
    let mut listing: Vec<crate::pane::PaneRef> = Vec::new();
    for tab in &frame.tabs {
        for state in &tab.panes {
            let mut entry =
                crate::sidebar_pane::app::fixtures::pane(state.pane_id.raw(), tab.view_id.as_str());
            entry.pane_id = state.pane_id.clone();
            entry.command = state.current.command.clone();
            listing.push(entry);
        }
    }
    let cli: Vec<_> = listing
        .iter()
        .map(|pane| {
            (
                &pane.pane_id,
                pane.view_id.as_deref(),
                pane.is_rimz_sidebar(),
            )
        })
        .collect();
    let remembered: Vec<_> = frame.work_panes().collect();
    for (sidebar, expected) in [(10, 12), (20, 21)] {
        let rule = crate::pane::work_pane_behind(&cli, &pane(sidebar), &remembered).cloned();
        assert_eq!(rule, Some(pane(expected)), "the CLI rule");
        assert_eq!(toggle_back(&frame, &pane(sidebar)), rule, "the key agrees");
    }
}

#[test]
fn a_split_copy_keeps_the_pending_viewport_request_and_glide() {
    use crate::sidebar_pane::render;
    let clock = clock();
    let ws = crate::sidebar_pane::app::fixtures::workspace();
    let snapshot = crate::sidebar_pane::app::fixtures::snapshot_with_panes(
        &ws,
        (0..20)
            .map(|index| {
                crate::sidebar_pane::app::fixtures::pane(&format!("terminal_{index}"), "tab_0")
            })
            .collect(),
    );
    let placement: crate::mux::focus_anchor::FocusPlacement =
        serde_json::from_value(serde_json::json!({
            "row_id": snapshot.worktree_groups[0].rows[12].id,
            "viewport_row": 2,
            "held": [snapshot.worktree_groups[0].rows[3].id],
        }))
        .unwrap();
    for in_flight in [false, true] {
        let mut views = Views::default();
        sample(&mut views, &clock, &[(1, 10), (2, 10)]);
        let source = views.input(&pane(10), clock.now());
        source
            .toggles
            .expanded_groups
            .insert(snapshot.worktree_groups[0].key.clone());
        source.selected_index = Some(12);
        source.request(render::ViewportIntent::RevealRow(Some(
            snapshot.worktree_groups[0].rows[18].id.clone(),
        )));
        source.request(render::ViewportIntent::RevealInactive);
        source.request(render::ViewportIntent::EntryStep);
        source.request(render::ViewportIntent::Jump(placement.clone()));
        source.request(render::ViewportIntent::OwnInput);
        if in_flight {
            source.scroll_ease.arm();
            source.scroll_ease.observe(0, render::FrameTime::default());
            source.scroll_ease.arm();
            source.scroll_ease.observe(9, render::FrameTime::default());
            assert!(source.scroll_ease.in_flight());
        } else {
            source.scroll_ease.arm();
        }
        source.scroll_offset = 9;
        let expected = format!("{source:?}");
        sample(&mut views, &clock, &[(1, 10), (2, 20)]);
        let fork = views.paint(&pane(20), clock.now()).clone();
        assert_eq!(format!("{fork:?}"), expected, "in flight: {in_flight}");
        let source = views.paint(&pane(10), clock.now()).clone();
        let mut ui = render::UiState::default();
        let theme = ui.theme(&snapshot.theme);
        let compose = |view: &render::ViewState| {
            render::compose_lines(&snapshot, None, view, &ui, theme.as_ref(), 54, 20)
        };
        assert_eq!(compose(&fork), compose(&source), "in flight: {in_flight}");
    }
}

#[test]
fn a_split_copy_keeps_the_pending_birth_reveal_its_newborn_and_its_hold() {
    use crate::sidebar_pane::render;
    let clock = clock();
    let mut views = Views::default();
    sample(&mut views, &clock, &[(1, 10), (2, 10)]);
    let source = views.input(&pane(10), clock.now());
    let born = render::Newborn {
        born_ms: 1_000,
        revealed: true,
        laid_out: false,
    };
    source.newborns.insert("agent-7".to_owned(), born);
    source.birth_hold = Some("agent-3".to_owned());
    source.request(render::ViewportIntent::RevealBirth("agent-7".to_owned()));
    let expected = format!("{source:?}");
    sample(&mut views, &clock, &[(1, 10), (2, 20)]);
    let fork = views.paint(&pane(20), clock.now()).clone();
    assert_eq!(format!("{fork:?}"), expected);
    assert_eq!(fork.reveals_birth(), Some("agent-7"));
    assert_eq!(fork.newborns.get("agent-7"), Some(&born));
    assert_eq!(fork.birth_hold.as_deref(), Some("agent-3"));
}

/// A departed pane stays out of every publication, cached ones included, until a produced
/// one no longer lists it: then it is forgotten, and a later publication listing it draws it.
#[test]
fn a_departed_pane_is_forgotten_once_a_produced_snapshot_no_longer_lists_it() {
    use super::super::fetch::{FetchPhase, SnapshotSource};
    use crate::sidebar_pane::app::fixtures::{pane as pane_ref, snapshot_with_panes, workspace};
    let clock = clock();
    let mut views = Views::default();
    let leaving = PaneId::from_parts(crate::MuxName::Zellij, "terminal_8");
    let publish = |views: &mut Views, raws: &[&str], source: SnapshotSource| {
        let panes = raws.iter().map(|raw| pane_ref(raw, "tab_1")).collect();
        let fold = Arc::new(WorkspaceFold {
            sampled_at: clock.now(),
            workspace: crate::sidebar::enrich::WorkspaceSnapshot(snapshot_with_panes(
                &workspace(),
                panes,
            )),
            frame: None,
        });
        views.publish(
            FetchUpdate::Fold {
                fold,
                phase: FetchPhase::Final,
                source,
            },
            clock.now(),
        );
    };
    let drawn = |views: &Views| {
        views
            .latest
            .newest()
            .and_then(snapshot_of)
            .is_some_and(|snapshot| lists(snapshot, &leaving))
    };
    publish(
        &mut views,
        &["terminal_7", "terminal_8"],
        SnapshotSource::Produced,
    );
    assert!(drawn(&views));
    assert!(views.depart(std::slice::from_ref(&leaving), clock.now()));
    assert!(!drawn(&views), "a depart leaves the latest publication");
    publish(
        &mut views,
        &["terminal_7", "terminal_8"],
        SnapshotSource::Cached,
    );
    assert!(
        !drawn(&views),
        "a cached fold that lags the close stays without it"
    );
    publish(&mut views, &["terminal_7"], SnapshotSource::Produced);
    publish(
        &mut views,
        &["terminal_7", "terminal_8"],
        SnapshotSource::Produced,
    );
    assert!(drawn(&views), "a forgotten pane is drawn when listed again");
}

#[test]
fn a_republish_never_replays_a_success_over_a_newer_failure() {
    use super::super::fetch::{FetchPhase, SnapshotSource};
    use crate::diag::record::DiagEvent;
    use crate::sidebar_pane::app::fixtures::{pane as pane_ref, snapshot_with_panes, workspace};
    let clock = clock();
    let mut views = Views::default();
    let panes = ["terminal_7", "terminal_8", "terminal_9"]
        .iter()
        .map(|raw| pane_ref(raw, "tab_1"))
        .collect();
    let snapshot = snapshot_with_panes(&workspace(), panes);
    views.publish(
        FetchUpdate::Snapshot {
            snapshot: Box::new(snapshot.clone()),
            phase: FetchPhase::Final,
            source: SnapshotSource::Produced,
        },
        clock.now(),
    );
    let before_failures = views.revision;

    let mut context = ViewContext::new(snapshot, clock.now());
    let mut ui = ViewState::default();
    let reduce =
        |views: &Views, seen: &mut u64, context: &mut ViewContext, ui: &mut ViewState, now| {
            let mut diagnostics = Vec::new();
            for update in views.latest.since(*seen) {
                diagnostics.extend(
                    context
                        .commit_fetch(update, ui, views.latest.departed(), now)
                        .2,
                );
            }
            *seen = views.revision;
            diagnostics
        };

    let mut seen = 0;
    reduce(&views, &mut seen, &mut context, &mut ui, clock.timestamp());
    assert_eq!(context.health.failure_streak, 0);

    // One failure: below the outage alert threshold. A depart republish must neither clear the
    // streak nor double-count the already-reduced failure into an alert.
    clock.advance(Duration::from_secs(1));
    views.publish(
        FetchUpdate::Failed {
            error: "unreadable".into(),
        },
        clock.now(),
    );
    reduce(&views, &mut seen, &mut context, &mut ui, clock.timestamp());
    assert_eq!(context.health.failure_streak, 1);
    assert!(context.health.alert.is_none());

    clock.advance(Duration::from_secs(1));
    let first_leaving = PaneId::from_parts(crate::MuxName::Zellij, "terminal_8");
    assert!(views.depart(std::slice::from_ref(&first_leaving), clock.now()));
    let lagging = views.latest.since(before_failures);
    assert!(
        lagging.first().is_some_and(FetchUpdate::is_success),
        "a lagging view still replays the stripped success first"
    );
    assert!(
        lagging.last().is_some_and(|update| !update.is_success()),
        "a lagging view still replays the newer failure after the success"
    );
    let diagnostics = reduce(&views, &mut seen, &mut context, &mut ui, clock.timestamp());
    assert!(
        !lists(&context.current, &first_leaving),
        "the departed card left the view"
    );
    assert_eq!(context.health.failure_streak, 1);
    assert!(
        context.health.alert.is_none(),
        "a single failure must not arm an alert on republish: {:?}",
        context.health.alert
    );
    assert!(
        !diagnostics.iter().any(|event| matches!(
            event,
            DiagEvent::FetchFailure { .. } | DiagEvent::HealthAlert { .. }
        )),
        "republish must emit no health or failure diagnostics: {diagnostics:?}"
    );

    // Second failure arms the active outage alert; a second depart republish must keep it
    // active with its original `since` timestamp instead of marking it recovered.
    clock.advance(Duration::from_secs(1));
    let alert_since = clock.timestamp();
    views.publish(
        FetchUpdate::Failed {
            error: "still unreadable".into(),
        },
        clock.now(),
    );
    reduce(&views, &mut seen, &mut context, &mut ui, alert_since);
    assert_eq!(context.health.failure_streak, 2);
    let active = context.health.alert.as_ref().expect("outage alert armed");
    assert_eq!(active.since, alert_since);

    clock.advance(Duration::from_secs(1));
    let second_leaving = PaneId::from_parts(crate::MuxName::Zellij, "terminal_9");
    assert!(views.depart(std::slice::from_ref(&second_leaving), clock.now()));
    let diagnostics = reduce(&views, &mut seen, &mut context, &mut ui, clock.timestamp());
    assert!(
        !lists(&context.current, &second_leaving),
        "the second departed card left the view"
    );
    assert_eq!(context.health.failure_streak, 2);
    let alert = context
        .health
        .alert
        .as_ref()
        .expect("outage alert survives republish");
    assert!(
        alert.since == alert_since,
        "republish must keep the active outage alert from its first failure: {alert:?}"
    );
    assert!(
        !diagnostics.iter().any(|event| matches!(
            event,
            DiagEvent::FetchFailure { .. } | DiagEvent::HealthAlert { .. }
        )),
        "republish must emit no health or failure diagnostics: {diagnostics:?}"
    );
}

#[test]
fn roll_back_matching_respects_anchor_before_input() {
    use crate::sidebar_pane::app::fixtures::{pane as pane_ref, snapshot_with_panes, workspace};
    use crate::sidebar_pane::app::view_state::FocusRollback;

    let clock = clock();
    let mut views = Views::default();
    let sidebar = pane(10);
    let baseline = pane(11);
    let target = pane(12);
    let old_nonce = crate::ids::FocusNonce::new();
    let new_nonce = crate::ids::FocusNonce::new();
    let snap = snapshot_with_panes(
        &workspace(),
        vec![
            pane_ref("terminal_11", "tab_1"),
            pane_ref("terminal_12", "tab_1"),
        ],
    );
    let id = views.route(&sidebar, clock.now());
    views.entry_mut(id).context = Some(ViewContext::new(snap, clock.now()));
    {
        let ctx = views.entry_mut(id).context.as_mut().unwrap();
        ctx.pending_input_focus = Some(target.clone());
        ctx.focus_rollback = Some(FocusRollback {
            input: crate::ids::FocusNonce::new(),
            dispatched_nonce: None,
            anchor_before_input: Some(old_nonce),
            observed_nonce: None,
            started_at_ms: clock.now_ms(),
            target: target.clone(),
            baseline: Some(baseline),
            current_card: None,
            previous_card: None,
            older_cards: Vec::new(),
            entry_focus: None,
            label: "target".into(),
            agent: None,
        });
    }

    assert!(
        views
            .roll_back_matching(&target, old_nonce, clock.now())
            .is_empty()
    );
    let (state, ctx) = views.peek(&sidebar).expect("routed view");
    assert!(
        ctx.focus_rollback.is_some(),
        "prior anchor matching anchor_before_input must not roll back newer unacked pick"
    );
    assert_eq!(ctx.pending_input_focus, Some(target.clone()));
    assert_eq!(ctx.retired_anchor_nonce, None);
    assert!(!ctx.rollback_refold_pending);
    assert!(state.notice.is_none());

    assert_eq!(
        views.roll_back_matching(&target, new_nonce, clock.now()),
        vec![sidebar.clone()]
    );
    let (state, ctx) = views.peek(&sidebar).expect("routed view");
    assert!(
        ctx.focus_rollback.is_none(),
        "new unacked anchor must roll back the matching view"
    );
    assert_eq!(ctx.pending_input_focus, None);
    assert_eq!(ctx.retired_anchor_nonce, Some(new_nonce));
    assert!(ctx.rollback_refold_pending);
    assert_eq!(
        state.notice,
        Some(crate::sidebar_pane::render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        })
    );
}

#[test]
fn roll_back_matching_clears_and_notifies_no_rollback_pending_pick() {
    use crate::sidebar_pane::app::fixtures::{pane as pane_ref, snapshot_with_panes, workspace};

    let clock = clock();
    let mut views = Views::default();
    let sidebar = pane(10);
    let target = pane(12);
    let other = pane(13);
    let anchor_nonce = crate::ids::FocusNonce::new();
    let snap = snapshot_with_panes(&workspace(), vec![pane_ref("terminal_11", "tab_1")]);
    let id = views.route(&sidebar, clock.now());
    let entry = views.entry_mut(id);
    entry.context = Some(ViewContext::new(snap, clock.now()));
    entry.context.as_mut().unwrap().pending_input_focus = Some(target.clone());

    assert!(
        views
            .roll_back_matching(&other, crate::ids::FocusNonce::new(), clock.now())
            .is_empty()
    );
    let (state, ctx) = views.peek(&sidebar).expect("routed view");
    assert_eq!(ctx.pending_input_focus, Some(target.clone()));
    assert_eq!(ctx.retired_anchor_nonce, None);
    assert!(!ctx.rollback_refold_pending);
    assert!(state.notice.is_none());

    assert_eq!(
        views.roll_back_matching(&target, anchor_nonce, clock.now()),
        vec![sidebar.clone()]
    );
    let (state, ctx) = views.peek(&sidebar).expect("routed view");
    assert_eq!(
        ctx.pending_input_focus, None,
        "matching no-rollback pending pick must be cleared on bound failure"
    );
    assert_eq!(ctx.retired_anchor_nonce, Some(anchor_nonce));
    assert!(ctx.rollback_refold_pending);
    assert_eq!(
        state.notice,
        Some(crate::sidebar_pane::render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        }),
        "matching no-rollback pending pick must show the focus-failed notice"
    );
}
