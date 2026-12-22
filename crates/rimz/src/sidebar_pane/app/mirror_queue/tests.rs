use super::*;
use crate::sidebar_pane::app::fixtures;

#[test]
fn offer_flags_survive_an_older_subscriber_snapshot() {
    let own = pane(1);
    let (wake, _) = std::sync::mpsc::sync_channel(1);
    let instance_id = crate::SidebarInstanceId::new();
    let subscribers = Arc::new(Mutex::new(std::collections::BTreeMap::from([(
        instance_id.as_str().to_owned(),
        super::super::fetch::Subscriber {
            instance_id,
            own_pane: own.clone(),
            tick_seconds: 1,
            completion: Arc::default(),
            wake,
            mirror_offer: Arc::default(),
            deferred_revision: Arc::default(),
        },
    )])));
    let queue = Arc::new(MirrorQueue::new(subscribers));
    let now = Instant::now();
    queue.observe(record(3));
    let flag = queue.flag(&own);
    queue.step(now, Vec::new());
    queue.observe(record(3));
    assert!(queue.take(&own, now).is_none());
    queue.dispatch(now);
    assert!(
        flag.load(Ordering::Acquire),
        "an offered attachment must retain its flag across a stale membership snapshot"
    );
}

fn pane(index: usize) -> PaneId {
    PaneId::from_parts(crate::MuxName::Zellij, format!("terminal_{index}"))
}

fn record(current: usize) -> Arc<ViewsRecord> {
    let snapshot = fixtures::agent_snapshot(&fixtures::workspace());
    let panes = (0..8)
        .map(|index| fixtures::pane(&format!("terminal_{index}"), &format!("tab_{index}")))
        .collect();
    let mut fold = super::super::fetch::WorkspaceFold {
        workspace: crate::sidebar::enrich::WorkspaceSnapshot(snapshot),
        sampled_at: Instant::now(),
        frame: Some(Arc::new(crate::sidebar::frame::assemble_frame(
            panes,
            7,
            "rimz-test",
        ))),
    };
    for (index, tab) in Arc::make_mut(fold.frame.as_mut().unwrap())
        .tabs
        .iter_mut()
        .enumerate()
    {
        tab.position = (index < 7).then_some(index as u32);
    }
    let mut record = ViewsRecord::default();
    let id = super::super::views::Views::default()
        .presentation(&pane(current), Instant::now(), false)
        .0;
    record.mirror_target = Some((id, 1));
    record.fold = Some(Arc::new(fold));
    record.mirror_pane = Some(pane(current));
    Arc::new(record)
}

#[test]
fn sweep_ranks_neighbours_then_previous_and_keeps_unknown_mru_order() {
    let queue = MirrorQueue::default();
    let view = |index| ViewId::new_unchecked(format!("tab_{index}"));
    let original = [20, 5, 1, 21, 6, 4, 2].map(view);
    let mut views = original.clone();
    queue.rank_views(&mut views);
    assert_eq!(views, original, "no painted view keeps mux order");
    queue.observe(record(6));
    let mut current = record(3);
    let fold = Arc::make_mut(Arc::get_mut(&mut current).unwrap().fold.as_mut().unwrap());
    Arc::make_mut(fold.frame.as_mut().unwrap())
        .tabs
        .retain(|tab| {
            tab.position
                .is_some_and(|position| (1..=6).contains(&position))
        });
    queue.observe(current);
    queue.rank_views(&mut views);
    assert_eq!(views, [2, 4, 6, 1, 5, 20, 21].map(view));

    let mut unpainted = record(3);
    Arc::get_mut(&mut unpainted).unwrap().mirror_target = None;
    Arc::get_mut(&mut unpainted).unwrap().mirror_pane = None;
    queue.observe(unpainted);
    let mut views = original.clone();
    queue.rank_views(&mut views);
    assert_eq!(views, original, "a retained frame is not a painted view");
}

