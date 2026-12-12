use super::*;

fn pane() -> PaneId {
    PaneId::from_parts(MuxName::Tmux, "%1")
}

fn clients() -> Vec<ClientPaneView> {
    vec![ClientPaneView {
        client_id: MuxClientId::Tmux("human".into()),
        pane_id: pane(),
    }]
}

fn sample(atime_s: u64) -> TtySample {
    TtySample {
        tty: "/dev/pts/1".into(),
        atime_s,
        taken_at: Instant::now(),
        taken_at_ms: atime_s * 1_000,
    }
}

fn record() -> TypingRecord {
    TypingRecord {
        panes: HashMap::from([(
            pane(),
            PaneInput {
                tty: Some("/dev/pts/1".into()),
                atime_s: Some(10),
                viewers: BTreeSet::from([clients()[0].client_id.clone()]),
                ..Default::default()
            },
        )]),
    }
}

fn observe(record: &mut TypingRecord, atime_s: u64, clients: &[ClientPaneView], now_ms: u64) {
    let sample = sample(atime_s);
    record.observe(
        &pane(),
        &sample,
        &TypingView::Focused(clients),
        Some(sample.taken_at),
        now_ms,
    );
}

#[test]
fn baseline_records_atime_and_viewers_without_counting_input() {
    let mut record = TypingRecord::default();
    record.set_tty(&pane(), "/dev/pts/1".into());
    observe(&mut record, 10, &clients(), 10_000);
    assert_eq!(
        record.panes.get(&pane()).map(|entry| (
            entry.atime_s,
            entry.viewers.clone(),
            entry.input_ms
        )),
        Some((
            Some(10),
            BTreeSet::from([clients()[0].client_id.clone()]),
            None
        ))
    );
}

