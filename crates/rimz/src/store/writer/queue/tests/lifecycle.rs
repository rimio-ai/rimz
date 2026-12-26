use super::*;

#[test]
fn delivery_sweep_applies_mixed_effects_in_one_transaction() {
    let q = Queue::new();
    let now = Timestamp::now();
    let retry_at = now + Duration::from_secs(30);
    let after = AfterCondition {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("sess-planner"),
        agent_name: Some("planner".to_owned()),
        launch_id: None,
        address: "@planner".to_owned(),
        met_at: None,
    };
    let when = WhenCondition {
        kind: AgentKind::new_unchecked("codex"),
        agent_id: AgentSessionId::from("sess-coder"),
        agent_name: Some("coder".to_owned()),
        launch_id: None,
        address: "@coder".to_owned(),
        status: AgentStatus::Running,
        dwell_secs: 60,
        met_at: None,
    };
    let after_only = q.record(1).with_after(vec![after.clone()]);
    let combined = q
        .record(2)
        .with_after(vec![after])
        .with_when(vec![when.clone()]);
    let retry_only = q.record(3).with_when(vec![when.clone()]);
    let archived = q.record(4).with_when(vec![when.clone()]);
    let claimed = q.record(5).with_when(vec![when]);
    for record in [&after_only, &combined, &retry_only, &archived, &claimed] {
        q.queue_message(record, "session").unwrap();
    }
    q.claim_message_for_steer(&claimed.message_id, now)
        .unwrap()
        .expect("claimed");

    q.apply_delivery_sweep(
        &[
            sweep(&after_only.message_id, &[0], &[], None, None),
            sweep(&combined.message_id, &[0], &[0], None, None),
            sweep(&retry_only.message_id, &[], &[], Some(retry_at), None),
            sweep(
                &archived.message_id,
                &[],
                &[0],
                Some(retry_at),
                Some("watched agent ended"),
            ),
            sweep(&claimed.message_id, &[], &[0], Some(retry_at), None),
            sweep(&message_id(999), &[0], &[0], Some(retry_at), None),
        ],
        now,
        "session",
    )
    .unwrap();

    let live = q.live();
    let find = |id: &MessageId| live.iter().find(|record| record.message_id == *id).unwrap();
    assert_eq!(find(&after_only.message_id).after[0].met_at, Some(now));
    assert_eq!(find(&combined.message_id).after[0].met_at, Some(now));
    assert_eq!(find(&combined.message_id).when[0].met_at, Some(now));
    assert_eq!(find(&retry_only.message_id).retry_after, Some(retry_at));
    assert_eq!(find(&claimed.message_id).status, MessageStatus::Claimed);
    assert_eq!(find(&claimed.message_id).when[0].met_at, None);
    assert!(
        live.iter()
            .all(|record| record.message_id != archived.message_id)
    );

    let archived = q
        .history()
        .into_iter()
        .find(|record| record.message_id == archived.message_id)
        .expect("archived history");
    assert_eq!(archived.status, MessageStatus::Archived);
    assert_eq!(archived.last_error.as_deref(), Some("watched agent ended"));

    assert_eq!(q.count("message.after_met"), 1);
    assert_eq!(q.count("message.when_met"), 1);
    assert_eq!(q.count("message.archived"), 1);
    assert_eq!(q.reason("message.after_met"), "@planner finished");
    assert_eq!(
        q.reason("message.when_met"),
        "@planner finished; @coder running 1m reached"
    );
}

#[test]
fn edit_message_updates_queued_record_and_appends_event() {
    let q = Queue::new();
    let message = q
        .record(1)
        .with_not_before(Some(Timestamp::now() + Duration::from_secs(60)));
    q.queue_message(&message, "session").unwrap();
    q.defer_message_wake(
        &message.message_id,
        Timestamp::now() + Duration::from_secs(30),
        BlockerUpdate::ClearOwn(|_| false),
    )
    .unwrap();

    let edited = q
        .edit_message(
            &message.message_id,
            MessageEdit {
                text: Some("edited".to_owned()),
                gate: Some(DeliveryGate::Any),
                not_before: Some(None),
                force: Some(true),
                auto_compact: Some(Some(AutoCompact::Percent(70))),
            },
            "session",
        )
        .unwrap();

    let EditOutcome::Edited(edited) = edited else {
        panic!("message should edit");
    };
    assert_eq!(edited.text, "edited");
    assert_eq!(edited.gate, DeliveryGate::Any);
    assert_eq!(edited.not_before, None);
    assert_eq!(edited.retry_after, None);
    assert!(edited.force);
    assert_eq!(edited.auto_compact, Some(AutoCompact::Percent(70)));

    let live = q.live();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0], *edited);
    assert_eq!(
        q.reason("message.edited"),
        "text, gate, schedule, force, smart_compact"
    );
}