#[test]
fn sweep_reads_the_latest_host_wide_input_quiet_deadline() {
    let queue = MirrorQueue::default();
    let now = Instant::now();
    queue.hold(now);
    assert_eq!(queue.quiet_until(), Some(now + MIRROR_QUIET));
    queue.hold(now + Duration::from_millis(25));
    assert_eq!(
        queue.quiet_until(),
        Some(now + Duration::from_millis(25) + MIRROR_QUIET)
    );
}

#[test]
fn ranks_neighbours_then_previous_then_outward_then_unknown() {
    let queue = Arc::new(MirrorQueue::default());
    let now = Instant::now();
    let subscribers = (0..8)
        .filter(|index| *index != 3)
        .map(pane)
        .collect::<Vec<_>>();
    queue.observe(record(6));
    queue.observe(Arc::new(ViewsRecord::default()));
    queue.observe(record(6));
    let mut missing = record(6);
    Arc::get_mut(&mut missing).unwrap().mirror_pane = Some(pane(99));
    queue.observe(missing);
    queue.observe(record(3));
    for pane in &subscribers {
        assert!(queue.take(pane, now).is_none());
    }
    let mut order = Vec::new();
    loop {
        let (offered, _) = queue.step(now, subscribers.clone());
        if offered.is_empty() {
            break;
        }
        for pane in offered {
            order.push(pane.clone());
            drop(queue.take(&pane, now).unwrap());
        }
    }
    assert_eq!(order, [2, 4, 6, 1, 5, 0, 7].map(pane));
}

#[test]
fn ranks_neighbours_and_outward_distance_across_native_position_gaps() {
    for (positions, expected) in [
        (
            [None, Some(1), None, Some(3), Some(4), None, Some(9), None],
            vec![1, 4, 6],
        ),
        (
            [
                Some(0),
                Some(100),
                Some(200),
                Some(300),
                Some(301),
                Some(302),
                Some(303),
                None,
            ],
            vec![2, 4, 6, 1, 5, 0],
        ),
    ] {
        let queue = Arc::new(MirrorQueue::default());
        let now = Instant::now();
        let mut current = record(3);
        let fold = Arc::make_mut(Arc::get_mut(&mut current).unwrap().fold.as_mut().unwrap());
        let tabs = &mut Arc::make_mut(fold.frame.as_mut().unwrap()).tabs;
        for (tab, position) in tabs.iter_mut().zip(positions) {
            tab.position = position;
        }
        tabs.retain(|tab| tab.position.is_some());
        let subscribers = positions
            .iter()
            .enumerate()
            .filter(|(index, position)| *index != 3 && position.is_some())
            .map(|(index, _)| pane(index))
            .collect::<Vec<_>>();
        queue.observe(record(6));
        queue.observe(current);
        let mut order = Vec::new();
        loop {
            let (offered, _) = queue.step(now, subscribers.clone());
            if offered.is_empty() {
                break;
            }
            for pane in offered {
                order.push(pane.clone());
                drop(queue.take(&pane, now).unwrap());
            }
        }
        assert_eq!(order, expected.into_iter().map(pane).collect::<Vec<_>>());
    }
}

#[test]
fn ten_peers_share_four_slots_and_drop_releases_the_fifth() {
    let queue = Arc::new(MirrorQueue::default());
    let now = Instant::now();
    let subscribers = (10..20).map(pane).collect::<Vec<_>>();
    queue.observe(record(3));
    for pane in &subscribers {
        queue.take(pane, now);
    }
    let (first, _) = queue.step(now, subscribers.clone());
    assert_eq!(first.len(), MIRROR_POOL);
    let grant = queue.take(&first[0], now).unwrap();
    assert!(queue.step(now, subscribers.clone()).0.is_empty());
    {
        let state = queue.lock();
        assert_eq!(state.offers.len() + state.grants.len(), MIRROR_POOL);
    }
    drop(grant);
    assert_eq!(queue.step(now, subscribers).0.len(), 1);
}