#[test]
fn samples_do_not_apply_after_the_tty_changes_or_the_entry_disappears() {
    let sample = sample(20);
    for mut record in [record(), TypingRecord::default()] {
        if record.panes.contains_key(&pane()) {
            record.set_tty(&pane(), "/dev/pts/2".into());
        }
        let prior = record.clone();
        let pending = record.observe(
            &pane(),
            &sample,
            &TypingView::Focused(&clients()),
            Some(sample.taken_at),
            20_000,
        );
        assert_eq!((pending, record == prior), (false, true));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_unfocused_client_does_not_count_an_advance() {
    let mut record = record();
    let mut view = crate::mux::ClientView {
        clients: clients(),
        ..Default::default()
    };
    view.presence
        .unfocused_clients
        .insert(clients()[0].client_id.clone());
    observe(&mut record, 20, &view.typing_clients(), 20_000);
    let entry = &record.panes[&pane()];
    assert_eq!((entry.viewers.is_empty(), entry.input_ms), (true, None));
}

#[cfg(target_os = "linux")]
#[test]
fn terminal_focus_return_is_an_arrival_without_a_pane_change() {
    let mut record = record();
    let mut view = crate::mux::ClientView {
        clients: clients(),
        ..Default::default()
    };
    view.presence
        .unfocused_clients
        .insert(clients()[0].client_id.clone());
    observe(&mut record, 10, &view.typing_clients(), 10_000);
    view.presence.unfocused_clients.clear();
    observe(&mut record, 20, &view.typing_clients(), 20_000);
    let entry = &record.panes[&pane()];
    assert_eq!((entry.quiet_until_ms, entry.input_ms), (28_000, None));
}

#[test]
fn unreported_focus_needs_a_viewing_clients_clock_at_the_atime_minus_one_second() {
    let clients = clients();
    let actual = [None, Some(18_999), Some(19_000), Some(20_000)].map(|clock| {
        let mut record = record();
        let mut clocks = BTreeMap::from([(MuxClientId::Tmux("elsewhere".into()), 20_000)]);
        if let Some(clock) = clock {
            clocks.insert(clients[0].client_id.clone(), clock);
        }
        let sample = TtySample {
            taken_at_ms: 23_000,
            ..sample(20)
        };
        let pending = record.observe(
            &pane(),
            &sample,
            &TypingView::for_mux(MuxName::Zellij, &clients, &clocks),
            Some(sample.taken_at),
            23_000,
        );
        (pending, record.panes[&pane()].input_ms)
    });
    assert_eq!(
        actual,
        [
            (false, None),
            (false, None),
            (false, Some(20_000)),
            (false, Some(20_000))
        ]
    );
}

#[test]
fn unreported_focus_waits_for_a_late_clock_only_within_the_stat_grace() {
    let clients = clients();
    let actual = [false, true].map(|late_clock| {
        let mut record = record();
        let mut clocks = BTreeMap::from([(clients[0].client_id.clone(), 18_999)]);
        let mut sample = TtySample {
            taken_at_ms: 21_999,
            ..sample(20)
        };
        let pending = record.observe(
            &pane(),
            &sample,
            &TypingView::for_mux(MuxName::Zellij, &clients, &clocks),
            Some(sample.taken_at),
            99_000,
        );
        let deferred = (
            pending,
            record.panes[&pane()].atime_s,
            record.panes[&pane()].input_ms,
        );
        if late_clock {
            clocks.insert(clients[0].client_id.clone(), 19_000);
        } else {
            sample.taken_at_ms = 22_000;
        }
        let pending = record.observe(
            &pane(),
            &sample,
            &TypingView::for_mux(MuxName::Zellij, &clients, &clocks),
            Some(sample.taken_at),
            100_000,
        );
        (
            deferred,
            pending,
            record.panes[&pane()].atime_s,
            record.panes[&pane()].input_ms,
        )
    });
    assert_eq!(
        actual,
        [
            ((true, Some(10), None), false, Some(20), None),
            ((true, Some(10), None), false, Some(20), Some(20_000)),
        ]
    );
}

#[test]
fn viewed_advance_at_or_past_the_exclusion_counts() {
    let actual = [20, 21].map(|atime| {
        let mut record = record();
        record.panes.get_mut(&pane()).unwrap().quiet_until_ms = 20_000;
        observe(&mut record, atime, &clients(), 22_000);
        record.panes[&pane()].input_ms
    });
    assert_eq!(actual, [Some(20_000), Some(21_000)]);
}

#[test]
fn departure_consumes_the_advance_without_counting_focus_out() {
    let mut record = record();
    observe(&mut record, 20, &[], 20_000);
    let entry = &record.panes[&pane()];
    assert_eq!(
        (entry.atime_s, entry.viewers.is_empty(), entry.input_ms),
        (Some(20), true, None)
    );
}

#[test]
fn send_excludes_an_advance_below_the_raised_deadline() {
    let mut record = record();
    record.sent(&pane(), 20_000);
    record.sent(&pane(), 19_000);
    observe(&mut record, 27, &clients(), 27_000);
    let entry = &record.panes[&pane()];
    assert_eq!(
        (entry.atime_s, entry.quiet_until_ms, entry.input_ms),
        (Some(27), 28_000, None)
    );
}

#[test]
fn arrival_excludes_the_same_observations_advance() {
    let mut record = record();
    record.panes.get_mut(&pane()).unwrap().viewers.clear();
    observe(&mut record, 20, &clients(), 20_000);
    let entry = &record.panes[&pane()];
    assert_eq!(
        (entry.atime_s, entry.quiet_until_ms, entry.input_ms),
        (Some(20), 28_000, None)
    );
}

#[test]
fn pre_stat_view_leaves_an_advance_pending_until_a_fresh_read() {
    let mut record = record();
    let sample = sample(20);
    let pending = record.observe(
        &pane(),
        &sample,
        &TypingView::Focused(&clients()),
        Some(sample.taken_at - Duration::from_secs(1)),
        20_000,
    );
    let deferred = (
        pending,
        record.panes[&pane()].atime_s,
        record.panes[&pane()].input_ms,
    );
    let pending = record.observe(
        &pane(),
        &sample,
        &TypingView::Focused(&clients()),
        Some(sample.taken_at),
        20_000,
    );
    assert_eq!(
        (deferred, pending, record.panes[&pane()].input_ms),
        ((true, Some(10), None), false, Some(20_000))
    );
}

#[test]
fn reapplying_a_view_does_not_move_its_arrival_exclusion() {
    let mut record = record();
    record.panes.get_mut(&pane()).unwrap().viewers.clear();
    observe(&mut record, 10, &clients(), 20_000);
    let prior = record.clone();
    observe(&mut record, 10, &clients(), 21_000);
    assert_eq!(
        (record.panes[&pane()].quiet_until_ms, record == prior),
        (28_000, true)
    );
}

#[test]
fn counted_input_outlives_the_viewer_leaving() {
    let mut record = record();
    observe(&mut record, 20, &clients(), 20_000);
    observe(&mut record, 21, &[], 21_000);
    assert_eq!(
        InputSource::Tty(&record).deadline(&pane(), Some(Duration::from_secs(30))),
        Some(50_000)
    );
}

#[test]
fn both_sources_share_the_hold_setting_but_not_the_input_rule() {
    let mut record = record();
    observe(&mut record, 20, &clients(), 20_000);
    let clients = clients();
    let clocks = BTreeMap::from([(clients[0].client_id.clone(), 25_000)]);
    let actual = [
        InputSource::Tty(&record),
        InputSource::ClientClocks {
            clients: &clients,
            input_ms: &clocks,
        },
    ]
    .map(|source| {
        [
            source.deadline(&pane(), Some(Duration::from_secs(30))),
            source.deadline(&pane(), None),
        ]
    });
    assert_eq!(actual, [[Some(50_000), None], [Some(55_000), None]]);
}

#[test]
fn load_strict_treats_missing_as_empty_and_refuses_corrupt_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = RuntimePaths::under(
        crate::ids::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .expect("runtime");

    assert_eq!(
        TypingRecord::load_strict(&runtime).expect("missing is empty"),
        TypingRecord::default()
    );
    std::fs::create_dir_all(runtime.typing_path().parent().expect("parent")).expect("dir");
    std::fs::write(runtime.typing_path(), b"{broken").expect("write");
    assert!(
        TypingRecord::load_strict(&runtime).is_err(),
        "corrupt typing.json must fail strict load"
    );
}

#[test]
fn has_tty_reflects_recorded_pane_tty() {
    let mut record = TypingRecord::default();
    assert!(!record.has_tty(&pane()));
    record.set_tty(&pane(), PathBuf::from("/dev/pts/42"));
    assert!(record.has_tty(&pane()));
}

#[cfg(target_os = "linux")]
#[test]
fn observe_deadline_returns_recorded_deadline_without_tty_and_classifies_errors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = RuntimePaths::under(
        crate::ids::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .expect("runtime");
    let hold = Duration::from_secs(30);
    let mut view_calls = 0usize;
    let fail_view = || -> Result<crate::mux::ClientView, crate::mux::MuxErr> {
        Err(crate::mux::MuxErr::Command {
            program: "mux".to_owned(),
            args: "list-clients".to_owned(),
            stderr: "down".to_owned(),
        })
    };

    let deadline = InputSource::observe_deadline(&runtime, &pane(), hold, 50_000, || {
        view_calls += 1;
        Ok(crate::mux::ClientView::default())
    })
    .expect("missing record is ok");
    assert_eq!((deadline, view_calls), (None, 0));

    std::fs::create_dir_all(runtime.typing_path().parent().expect("parent")).expect("dir");
    let raw = serde_json::json!({
        "panes": {
            pane().to_string(): {
                "tty": null, "atime_s": null, "viewers": [],
                "quiet_until_ms": 0, "input_ms": 40_000
            }
        }
    });
    std::fs::write(
        runtime.typing_path(),
        serde_json::to_vec(&raw).expect("json"),
    )
    .expect("write");
    let deadline = InputSource::observe_deadline(&runtime, &pane(), hold, 50_000, || {
        view_calls += 1;
        Ok(crate::mux::ClientView::default())
    })
    .expect("stored deadline");
    assert_eq!((deadline, view_calls), (Some(70_000), 0));

    std::fs::write(runtime.typing_path(), b"{broken").expect("corrupt");
    let err = InputSource::observe_deadline(&runtime, &pane(), hold, 50_000, || {
        view_calls += 1;
        Ok(crate::mux::ClientView::default())
    })
    .unwrap_err();
    assert!(matches!(err, TypingDeadlineErr::Record(_)), "{err:?}");
    assert_eq!(view_calls, 0);

    TypingRecord::update(&runtime, |record| {
        record.set_tty(&pane(), dir.path().join("no-such-tty"));
    })
    .expect("write missing tty");
    let err = InputSource::observe_deadline(&runtime, &pane(), hold, 50_000, || {
        view_calls += 1;
        Ok(crate::mux::ClientView::default())
    })
    .unwrap_err();
    assert!(matches!(err, TypingDeadlineErr::Sample(_)), "{err:?}");
    assert_eq!(view_calls, 0);

    let tty = dir.path().join("pane-tty");
    std::fs::write(&tty, b"").expect("tty");
    TypingRecord::update(&runtime, |record| {
        record.set_tty(&pane(), tty);
    })
    .expect("write tty");
    let err =
        InputSource::observe_deadline(&runtime, &pane(), hold, 50_000, fail_view).unwrap_err();
    assert!(matches!(err, TypingDeadlineErr::View(_)), "{err:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn observe_deadline_holds_during_pending_zellij_corroboration() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = RuntimePaths::under(
        crate::ids::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .expect("runtime");
    let zellij_pane = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let client = MuxClientId::Zellij(1);
    let tty = dir.path().join("zellij-tty");
    let file = std::fs::File::create(&tty).expect("create tty");
    let now_ms = crate::utils::time::unix_now_ms();
    let future_atime_s = (now_ms / 1_000).saturating_add(60);
    file.set_times(
        std::fs::FileTimes::new().set_accessed(UNIX_EPOCH + Duration::from_secs(future_atime_s)),
    )
    .expect("set future tty atime");
    drop(file);
    let atime_s = std::fs::metadata(&tty)
        .expect("metadata")
        .accessed()
        .expect("accessed")
        .duration_since(UNIX_EPOCH)
        .expect("unix epoch")
        .as_secs();
    assert_eq!(atime_s, future_atime_s);
    TypingRecord::update(&runtime, |record| {
        record.panes.insert(
            zellij_pane.clone(),
            PaneInput {
                tty: Some(tty.clone()),
                atime_s: Some(atime_s.saturating_sub(10)),
                viewers: BTreeSet::from([client.clone()]),
                quiet_until_ms: 0,
                input_ms: None,
            },
        );
    })
    .expect("seed typing record");

    let view = || {
        Ok(crate::mux::ClientView {
            clients: vec![ClientPaneView {
                client_id: client.clone(),
                pane_id: zellij_pane.clone(),
            }],
            ..Default::default()
        })
    };
    let pending_until = atime_s
        .saturating_mul(1_000)
        .saturating_add(CORROBORATION_GRACE_MS);
    let deadline = InputSource::observe_deadline(
        &runtime,
        &zellij_pane,
        Duration::from_secs(30),
        now_ms,
        view,
    )
    .expect("pending observation succeeds");
    assert_eq!(deadline, Some(pending_until));
    assert_eq!(
        TypingRecord::load(&runtime).panes[&zellij_pane].input_ms,
        None
    );

    let short_hold = InputSource::observe_deadline(
        &runtime,
        &zellij_pane,
        Duration::from_millis(500),
        now_ms,
        view,
    )
    .expect("short hold pending observation succeeds");
    assert_eq!(
        short_hold,
        Some(atime_s.saturating_mul(1_000).saturating_add(500))
    );

    let prior_input_ms = atime_s.saturating_mul(1_000).saturating_sub(5_000);
    TypingRecord::update(&runtime, |record| {
        record
            .panes
            .get_mut(&zellij_pane)
            .expect("seeded pane")
            .input_ms = Some(prior_input_ms);
    })
    .expect("seed later recorded input_ms");
    let merged_later = InputSource::observe_deadline(
        &runtime,
        &zellij_pane,
        Duration::from_secs(30),
        now_ms,
        view,
    )
    .expect("pending observation with later recorded deadline succeeds");
    assert_eq!(merged_later, Some(prior_input_ms.saturating_add(30_000)));
    assert_eq!(
        TypingRecord::load(&runtime).panes[&zellij_pane].input_ms,
        Some(prior_input_ms)
    );

    let older_input_ms = atime_s.saturating_mul(1_000).saturating_sub(29_000);
    TypingRecord::update(&runtime, |record| {
        record
            .panes
            .get_mut(&zellij_pane)
            .expect("seeded pane")
            .input_ms = Some(older_input_ms);
    })
    .expect("seed older recorded input_ms");
    let merged_pending = InputSource::observe_deadline(
        &runtime,
        &zellij_pane,
        Duration::from_secs(30),
        now_ms,
        view,
    )
    .expect("pending observation with earlier recorded deadline succeeds");
    assert_eq!(merged_pending, Some(pending_until));
    assert_eq!(
        TypingRecord::load(&runtime).panes[&zellij_pane].input_ms,
        Some(older_input_ms)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn observe_deadline_refuses_and_preserves_typing_json_corrupted_during_view_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = RuntimePaths::under(
        crate::ids::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .expect("runtime");
    let tty = dir.path().join("pane-tty");
    std::fs::write(&tty, b"").expect("create tty");
    let atime_s = std::fs::metadata(&tty)
        .expect("metadata")
        .accessed()
        .expect("accessed")
        .duration_since(UNIX_EPOCH)
        .expect("unix epoch")
        .as_secs();
    TypingRecord::update(&runtime, |record| {
        record.panes.insert(
            pane(),
            PaneInput {
                tty: Some(tty.clone()),
                atime_s: Some(atime_s.saturating_sub(10)),
                viewers: BTreeSet::from([clients()[0].client_id.clone()]),
                quiet_until_ms: 0,
                input_ms: None,
            },
        );
    })
    .expect("seed typing record");

    let err = InputSource::observe_deadline(
        &runtime,
        &pane(),
        Duration::from_secs(30),
        crate::utils::time::unix_now_ms(),
        || {
            std::fs::write(runtime.typing_path(), b"{corrupt").expect("corrupt typing.json");
            Ok(crate::mux::ClientView {
                clients: clients(),
                ..Default::default()
            })
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, TypingDeadlineErr::Record(_)),
        "expected TypingDeadlineErr::Record on mid-read corruption, got {err:?}"
    );
    assert_eq!(
        std::fs::read(runtime.typing_path()).expect("read typing.json"),
        b"{corrupt"
    );
}

#[test]
fn typing_json_with_legacy_auto_approve_fields_still_loads() {
    let raw = serde_json::json!({
        "panes": {
            pane().to_string(): {
                "tty": "/dev/pts/1",
                "atime_s": 20,
                "viewers": [clients()[0].client_id],
                "quiet_until_ms": 28_000,
                "sent_quiet_until_ms": 28_000,
                "input_ms": 20_000,
                "unexcluded_input_ms": 20_000
            }
        }
    });
    let loaded: TypingRecord = serde_json::from_value(raw).expect("legacy typing.json loads");
    assert_eq!(
        loaded.panes.get(&pane()),
        Some(&PaneInput {
            tty: Some(PathBuf::from("/dev/pts/1")),
            atime_s: Some(20),
            viewers: BTreeSet::from([clients()[0].client_id.clone()]),
            quiet_until_ms: 28_000,
            input_ms: Some(20_000),
        })
    );
}