#[test]
fn scheduling_a_held_replay_clears_only_its_old_typing_hold() {
    let now = Timestamp::now();
    let observed =
        [None, Some(None), Some(Some(now + Duration::from_secs(60)))].map(|not_before| {
            let q = Queue::new();
            let held = q.queue_with(1, |message| {
                message.typing_hold = Some(
                    serde_json::from_value(serde_json::json!({
                        "until": now + Duration::from_secs(30),
                        "replay": "steer",
                    }))
                    .unwrap(),
                );
            });
            q.edit_message(
                &held.message_id,
                MessageEdit {
                    not_before,
                    ..MessageEdit::default()
                },
                "session",
            )
            .unwrap();
            let updated = q.by_id(&held.message_id);
            assert_eq!(updated.not_before, not_before.flatten());
            updated.typing_hold.is_some()
        });
    assert_eq!(observed, [true, true, false]);
}

#[test]
fn edit_message_refuses_claimed_terminal_and_missing_records() {
    let q = Queue::new();
    let edit = || MessageEdit {
        text: Some("edited".to_owned()),
        ..MessageEdit::default()
    };
    let claimed = q.queue(1);
    q.claim_message_for_delivery(&claimed.message_id, Timestamp::now())
        .unwrap()
        .expect("claimed");

    assert_eq!(
        q.edit_message(&claimed.message_id, edit(), "session")
            .unwrap(),
        EditOutcome::NotOpen(MessageStatus::Claimed)
    );

    let terminal = q.queue(2);
    q.settle(&terminal.message_id, MessageStatus::Delivered, None);

    assert_eq!(
        q.edit_message(&terminal.message_id, edit(), "session")
            .unwrap(),
        EditOutcome::NotOpen(MessageStatus::Delivered)
    );
    assert_eq!(
        q.edit_message(&message_id(99), edit(), "session").unwrap(),
        EditOutcome::NotFound
    );
}

#[test]
fn edit_message_reports_status_for_history_beyond_recent_window() {
    let q = Queue::new();
    let now = Timestamp::now();
    let mut oldest = q.record(1);
    oldest.status = MessageStatus::Delivered;
    oldest.updated_at = now - Duration::from_secs(30 * 86_400);
    let mut history = vec![oldest.clone()];
    for index in 2..=505 {
        let mut record = q.record(index);
        record.status = MessageStatus::Canceled;
        record.updated_at = now;
        history.push(record);
    }
    message::append_history_many(&q.paths().message_history_dir, &history).unwrap();
    assert!(
        !q.history()
            .iter()
            .any(|record| record.message_id == oldest.message_id),
        "oldest record must sit past the recent history cap"
    );

    let edit = || MessageEdit {
        text: Some("edited".to_owned()),
        ..MessageEdit::default()
    };
    assert_eq!(
        q.edit_message(&oldest.message_id, edit(), "session")
            .unwrap(),
        EditOutcome::NotOpen(MessageStatus::Delivered)
    );
    assert_eq!(
        q.edit_message(&message_id(999), edit(), "session").unwrap(),
        EditOutcome::NotFound
    );
}

#[test]
fn orphan_gc_keeps_provisional_message_when_registered_card_name_is_live() {
    let q = Queue::new();
    let mut provisional = agent();
    provisional.agent_id = AgentSessionId::from("launch_a");
    provisional.name = Some("lucid-atlas".to_owned());
    let message = MessageRecord::new(
        q.workspace_id.clone(),
        &provisional,
        "next".to_owned(),
        DeliveryGate::Done,
    );
    q.queue_message(&message, "session").unwrap();

    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("real-session")),
        LifecycleSignal::Registered,
    );
    observation.agent_name = Some("lucid-atlas".to_owned());
    q.append_event(&EventEnvelope::agent_lifecycle(
        q.workspace_id.clone(),
        "session",
        "claude",
        "SessionStart",
        &observation,
    ))
    .unwrap();

    assert_eq!(q.archive_orphan_messages("session").unwrap(), 0);
    let messages = q.live();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].status, MessageStatus::Queued);
}