#[test]
fn input_revokes_offers_but_not_grants_and_reranks_after_rest() {
    let queue = Arc::new(MirrorQueue::default());
    let now = Instant::now();
    let subscribers = (0..8).map(pane).collect::<Vec<_>>();
    queue.observe(record(3));
    for pane in &subscribers {
        queue.take(pane, now);
    }
    let offered = queue.step(now, subscribers.clone()).0;
    assert_eq!(offered.len(), 4);
    let grant = queue.take(&offered[0], now).unwrap();
    queue.hold(now);
    assert!(queue.take(&offered[1], now).is_none());
    assert!(
        queue
            .step(
                now + MIRROR_QUIET - Duration::from_nanos(1),
                subscribers.clone()
            )
            .0
            .is_empty()
    );
    assert_eq!(queue.lock().grants.len(), 1);
    drop(grant);
    queue.observe(record(5));
    let offered = queue.step(now + MIRROR_QUIET, subscribers).0;
    assert_eq!(&offered[..2], &[pane(4), pane(6)]);
}

#[test]
fn unpainted_drop_waits_for_a_new_due_pass_and_stale_offers_expire() {
    let queue = Arc::new(MirrorQueue::default());
    let now = Instant::now();
    let subscribers = vec![pane(1)];
    queue.observe(record(3));
    queue.take(&pane(1), now);
    assert_eq!(queue.step(now, subscribers.clone()).0, subscribers);
    drop(queue.take(&pane(1), now).unwrap());
    assert!(queue.step(now, subscribers.clone()).0.is_empty());
    assert!(queue.take(&pane(1), now).is_none());
    assert_eq!(queue.step(now, subscribers.clone()).0, subscribers);
    assert!(queue.take(&pane(1), now + OFFER_LEASE).is_none());
    queue.step(now + OFFER_LEASE, Vec::new());
    assert!(queue.lock().pending.is_empty());
    assert!(!queue.flag(&pane(1)).load(Ordering::Acquire));
}

fn record_with_tabs(
    tabs_spec: &[(usize, &str, Option<u32>)],
    current_pane: usize,
    layout_seq: u64,
    composed_rev: u64,
) -> Arc<ViewsRecord> {
    let snapshot = fixtures::agent_snapshot(&fixtures::workspace());
    let panes = tabs_spec
        .iter()
        .map(|(pane_idx, view_id, _)| fixtures::pane(&format!("terminal_{pane_idx}"), view_id))
        .collect();
    let mut frame = crate::sidebar::frame::assemble_frame(panes, 7, "rimz-test");
    for tab in &mut frame.tabs {
        tab.position = tabs_spec
            .iter()
            .find(|(_, view_id, _)| tab.view_id.as_str() == *view_id)
            .and_then(|(_, _, pos)| *pos);
    }
    let fold = super::super::fetch::WorkspaceFold {
        workspace: crate::sidebar::enrich::WorkspaceSnapshot(snapshot),
        sampled_at: Instant::now(),
        frame: Some(Arc::new(frame)),
    };
    let mut record = ViewsRecord::default();
    let id = super::super::views::Views::default()
        .presentation(&pane(current_pane), Instant::now(), false)
        .0;
    record.mirror_target = Some((id, layout_seq));
    record.mirror_composed = composed_rev;
    record.fold = Some(Arc::new(fold));
    record.mirror_pane = Some(pane(current_pane));
    Arc::new(record)
}

fn drain_all_offers(queue: &Arc<MirrorQueue>, now: Instant, subscribers: &[PaneId]) {
    loop {
        let (offered, _) = queue.step(now, subscribers.to_vec());
        if offered.is_empty() {
            break;
        }
        for p in offered {
            drop(queue.take(&p, now).unwrap());
        }
    }
}