#[test]
fn archive_orphan_messages_reads_live_agents_under_the_workspace_lock() {
    let q = Queue::new();
    let lock = crate::store::lock::WorkspaceLock::acquire(&q.paths().workspace_lock).unwrap();
    let store = q.store.clone();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        entered_tx.send(()).unwrap();
        store.archive_orphan_messages("session").unwrap()
    });
    entered_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(50));

    let live = agent();
    let observation =
        AgentLifecycleObservation::new(Some(live.agent_id.clone()), LifecycleSignal::Registered);
    let event = EventEnvelope::agent_lifecycle(
        q.workspace_id.clone(),
        "session",
        live.kind.as_str(),
        "SessionStart",
        &observation,
    );
    event_log::append_batch(&q.paths().events_log, &[event]).unwrap();
    let queued = q.record(1);
    message::write_queue(&q.paths().messages_dir, std::slice::from_ref(&queued)).unwrap();
    drop(lock);

    let archived = worker.join().unwrap();
    assert_eq!(
        archived,
        0,
        "live={:?}, history={:?}",
        q.live(),
        q.history()
    );
    assert_eq!(q.live(), vec![queued]);
    assert!(q.history().is_empty());
}

#[test]
fn archive_selects_only_matching_open_messages() {
    type Setup = fn(&Queue) -> Vec<MessageRecord>;
    type Archive = fn(&Queue, &[MessageRecord]) -> usize;

    let cases: [(&str, Setup, Archive, &str, usize); 3] = [
        (
            "orphan receiver",
            |q| vec![q.queue(1)],
            |q, _| q.archive_orphan_messages("session").unwrap(),
            "receiver ended",
            0,
        ),
        (
            "by card",
            |q| {
                let target = q.queue(1);
                let mut other = q.record(2);
                other.agent_id = AgentSessionId::from("sess-2");
                q.queue_message(&other, "session").unwrap();
                vec![target, other]
            },
            |q, records| {
                let target = &records[0];
                q.archive_messages_for_card(
                    AgentCardRef::new(&target.kind, &target.agent_id, target.agent_name.as_deref()),
                    None,
                    "receiver ended",
                    "session",
                )
                .unwrap()
            },
            "receiver ended",
            1,
        ),
        (
            "by channel",
            |q| {
                let docs = q
                    .record(1)
                    .with_channel(Some(crate::ids::LaneName::dashed("docs")));
                let ops = q
                    .record(2)
                    .with_channel(Some(crate::ids::LaneName::dashed("ops")));
                for record in [&docs, &ops] {
                    q.queue_message(record, "session").unwrap();
                }
                vec![docs, ops]
            },
            |q, _| {
                q.archive_channel_messages(
                    &crate::ids::LaneName::dashed("docs"),
                    "worktree removed",
                    "session",
                )
                .unwrap()
            },
            "worktree removed",
            1,
        ),
    ];

    for (case, setup, archive, reason, survivors) in cases {
        let q = Queue::new();
        let records = setup(&q);

        assert_eq!(archive(&q, &records), 1, "{case}");

        let live = q.live();
        assert_eq!(live.len(), survivors, "{case}");
        assert!(
            live.iter()
                .all(|record| record.status == MessageStatus::Queued),
            "{case}"
        );
        assert_eq!(q.count("message.archived"), 1, "{case}");
        assert_eq!(q.reason("message.archived"), reason, "{case}");
    }
}

#[test]
fn archive_messages_for_card_preserves_records_newer_than_the_observed_end() {
    let q = Queue::new();
    let ended_at = Timestamp::UNIX_EPOCH + Duration::from_secs(60);
    let before = q.queue_with(1, |record| {
        record.enqueued_at = ended_at - Duration::from_nanos(1);
    });
    q.queue_with(2, |record| record.enqueued_at = ended_at);
    let after = q.queue_with(3, |record| {
        record.enqueued_at = ended_at + Duration::from_nanos(1);
    });

    assert_eq!(
        q.archive_messages_for_card(
            AgentCardRef::new(&before.kind, &before.agent_id, before.agent_name.as_deref()),
            Some(ended_at),
            "receiver ended",
            "session"
        )
        .unwrap(),
        2
    );
    assert_eq!(q.live(), vec![after]);
    assert_eq!(q.count("message.archived"), 2);
}