#[test]
fn depart_wait_answers_once_awaited_tabs_mirrored_while_distant_stays_pending() {
    let queue = Arc::new(MirrorQueue::default());
    let now = Instant::now();
    let tabs: Vec<(usize, &str, Option<u32>)> = vec![
        (0, "tab_0", Some(0)),
        (1, "tab_1", Some(1)),
        (2, "tab_2", Some(2)),
        (3, "tab_3", Some(3)),
        (4, "tab_4", Some(4)),
        (5, "tab_5", Some(5)),
        (6, "tab_6", Some(6)),
        (7, "tab_7", Some(7)),
    ];
    let subscribers: Vec<PaneId> = [0, 1, 2, 4, 5, 6, 7].into_iter().map(pane).collect();
    queue.observe(record_with_tabs(&tabs, 5, 1, 1));
    queue.observe(record_with_tabs(&tabs, 3, 1, 1));
    drain_all_offers(&queue, now, &subscribers);

    // Depart tab 3: awaited tabs are left (2), right (4), recent (5), first (0).
    let wait = queue.arm_depart(&[pane(3)]);
    queue.observe(record_with_tabs(&tabs, 3, 2, 2));
    let (offered, _) = queue.step(now, subscribers.clone());
    assert_eq!(
        offered,
        [2, 4, 5, 0].map(pane),
        "awaited tabs (including first-position tab 0) must be offered ahead of distant tab 1"
    );
    for idx in [2, 4, 5] {
        drop(queue.take(&pane(idx), now).unwrap());
    }
    // Tab 0 is still offered, so wait_mirrored must keep waiting.
    let partial = queue.arm_depart(&[pane(3)]);
    let started = Instant::now();
    queue.wait_mirrored(2, partial, started + Duration::from_millis(40));
    assert!(
        started.elapsed() >= Duration::from_millis(30),
        "wait_mirrored must not return while awaited first-position tab 0 is still unmirrored"
    );
    // Complete tab 0 while distant tabs 1, 6, 7 remain pending.
    drop(queue.take(&pane(0), now).unwrap());
    let started = Instant::now();
    queue.wait_mirrored(2, wait, started + Duration::from_secs(5));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "wait_mirrored should return immediately once awaited tabs mirrored"
    );
    let pending = &queue.lock().pending;
    for distant in [1, 6, 7] {
        assert!(
            pending.contains(&pane(distant)),
            "distant tab {distant} should still be pending"
        );
    }
}

#[test]
fn depart_of_first_tab_offers_and_awaits_last_tab() {
    let queue = Arc::new(MirrorQueue::default());
    let now = Instant::now();
    let tabs: Vec<(usize, &str, Option<u32>)> = vec![
        (0, "tab_0", Some(0)),
        (1, "tab_1", Some(1)),
        (2, "tab_2", Some(2)),
        (3, "tab_3", Some(3)),
        (4, "tab_4", Some(4)),
        (5, "tab_5", Some(5)),
        (6, "tab_6", Some(6)),
        (7, "tab_7", Some(7)),
    ];
    let subscribers: Vec<PaneId> = (1..8).map(pane).collect();
    queue.observe(record_with_tabs(&tabs, 4, 1, 1));
    queue.observe(record_with_tabs(&tabs, 0, 1, 1));
    drain_all_offers(&queue, now, &subscribers);

    // Depart tab 0: awaited tabs are right (1), recent (4), wrapped-left / last (7).
    let wait = queue.arm_depart(&[pane(0)]);
    queue.observe(record_with_tabs(&tabs, 0, 2, 2));
    let (offered, _) = queue.step(now, subscribers.clone());
    assert_eq!(
        &offered[..3],
        &[1, 4, 7].map(pane),
        "closing first tab must prioritize right (1), recent (4), and last (7)"
    );
    drop(queue.take(&pane(1), now).unwrap());
    drop(queue.take(&pane(4), now).unwrap());
    // Last tab (7) is still offered, so wait_mirrored must wait for it.
    let partial = queue.arm_depart(&[pane(0)]);
    let started = Instant::now();
    queue.wait_mirrored(2, partial, started + Duration::from_millis(40));
    assert!(
        started.elapsed() >= Duration::from_millis(30),
        "first tab close must wait for wrapped-left last tab 7"
    );
    // Complete tab 7 while non-awaited tab 2 stays offered and 3, 5, 6 stay pending.
    drop(queue.take(&pane(7), now).unwrap());
    let started = Instant::now();
    queue.wait_mirrored(2, wait, started + Duration::from_secs(5));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "first tab close should return once right, recent, and last tabs mirrored"
    );
}

#[test]
fn consecutive_closes_survive_zellij_tab_renumbering_to_await_real_most_recent_tab() {
    let queue = Arc::new(MirrorQueue::default());
    let now = Instant::now();
    let initial_tabs: Vec<(usize, &str, Option<u32>)> = vec![
        (10, "tab_0", Some(0)),
        (11, "tab_1", Some(1)),
        (12, "tab_2", Some(2)),
        (13, "tab_3", Some(3)),
        (14, "tab_4", Some(4)),
        (15, "tab_5", Some(5)),
    ];
    // Visit tab 5 (pane 15), then tab 1 (pane 11), then tab 3 (pane 13).
    queue.observe(record_with_tabs(&initial_tabs, 15, 1, 1));
    queue.observe(record_with_tabs(&initial_tabs, 11, 1, 1));
    queue.observe(record_with_tabs(&initial_tabs, 13, 1, 1));

    // Close tab 3 (pane 13): Zellij renumbers former tab_4 -> tab_3 (pane 14) and former
    // tab_5 -> tab_4 (pane 15), and the client lands on tab_1 (pane 11).
    let after_first_close: Vec<(usize, &str, Option<u32>)> = vec![
        (10, "tab_0", Some(0)),
        (11, "tab_1", Some(1)),
        (12, "tab_2", Some(2)),
        (14, "tab_3", Some(3)),
        (15, "tab_4", Some(4)),
    ];
    let subscribers: Vec<PaneId> = [10, 12, 14, 15].into_iter().map(pane).collect();
    queue.observe(record_with_tabs(&after_first_close, 11, 2, 2));
    drain_all_offers(&queue, now, &subscribers);

    // Consecutive close of tab_1 (pane 11): awaited tabs must be left/first (10), right (12),
    // and the real most-recent still-present tab (pane 15, now tab_4), NOT pane 14 (now tab_3).
    let wait = queue.arm_depart(&[pane(11)]);
    queue.observe(record_with_tabs(&after_first_close, 11, 3, 3));
    let (offered, _) = queue.step(now, subscribers.clone());
    assert_eq!(
        &offered[..3],
        &[10, 12, 15].map(pane),
        "real most-recent pane 15 must survive tab renumbering ahead of pane 14"
    );
    drop(queue.take(&pane(10), now).unwrap());
    drop(queue.take(&pane(12), now).unwrap());
    let partial = queue.arm_depart(&[pane(11)]);
    let started = Instant::now();
    queue.wait_mirrored(3, partial, started + Duration::from_millis(40));
    assert!(
        started.elapsed() >= Duration::from_millis(30),
        "consecutive close must wait for real most-recent pane 15"
    );
    // Complete pane 15 while pane 14 still holds its offer.
    drop(queue.take(&pane(15), now).unwrap());
    let started = Instant::now();
    queue.wait_mirrored(3, wait, started + Duration::from_secs(5));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "consecutive close should return without waiting for non-awaited pane 14"
    );
}

#[test]
fn depart_with_unknown_position_falls_back_to_full_wait() {
    let queue = Arc::new(MirrorQueue::default());
    let now = Instant::now();
    let tabs: Vec<(usize, &str, Option<u32>)> = vec![
        (0, "tab_0", Some(0)),
        (1, "tab_1", Some(1)),
        (2, "tab_2", None),
        (3, "tab_3", Some(3)),
        (4, "tab_4", Some(4)),
        (5, "tab_5", Some(5)),
    ];
    let subscribers: Vec<PaneId> = [0, 1, 3, 4, 5].into_iter().map(pane).collect();
    queue.observe(record_with_tabs(&tabs, 0, 1, 1));
    queue.observe(record_with_tabs(&tabs, 2, 1, 1));
    drain_all_offers(&queue, now, &subscribers);

    let wait = queue.arm_depart(&[pane(2)]);
    queue.observe(record_with_tabs(&tabs, 2, 2, 2));
    // Complete every subscriber except distant pane 5.
    let (first_wave, _) = queue.step(now, subscribers.clone());
    for p in first_wave {
        if p != pane(5) {
            drop(queue.take(&p, now).unwrap());
        }
    }
    let (second_wave, _) = queue.step(now, subscribers.clone());
    for p in second_wave {
        if p != pane(5) {
            drop(queue.take(&p, now).unwrap());
        }
    }
    // Pane 5 is still offered; unknown departing position must fall back to full wait.
    let partial = queue.arm_depart(&[pane(2)]);
    let started = Instant::now();
    queue.wait_mirrored(2, partial, started + Duration::from_millis(40));
    assert!(
        started.elapsed() >= Duration::from_millis(30),
        "unknown departing tab position must wait for all eligible hidden panes"
    );
    drop(queue.take(&pane(5), now).unwrap());
    let started = Instant::now();
    queue.wait_mirrored(2, wait, started + Duration::from_secs(5));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "full wait should return once the final pane mirrors"
    );
}