#[test]
fn archive_messages_watching_card_expires_only_unmet_conditions() {
    let q = Queue::new();
    let ended_at = Timestamp::UNIX_EPOCH + Duration::from_secs(60);
    let watched = AgentState::stub("claude", "sess-planner", AgentStatus::Running);
    let condition = WhenCondition {
        kind: watched.kind.clone(),
        agent_id: watched.agent_id.clone(),
        agent_name: Some("planner".to_owned()),
        launch_id: None,
        address: "@planner".to_owned(),
        status: AgentStatus::Running,
        dwell_secs: 7_200,
        met_at: None,
    };
    let mut unmet = q.record(1).with_when(vec![condition.clone()]);
    unmet.enqueued_at = ended_at;
    let mut newer = q.record(3).with_when(vec![condition.clone()]);
    newer.enqueued_at = ended_at + Duration::from_nanos(1);
    let mut met_condition = condition;
    met_condition.met_at = Some(Timestamp::now());
    let met = q.record(2).with_when(vec![met_condition]);
    for record in [&unmet, &met, &newer] {
        q.queue_message(record, "session").unwrap();
    }

    let archived = q
        .archive_messages_watching_card(
            AgentCardRef::new(&watched.kind, &watched.agent_id, Some("planner")),
            Some(ended_at),
            "session",
        )
        .unwrap();

    assert_eq!(archived, 1);
    let pending = q.live();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].message_id, met.message_id);
    assert_eq!(pending[1], newer);
    let archived = q
        .history()
        .into_iter()
        .find(|message| message.message_id == unmet.message_id)
        .unwrap();
    assert_eq!(
        archived.last_error.as_deref(),
        Some("watched agent @planner ended before 'running 2h' was met")
    );
    assert_eq!(
        q.archive_messages_watching_card(
            AgentCardRef::new(&watched.kind, &watched.agent_id, Some("planner")),
            None,
            "session"
        )
        .unwrap(),
        1
    );
    assert_eq!(q.live(), vec![met.clone()]);

    let both = q.queue_with(4, |record| {
        record.when = vec![WhenCondition {
            kind: watched.kind.clone(),
            agent_id: watched.agent_id.clone(),
            agent_name: Some("planner".to_owned()),
            launch_id: None,
            address: "@planner".to_owned(),
            status: AgentStatus::Running,
            dwell_secs: 7_200,
            met_at: None,
        }];
        record.after = vec![AfterCondition {
            kind: watched.kind.clone(),
            agent_id: watched.agent_id.clone(),
            agent_name: Some("planner".to_owned()),
            launch_id: None,
            address: "@planner".to_owned(),
            met_at: None,
        }];
    });
    assert_eq!(
        q.archive_messages_watching_card(
            AgentCardRef::new(&watched.kind, &watched.agent_id, Some("planner")),
            None,
            "session"
        )
        .unwrap(),
        1
    );
    assert_eq!(q.live(), vec![met]);
    let both_archived = q
        .history()
        .into_iter()
        .find(|message| message.message_id == both.message_id)
        .expect("both-unmet archived");
    assert_eq!(
        both_archived.last_error.as_deref(),
        Some("watched agent @planner ended before 'running 2h' was met")
    );
    assert_eq!(
        q.reason("message.archived"),
        "watched agent @planner ended before 'running 2h' was met"
    );
}