fn frame_with_work_and_sidebar_tabs(count: usize) -> Arc<crate::sidebar::frame::PaneFrame> {
    let mut panes = Vec::with_capacity(count * 2);
    for idx in 0..count {
        let view = format!("tab_{idx}");
        let mut sidebar = fixtures::pane(&format!("terminal_{}", 100 + idx), &view);
        sidebar.command = Some("rimz-sidebar".to_owned());
        panes.push(sidebar);
        panes.push(fixtures::pane(&format!("terminal_{idx}"), &view));
    }
    let mut frame = crate::sidebar::frame::assemble_frame(panes, 7, "rimz-test");
    for idx in 0..count {
        let view = format!("tab_{idx}");
        if let Some(tab) = frame
            .tabs
            .iter_mut()
            .find(|tab| tab.view_id.as_str() == view)
        {
            tab.position = Some(idx as u32);
        }
    }
    Arc::new(frame)
}

fn record_on_frame(
    frame: &Arc<crate::sidebar::frame::PaneFrame>,
    current_pane: usize,
    layout_seq: u64,
    composed_rev: u64,
    departed: &[usize],
) -> Arc<ViewsRecord> {
    let snapshot = fixtures::agent_snapshot(&fixtures::workspace());
    let fold = super::super::fetch::WorkspaceFold {
        workspace: crate::sidebar::enrich::WorkspaceSnapshot(snapshot),
        sampled_at: Instant::now(),
        frame: Some(frame.clone()),
    };
    let mut record = ViewsRecord::default();
    let id = super::super::views::Views::default()
        .presentation(&pane(current_pane), Instant::now(), false)
        .0;
    record.mirror_target = Some((id, layout_seq));
    record.mirror_composed = composed_rev;
    record.fold = Some(Arc::new(fold));
    record.mirror_pane = Some(pane(current_pane));
    record
        .latest
        .set_departed_for_test(departed.iter().copied().map(pane).collect());
    Arc::new(record)
}

#[test]
fn rapid_consecutive_departs_without_a_new_frame_skip_already_departed_tabs() {
    let now = Instant::now();

    // Case (a): MRU sweep. Visit 5 -> 1 -> 3, depart 3, land on 1, depart 1 on the same frame.
    // The second depart must skip departed tab 3 and await real MRU tab 5 alongside 0 and 2.
    {
        let frame = frame_with_work_and_sidebar_tabs(6);
        let queue = Arc::new(MirrorQueue::default());
        let subscribers: Vec<PaneId> = [100, 102, 103, 104, 105].into_iter().map(pane).collect();
        queue.observe(record_on_frame(&frame, 105, 1, 1, &[]));
        queue.observe(record_on_frame(&frame, 101, 1, 1, &[]));
        queue.observe(record_on_frame(&frame, 103, 1, 1, &[]));
        drain_all_offers(&queue, now, &subscribers);

        // First depart: tab 3.
        queue.observe(record_on_frame(&frame, 103, 2, 2, &[3]));
        let first_wait = queue.arm_depart(&[pane(3)]);
        drain_all_offers(&queue, now, &subscribers);
        drop(first_wait);

        // Land on tab 1, then immediately depart tab 1 with no new frame.
        queue.observe(record_on_frame(&frame, 101, 2, 2, &[3]));
        queue.observe(record_on_frame(&frame, 101, 3, 3, &[1, 3]));
        let second_wait = queue.arm_depart(&[pane(1)]);
        let (offered, _) = queue.step(now, subscribers.clone());
        assert!(
            !offered.contains(&pane(103)),
            "departed tab 3 must never be offered: {offered:?}"
        );
        assert_eq!(
            &offered[..3],
            &[100, 102, 105].map(pane),
            "MRU sweep must offer left/first (100), right (102), and real MRU (105): {offered:?}"
        );
        drop(queue.take(&pane(100), now).unwrap());
        drop(queue.take(&pane(102), now).unwrap());
        let partial = queue.arm_depart(&[pane(1)]);
        let started = Instant::now();
        queue.wait_mirrored(3, partial, started + Duration::from_millis(40));
        assert!(
            started.elapsed() >= Duration::from_millis(30),
            "MRU sweep must wait for real MRU tab 5"
        );
        drop(queue.take(&pane(105), now).unwrap());
        let started = Instant::now();
        queue.wait_mirrored(3, second_wait, started + Duration::from_secs(5));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "MRU sweep should return once 0, 2, and 5 mirrored"
        );
    }

    // Case (b): First-tab wrap. Visit 3 -> 0, depart 0, land on 1, depart 1 on the same frame.
    // Tab 1 is now first among surviving tabs, so left wraps to last tab 5 (not departed tab 0).
    {
        let frame = frame_with_work_and_sidebar_tabs(6);
        let queue = Arc::new(MirrorQueue::default());
        let subscribers: Vec<PaneId> = [100, 102, 103, 104, 105].into_iter().map(pane).collect();
        queue.observe(record_on_frame(&frame, 103, 1, 1, &[]));
        queue.observe(record_on_frame(&frame, 100, 1, 1, &[]));
        drain_all_offers(&queue, now, &subscribers);

        // First depart: tab 0.
        queue.observe(record_on_frame(&frame, 100, 2, 2, &[0]));
        let first_wait = queue.arm_depart(&[pane(0)]);
        drain_all_offers(&queue, now, &subscribers);
        drop(first_wait);

        // Land on tab 1, then immediately depart tab 1 with no new frame.
        queue.observe(record_on_frame(&frame, 101, 2, 2, &[0]));
        queue.observe(record_on_frame(&frame, 101, 3, 3, &[0, 1]));
        let second_wait = queue.arm_depart(&[pane(1)]);
        let (offered, _) = queue.step(now, subscribers.clone());
        assert!(
            !offered.contains(&pane(100)),
            "departed tab 0 must never be offered: {offered:?}"
        );
        assert_eq!(
            &offered[..3],
            &[102, 103, 105].map(pane),
            "first-tab wrap must offer right (102), MRU (103), and wrapped last (105): {offered:?}"
        );
        drop(queue.take(&pane(102), now).unwrap());
        drop(queue.take(&pane(103), now).unwrap());
        let partial = queue.arm_depart(&[pane(1)]);
        let started = Instant::now();
        queue.wait_mirrored(3, partial, started + Duration::from_millis(40));
        assert!(
            started.elapsed() >= Duration::from_millis(30),
            "first-tab wrap must wait for wrapped last tab 5"
        );
        drop(queue.take(&pane(105), now).unwrap());
        let started = Instant::now();
        queue.wait_mirrored(3, second_wait, started + Duration::from_secs(5));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "first-tab wrap should return once 2, 3, and 5 mirrored"
        );
    }

    // Case (c): Adjacent sweep. Visit 5 -> 2, depart 2, land on 1, depart 1 on the same frame.
    // Right neighbour of tab 1 must skip departed tab 2 and await tab 3.
    {
        let frame = frame_with_work_and_sidebar_tabs(6);
        let queue = Arc::new(MirrorQueue::default());
        let subscribers: Vec<PaneId> = [100, 102, 103, 104, 105].into_iter().map(pane).collect();
        queue.observe(record_on_frame(&frame, 105, 1, 1, &[]));
        queue.observe(record_on_frame(&frame, 102, 1, 1, &[]));
        drain_all_offers(&queue, now, &subscribers);

        // First depart: tab 2.
        queue.observe(record_on_frame(&frame, 102, 2, 2, &[2]));
        let first_wait = queue.arm_depart(&[pane(2)]);
        drain_all_offers(&queue, now, &subscribers);
        drop(first_wait);

        // Land on tab 1, then immediately depart tab 1 with no new frame.
        queue.observe(record_on_frame(&frame, 101, 2, 2, &[2]));
        queue.observe(record_on_frame(&frame, 101, 3, 3, &[1, 2]));
        let second_wait = queue.arm_depart(&[pane(1)]);
        let (offered, _) = queue.step(now, subscribers.clone());
        assert!(
            !offered.contains(&pane(102)),
            "departed tab 2 must never be offered: {offered:?}"
        );
        assert_eq!(
            &offered[..3],
            &[100, 103, 105].map(pane),
            "adjacent sweep must offer left/first (100), right (103), and MRU (105): {offered:?}"
        );
        drop(queue.take(&pane(100), now).unwrap());
        drop(queue.take(&pane(105), now).unwrap());
        let partial = queue.arm_depart(&[pane(1)]);
        let started = Instant::now();
        queue.wait_mirrored(3, partial, started + Duration::from_millis(40));
        assert!(
            started.elapsed() >= Duration::from_millis(30),
            "adjacent sweep must wait for right neighbour tab 3"
        );
        drop(queue.take(&pane(103), now).unwrap());
        let started = Instant::now();
        queue.wait_mirrored(3, second_wait, started + Duration::from_secs(5));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "adjacent sweep should return once 0, 3, and 5 mirrored"
        );
    }
}