#[test]
fn archive_orphan_messages_expires_gone_watched_conditions_and_forces_publish() {
    let register_receiver = |q: &Queue| {
        q.append_event(&EventEnvelope::agent_lifecycle(
            q.workspace_id.clone(),
            "session",
            "claude",
            "SessionStart",
            &AgentLifecycleObservation::new(
                Some(AgentSessionId::from("sess-1")),
                LifecycleSignal::Registered,
            ),
        ))
        .unwrap();
    };
    let when_cond = |met_at| WhenCondition {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("sess-planner"),
        agent_name: Some("planner".to_owned()),
        launch_id: None,
        address: "@planner".to_owned(),
        status: AgentStatus::Running,
        dwell_secs: 7_200,
        met_at,
    };
    let after_cond = || AfterCondition {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("sess-planner"),
        agent_name: Some("planner".to_owned()),
        launch_id: None,
        address: "@planner".to_owned(),
        met_at: None,
    };
    let cases = [
        (
            "unmet when",
            Some(when_cond(None)),
            None,
            "watched agent @planner ended before 'running 2h' was met",
        ),
        (
            "unmet after",
            None,
            Some(after_cond()),
            "watched agent @planner ended before it finished its queued work",
        ),
        (
            "both unmet prefers when",
            Some(when_cond(None)),
            Some(after_cond()),
            "watched agent @planner ended before 'running 2h' was met",
        ),
        (
            "met when falls through to unmet after",
            Some(when_cond(Some(Timestamp::now()))),
            Some(after_cond()),
            "watched agent @planner ended before it finished its queued work",
        ),
    ];

    for (case, when, after, expected_reason) in cases {
        let q = Queue::new();
        register_receiver(&q);
        let record = q.queue_with(1, |record| {
            record.when = when.into_iter().collect();
            record.after = after.into_iter().collect();
        });
        let latest = q.paths().latest_snapshot().expect("latest snapshot path");
        std::fs::remove_file(&latest).unwrap();
        let stamp = q
            .paths()
            .checkpoint_publish_stamp()
            .expect("publish stamp path");
        std::fs::File::options()
            .write(true)
            .open(&stamp)
            .expect("publish stamp exists")
            .set_modified(std::time::SystemTime::now())
            .expect("pin publish stamp fresh");

        assert_eq!(q.archive_orphan_messages("session").unwrap(), 1, "{case}");
        assert!(q.live().is_empty(), "{case}");
        let archived = q
            .history()
            .into_iter()
            .find(|message| message.message_id == record.message_id)
            .expect("archived history");
        assert_eq!(archived.status, MessageStatus::Archived, "{case}");
        assert_eq!(
            archived.last_error.as_deref(),
            Some(expected_reason),
            "{case}"
        );
        assert_eq!(q.reason("message.archived"), expected_reason, "{case}");

        let log_len = std::fs::metadata(&q.paths().events_log).unwrap().len();
        let fresh = crate::store::snapshot::read_fresh_latest(q.paths())
            .unwrap_or_else(|| panic!("{case}: orphan archive must force a publish"));
        assert_eq!(
            fresh.reflects_log.map(|extent| extent.offset),
            Some(log_len),
            "{case}"
        );
    }

    let q = Queue::new();
    register_receiver(&q);
    q.queue(1);
    let latest = q.paths().latest_snapshot().expect("latest snapshot path");
    std::fs::remove_file(&latest).unwrap();
    assert_eq!(q.archive_orphan_messages("session").unwrap(), 0);
    assert!(
        !latest.exists(),
        "no-op orphan archive must not force a publish"
    );
}

#[test]
fn archive_failed_resume_requires_pending_follow_up_and_archives_cards_sent_records() {
    let q = Queue::new();
    let follow_up = q.queue(1);
    let sibling = q.queue(2);
    q.settle(&follow_up.message_id, MessageStatus::Delivered, None);
    assert_eq!(
        q.archive_failed_resume(
            follow_up.card_ref(),
            "claude",
            &follow_up.message_id,
            "exited with status 1",
            "session",
        )
        .unwrap(),
        0
    );
    assert_eq!(q.live(), vec![sibling]);
    assert_eq!(q.count("message.archived"), 0);

    let q = Queue::new();
    let follow_up = q.queue(1);
    let claimed = q.queue(2);
    q.claim_message_for_steer(&claimed.message_id, Timestamp::now())
        .unwrap()
        .unwrap();
    let sent = q.sent(3);
    let other = q.queue_with(4, |record| {
        record.agent_id = AgentSessionId::from("sess-2");
    });

    let archived = q
        .archive_failed_resume(
            follow_up.card_ref(),
            "claude",
            &follow_up.message_id,
            "exited with status 1",
            "session",
        )
        .unwrap();

    assert_eq!(archived, 3);
    assert_eq!(q.live(), vec![other]);
    let history = q.history();
    assert_eq!(history.len(), 3, "{history:?}");
    for expected in [&follow_up, &claimed, &sent] {
        let entry = history
            .iter()
            .find(|record| record.message_id == expected.message_id)
            .unwrap_or_else(|| panic!("missing archived record {}", expected.message_id));
        assert_eq!(entry.status, MessageStatus::Archived);
        assert_eq!(
            entry.last_error.as_deref(),
            Some(
                expected
                    .failed_resume_reason("claude", "exited with status 1")
                    .as_str()
            )
        );
    }
    assert_eq!(q.count("message.archived"), 3);
}