#[test]
fn depart_wait_still_waits_for_mirror_source_compose_when_only_distant_hidden_pane_is_eligible() {
    let queue = Arc::new(MirrorQueue::default());
    let now = Instant::now();
    let tabs: Vec<(usize, &str, Option<u32>)> = vec![
        (0, "tab_0", Some(0)),
        (1, "tab_1", Some(1)),
        (2, "tab_2", Some(2)),
        (3, "tab_3", Some(3)),
    ];
    // Landing tab 1 (mirror source) and wrapped-left tab 3 are both mapped; only distant tab 2
    // is hidden and eligible.
    let make_record = |layout_seq, composed_rev| {
        let mut rec = record_with_tabs(&tabs, 1, layout_seq, composed_rev);
        Arc::get_mut(&mut rec)
            .unwrap()
            .set_mapped_for_test([pane(1), pane(3)]);
        rec
    };
    let subscribers = vec![pane(1), pane(2), pane(3)];
    queue.observe(make_record(1, 1));
    drain_all_offers(&queue, now, &subscribers);

    // Depart tab 0 (revision 2): awaited panes are 1 and 3 (both mapped). The mirror source has
    // not yet composed revision 2, so wait_mirrored must wait for mirror_composed >= 2.
    let partial = queue.arm_depart(&[pane(0)]);
    let started = Instant::now();
    queue.wait_mirrored(2, partial, started + Duration::from_millis(40));
    assert!(
        started.elapsed() >= Duration::from_millis(30),
        "wait_mirrored must wait for mirror_composed >= revision even when awaited panes are mapped"
    );

    // Delay the source's composition; once composed and stepped (leaving distant pane 2 pending),
    // wait_mirrored must wake and return without waiting for distant pane 2 to mirror.
    let wait = queue.arm_depart(&[pane(0)]);
    let queue_bg = queue.clone();
    let subscribers_bg = subscribers.clone();
    let composed = make_record(2, 2);
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(35));
        queue_bg.observe(composed);
        std::thread::sleep(Duration::from_millis(100));
        queue_bg.step(now, subscribers_bg);
    });
    let started = Instant::now();
    queue.wait_mirrored(2, wait, started + Duration::from_secs(5));
    let elapsed = started.elapsed();
    handle.join().unwrap();
    assert!(
        elapsed >= Duration::from_millis(25) && elapsed < Duration::from_millis(500),
        "wait_mirrored should wait for source compose and then return without distant pane 2: {elapsed:?}"
    );
    assert!(
        queue.lock().offers.contains_key(&pane(2)) || queue.lock().pending.contains(&pane(2)),
        "distant pane 2 should still be unmirrored"
    );
}