#[test]
fn single_terminal_transitions_share_exact_history_and_event_contract() {
    for (index, status, method) in [
        (1, MessageStatus::Delivered, "message.delivered"),
        (2, MessageStatus::TimedOut, "message.timed_out"),
        (3, MessageStatus::Errored, "message.errored"),
        (4, MessageStatus::Abandoned, "message.abandoned"),
        (5, MessageStatus::Archived, "message.archived"),
        (6, MessageStatus::Canceled, "message.canceled"),
        (7, MessageStatus::Expired, "message.expired"),
    ] {
        assert!(status.is_terminal());
        let q = Queue::new();
        let mut queued = q.record(index);
        queued.text = format!("terminal {index}");
        q.queue_message(&queued, "session").unwrap();
        let before = Timestamp::now();

        let terminal = q
            .settle(&queued.message_id, status, Some("terminal reason"))
            .expect("accepted terminal transition");

        assert!(q.live().is_empty());
        assert_eq!(q.history(), vec![terminal.clone()]);
        assert_eq!(terminal.status, status);
        assert_eq!(terminal.text, format!("terminal {index}"));
        assert!(terminal.updated_at >= before);
        assert_eq!(
            terminal.delivered_at,
            (status == MessageStatus::Delivered).then_some(terminal.updated_at)
        );
        assert_eq!(
            terminal.last_error.as_deref(),
            matches!(status, MessageStatus::Archived | MessageStatus::Expired)
                .then_some("terminal reason")
        );
        let event = q.events().pop().expect("terminal event");
        assert_eq!(event.method, method);
        assert_eq!(event.params_value()["status"], status.as_str());
        assert_eq!(q.reason(method), "terminal reason");
    }
}

#[test]
fn give_up_after_cancel_keeps_one_terminal_record_and_event() {
    let q = Queue::new();
    let queued = q.queue(1);
    let held = q
        .claim_message_for_delivery(&queued.message_id, Timestamp::from_second(1_000).unwrap())
        .unwrap()
        .unwrap();
    assert!(
        q.cancel_message(&held.message_id, "session", "canceled")
            .unwrap()
    );
    let history = q.history();
    let send_error = q
        .record_send_error(&held, "pane vanished", "session")
        .unwrap();
    let result = q
        .record_message_delivery_failures(
            std::slice::from_ref(&held),
            DeliveryFailureDisposition::Terminal,
            "late failure",
            false,
            "session",
        )
        .unwrap();
    assert!(!result.head_sent);
    assert!(q.live().is_empty());
    assert_eq!(q.history(), history);
    assert_eq!(send_error, None);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].status, MessageStatus::Canceled);
    assert_eq!(q.methods(), ["message.queued", "message.canceled"]);
}

#[test]
fn cancel_message_closes_open_statuses_and_preserves_terminal_history() {
    for status in [MessageStatus::Queued, MessageStatus::Claimed] {
        let q = Queue::new();
        let queued = q.queue(1);
        if status == MessageStatus::Claimed {
            q.claim_message_for_delivery(&queued.message_id, Timestamp::now())
                .unwrap()
                .unwrap();
        }
        assert!(
            q.cancel_message(&queued.message_id, "session", "user canceled")
                .unwrap(),
            "{status:?} must cancel"
        );
        let history = q.history();
        let methods = q.methods();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].status, MessageStatus::Canceled);
        assert_eq!(q.reason("message.canceled"), "user canceled");
        assert!(
            !q.cancel_message(&queued.message_id, "session", "again")
                .unwrap()
        );
        q.queue_message_once(&queued, "session").unwrap();
        assert!(q.live().is_empty());
        assert_eq!(q.history(), history);
        assert_eq!(q.methods(), methods);
    }
    let q = Queue::new();
    let sent = q.sent(1);
    let methods = q.methods();
    assert!(
        !q.cancel_message(&sent.message_id, "session", "already sent")
            .unwrap()
    );
    assert_eq!(q.live(), vec![sent.clone()]);
    assert!(q.history().is_empty());
    assert_eq!(q.methods(), methods);

    q.settle(&sent.message_id, MessageStatus::Delivered, None)
        .unwrap();
    let history = q.history();
    let methods = q.methods();
    assert!(
        !q.cancel_message(&sent.message_id, "session", "too late")
            .unwrap()
    );
    q.queue_message_once(&sent, "session").unwrap();
    assert!(q.live().is_empty());
    assert_eq!(q.history(), history);
    assert_eq!(q.methods(), methods);
}
