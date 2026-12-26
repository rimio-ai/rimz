use super::*;

fn user_message(text: &str) -> String {
    text.to_owned()
}

const BLOCKER: &str = "stuck: no live pane";

#[test]
fn resume_enqueue_decides_one_registration_deadline_under_the_lock() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Case {
        Fresh,
        Waiting,
        ShorterLimit,
        Expired,
        Cancelled,
        EndedAgain,
        EndTie,
        Legacy,
        MixedDeadlines,
        DifferentCard,
        NamedCard,
        DifferentKind,
        Live,
        DeadlineTie,
        Absent,
        Claimed,
        Sent,
    }

    use Case::*;
    use ResumeAttempt::{Joined, Started};
    for (case, attempt, deadline_offset) in [
        (Fresh, Some(Started), 120),
        (Waiting, Some(Joined), 30),
        (ShorterLimit, Some(Joined), 30),
        (Expired, Some(Started), 120),
        (Cancelled, Some(Started), 120),
        (EndedAgain, Some(Started), 120),
        (EndTie, Some(Joined), 30),
        (Legacy, Some(Started), 120),
        (MixedDeadlines, Some(Joined), 30),
        (DifferentCard, Some(Started), 120),
        (NamedCard, Some(Joined), 30),
        (DifferentKind, Some(Started), 120),
        (Live, None, 120),
        (DeadlineTie, Some(Started), 120),
        (Absent, Some(Joined), 30),
        (Claimed, Some(Started), 120),
        (Sent, Some(Started), 120),
    ] {
        let q = Queue::new();
        let receiver = agent();
        let now = Timestamp::now();
        let enqueued_at = now - Duration::from_secs(60);
        let ended_at = (!matches!(case, Absent | Live)).then_some(
            enqueued_at
                + jiff::SignedDuration::from_secs(match case {
                    EndedAgain => 1,
                    EndTie => 0,
                    _ => -1,
                }),
        );
        q.append_event(&EventEnvelope::agent_lifecycle(
            q.workspace_id.clone(),
            "session",
            receiver.kind.as_str(),
            "test",
            &AgentLifecycleObservation::new(Some("parent".into()), LifecycleSignal::Registered),
        ))
        .unwrap();
        for (signal, timestamp) in [
            (case != Absent).then_some((
                LifecycleSignal::Registered,
                enqueued_at - Duration::from_secs(2),
            )),
            ended_at.map(|timestamp| (LifecycleSignal::Ended, timestamp)),
        ]
        .into_iter()
        .flatten()
        {
            let mut observation =
                AgentLifecycleObservation::new(Some(receiver.agent_id.clone()), signal);
            observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
            observation.launch.parent_agent_id = Some("parent".into());
            observation.launch.parent_agent_kind = Some(receiver.kind.clone());
            observation.launch.launch_depth = Some(1);
            let mut event = EventEnvelope::agent_lifecycle(
                q.workspace_id.clone(),
                "session",
                receiver.kind.as_str(),
                "test",
                &observation,
            );
            event.timestamp = timestamp;
            q.append_event(&event).unwrap();
        }
        let snapshot = q.snapshot().unwrap();
        let observed = snapshot
            .agents
            .iter()
            .find(|observed| receiver.card_ref().matches(observed.card_ref()));
        assert_eq!(
            observed.map(|observed| observed.ended_at),
            (case != Absent).then_some(ended_at),
            "{case:?}: fixture must retain the child's lifecycle row: {:?}",
            snapshot.agents
        );
        if case != Fresh {
            let mut earlier = q.record(1);
            earlier.enqueued_at = enqueued_at;
            earlier.register_by = match case {
                Expired => Some(now - Duration::from_secs(1)),
                DeadlineTie => Some(now),
                Legacy => None,
                _ => Some(now + Duration::from_secs(30)),
            };
            match case {
                DifferentCard => {
                    earlier.agent_id = "other".into();
                    earlier.agent_name = Some("other".into());
                }
                NamedCard => {
                    earlier.agent_id = "launch_child".into();
                    earlier.agent_name = Some("otter".into());
                }
                DifferentKind => earlier.kind = AgentKind::new_unchecked("codex"),
                Claimed => earlier.status = MessageStatus::Claimed,
                Sent => earlier.status = MessageStatus::Sent,
                _ => {}
            }
            if case == MixedDeadlines {
                let mut later = earlier.clone();
                later.message_id = message_id(2);
                later.register_by = Some(now + Duration::from_secs(60));
                q.queue_message(&later, "session").unwrap();
            }
            q.queue_message(&earlier, "session").unwrap();
            if case == Cancelled {
                q.cancel_message(&earlier.message_id, "session", "canceled during preflight")
                    .unwrap();
            }
        }
        let mut message = q.record(3);
        message.enqueued_at = now;
        message.register_by =
            Some(now + Duration::from_secs(if case == ShorterLimit { 5 } else { 120 }));
        if case == NamedCard {
            message.agent_name = Some("otter".into());
        }
        let mut expected_live = q.live();
        let queued_before = q.count("message.queued");
        let expected = attempt.map(|attempt| {
            let mut stored = message.clone();
            stored.register_by = Some(now + Duration::from_secs(deadline_offset));
            expected_live.push(stored.clone());
            (stored, attempt)
        });
        assert_eq!(
            q.queue_resuming_message_with(&message, "session", || {
                assert!(
                    crate::disk::lock::WorkspaceLock::try_acquire(&q.paths().workspace_lock)
                        .unwrap()
                        .is_none(),
                    "read the clock only after taking the workspace lock"
                );
                now
            })
            .unwrap(),
            expected,
            "{case:?}"
        );
        assert_eq!(q.live(), expected_live, "{case:?}");
        assert_eq!(
            q.count("message.queued"),
            queued_before + usize::from(attempt.is_some()),
            "{case:?}"
        );
    }
}

fn is_blocker(recorded: &str) -> bool {
    recorded == BLOCKER
}

#[test]
fn defer_message_wake_sets_retry_after_only_for_queued_messages() {
    let q = Queue::new();
    let queued = q.queue(1);
    let until = Timestamp::now() + Duration::from_secs(30);

    let events_before = std::fs::read(&q.inner.paths.events_log).unwrap();
    q.defer_message_wake(&queued.message_id, until, BlockerUpdate::Set(BLOCKER))
        .unwrap();

    assert_eq!(
        q.list_pending_messages().unwrap()[0].retry_after,
        Some(until)
    );
    assert_eq!(q.live()[0].last_error.as_deref(), Some(BLOCKER));
    q.defer_message_wake(
        &queued.message_id,
        until,
        BlockerUpdate::ClearOwn(|_| false),
    )
    .unwrap();
    let deferred = &q.live()[0];
    assert_eq!(deferred.last_error.as_deref(), Some(BLOCKER));
    assert_eq!(deferred.status, MessageStatus::Queued);
    assert_eq!(deferred.attempts, 0);
    assert_eq!(deferred.pane_id, queued.pane_id);
    assert_eq!(
        std::fs::read(&q.inner.paths.events_log).unwrap(),
        events_before
    );

    q.defer_message_wake(
        &queued.message_id,
        until,
        BlockerUpdate::ClearOwn(is_blocker),
    )
    .unwrap();
    let cleared = &q.live()[0];
    assert_eq!(cleared.last_error, None);
    assert_eq!(cleared.retry_after, Some(until));
    assert_eq!(cleared.status, MessageStatus::Queued);

    let claimed = q
        .claim_message_for_delivery(&queued.message_id, Timestamp::now())
        .unwrap()
        .expect("claimed");
    assert_eq!(claimed.retry_after, None);
    assert_eq!(claimed.last_error, None);
    let sent = q
        .record_sent_message(&claimed, "session")
        .unwrap()
        .expect("sent");
    q.defer_message_wake(
        &sent.message_id,
        until + Duration::from_secs(30),
        BlockerUpdate::Set(BLOCKER),
    )
    .unwrap();

    let messages = q.live();
    assert_eq!(messages[0].status, MessageStatus::Sent);
    assert_eq!(messages[0].retry_after, None);
    assert_eq!(messages[0].last_error, None);

    q.defer_message_wake(&message_id(999), until, BlockerUpdate::ClearOwn(|_| false))
        .unwrap();
}

#[test]
fn defer_message_wake_keeps_a_diagnostic_it_did_not_write() {
    let q = Queue::new();
    let queued = q.queue(1);
    let claimed = q
        .claim_message_for_delivery(&queued.message_id, Timestamp::now())
        .unwrap()
        .expect("claimed");
    q.record_message_delivery_failure(&claimed, "write failed", "session")
        .unwrap();
    assert_eq!(q.live()[0].status, MessageStatus::Queued);
    assert_eq!(q.live()[0].last_error.as_deref(), Some("write failed"));

    q.defer_message_wake(
        &queued.message_id,
        Timestamp::now() + Duration::from_secs(30),
        BlockerUpdate::ClearOwn(is_blocker),
    )
    .unwrap();

    assert_eq!(q.live()[0].last_error.as_deref(), Some("write failed"));
}

#[test]
fn no_op_queue_transaction_changes_no_durable_surface() {
    let q = Queue::new();
    q.queue(1);
    let queue_path = q.inner.paths.messages_dir.join("messages.jsonl");
    let queue_before = std::fs::read(&queue_path).unwrap();
    let events_before = std::fs::read(&q.inner.paths.events_log).unwrap();
    let _ = std::fs::remove_file(q.inner.paths.latest_snapshot().unwrap());

    let report = q
        .reconcile_stale_messages("session", Timestamp::now(), 3)
        .unwrap();

    assert_eq!(report, ReconcileReport::default());
    assert_eq!(std::fs::read(queue_path).unwrap(), queue_before);
    assert!(q.history().is_empty());
    assert_eq!(
        std::fs::read(&q.inner.paths.events_log).unwrap(),
        events_before
    );
    assert!(!q.inner.paths.latest_snapshot().unwrap().exists());
}

#[test]
fn sent_batch_persists_identity_and_events_in_source_order() {
    let q = Queue::new();
    let first = q.queue(1);
    let second = q.queue(2);
    let pane_id = PaneId::from_parts(MuxName::Tmux, "%7");
    let claimed = q
        .claim_delivery_batch(&first.message_id, AgentStatus::Idle, Timestamp::now())
        .unwrap()
        .expect("batch claimed")
        .into_iter()
        .map(|message| message.with_pane_id(pane_id.clone()))
        .collect::<Vec<_>>();

    let sent = q.record_sent_batch(&claimed, "session").unwrap();

    assert_eq!(sent.len(), 2);
    assert!(
        sent.iter()
            .all(|message| message.status == MessageStatus::Sent)
    );
    assert!(
        sent.iter()
            .all(|message| message.pane_id.as_ref() == Some(&pane_id))
    );
    assert!(
        sent.iter()
            .all(|message| message.batch_id.as_ref() == Some(&first.message_id))
    );
    assert!(sent.iter().all(|message| message.last_sent_at.is_some()));
    assert!(
        q.live()
            .iter()
            .all(|message| message.batch_id.as_ref() == Some(&first.message_id))
    );
    let sent_event_ids = q
        .events()
        .into_iter()
        .filter(|event| event.method == "message.sent")
        .map(|event| {
            event.params_value()["message_id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        sent_event_ids,
        vec![first.message_id.to_string(), second.message_id.to_string()]
    );
}

#[test]
fn record_sent_then_turn_start_confirms_delivery() {
    let q = Queue::new();

    let sent = q.sent(1);
    assert_eq!(sent.sent_epoch, None);
    let stamped = q
        .record(2)
        .with_pane_id(PaneId::from_parts(MuxName::Tmux, "%1"));
    q.queue_message(&stamped, "session").unwrap();
    let mut written = stamped.clone();
    written.sent_epoch = Some(2);
    let stamped = q.record_sent_message(&written, "session").unwrap().unwrap();
    assert_eq!(
        stamped.sent_epoch,
        Some(2),
        "the Sent write keeps the checked row's epoch"
    );
    q.settle(&stamped.message_id, MessageStatus::Canceled, None);
    assert_eq!(sent.status, MessageStatus::Sent);
    assert_eq!(sent.pane_id.as_ref().map(PaneId::as_str), Some("tmux:%1"));
    assert!(q.list_pending_messages().unwrap().is_empty());

    let delivered = q
        .confirm_delivered_for_card(
            &sent.kind,
            &sent.agent_id,
            None,
            DeliveryAck::TurnStarted {
                prompt: Some(&user_message("next")),
            },
            "session",
        )
        .unwrap()
        .into_iter()
        .next()
        .expect("delivered");
    assert_eq!(delivered.status, MessageStatus::Delivered);
    assert!(delivered.delivered_at.is_some());
    assert!(q.live().is_empty());
    assert_eq!(q.count("message.delivered"), 1);
}

#[test]
fn messages_and_history_read_as_one_view_across_an_ack() {
    let q = Queue::new();
    let sent = q.sent(1);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        q.confirm_delivered_for_card_with(
            AgentCardRef::new(&sent.kind, &sent.agent_id, None),
            DeliveryAck::TurnStarted {
                prompt: Some(&user_message("next")),
            },
            None,
            0,
            "session",
            |_, _| {
                let store: &Store = &q;
                scope.spawn(move || tx.send(store.list_messages_and_history().unwrap()));
                assert!(
                    rx.recv_timeout(Duration::from_millis(200)).is_err(),
                    "the read returned while the ack held the workspace lock"
                );
            },
        )
        .unwrap();
    });
    let (live, history) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(live.is_empty(), "{live:#?}");
    assert!(
        history
            .iter()
            .any(|record| record.message_id == sent.message_id
                && record.status == MessageStatus::Delivered),
        "{history:#?}"
    );
}

#[test]
fn idle_compact_command_delivers_at_boundary_and_stamps_the_rollup() {
    let q = Queue::new();
    let observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::Registered,
    );
    q.append_event(&EventEnvelope::agent_lifecycle(
        q.workspace_id.clone(),
        "session",
        "claude",
        "SessionStart",
        &observation,
    ))
    .unwrap();
    let command = q.queue_with(1, |message| {
        message.text = "/compact".to_owned();
        message.body = MessageBody::Command;
        message.compacted_context_tokens = Some(80_000);
    });
    let claimed = q
        .claim_message_for_delivery(&command.message_id, Timestamp::now())
        .unwrap()
        .expect("idle boundary claims command");
    let sent = q
        .record_sent_message(&claimed, "session")
        .unwrap()
        .expect("command sent");
    let delivered = q
        .confirm_delivered_for_card(
            &sent.kind,
            &sent.agent_id,
            sent.agent_name.as_deref(),
            DeliveryAck::Compaction,
            "session",
        )
        .unwrap();
    assert_eq!(delivered.len(), 1);

    let agents = crate::store::snapshot::catch_up_rollup(&q.inner.paths)
        .unwrap()
        .agents
        .to_vec();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].last_compact_command_tokens, Some(80_000));
    assert!(agents[0].compacted_awaiting_prompt.is_some());
}

#[test]
fn compact_delivery_ack_after_a_prompt_does_not_rearm_the_rollup() {
    let q = Queue::new();
    let append_lifecycle = |signal| {
        let observation = AgentLifecycleObservation::new(Some("sess-1".into()), signal);
        q.append_event(&EventEnvelope::agent_lifecycle(
            q.workspace_id.clone(),
            "session",
            "claude",
            "hook",
            &observation,
        ))
        .unwrap();
    };
    append_lifecycle(LifecycleSignal::Registered);
    let sent = q.sent_with(1, |message| {
        message.text = "/compact".to_owned();
        message.body = MessageBody::Command;
    });
    let agents = crate::store::snapshot::catch_up_rollup(&q.inner.paths)
        .unwrap()
        .agents
        .to_vec();
    assert!(agents[0].compacted_awaiting_prompt.is_some());
    assert_eq!(agents[0].last_compact_command_tokens, None);

    append_lifecycle(LifecycleSignal::Compacting);
    append_lifecycle(LifecycleSignal::CompactionEnded {
        auto: Some(false),
        failed: false,
        echo: false,
    });
    append_lifecycle(LifecycleSignal::TurnStarted { turn_id: None });
    assert!(
        q.confirm_delivered_for_card(
            &sent.kind,
            &sent.agent_id,
            sent.agent_name.as_deref(),
            DeliveryAck::TurnStarted { prompt: None },
            "session",
        )
        .unwrap()
        .is_empty()
    );
    let delivered = q
        .confirm_delivered_for_card(
            &sent.kind,
            &sent.agent_id,
            sent.agent_name.as_deref(),
            DeliveryAck::Compaction,
            "session",
        )
        .unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].status, MessageStatus::Delivered);
    let agents = crate::store::snapshot::catch_up_rollup(&q.inner.paths)
        .unwrap()
        .agents
        .to_vec();
    assert_eq!(agents[0].compacted_awaiting_prompt, None);
    assert_eq!(q.count("message.delivered"), 1);
}

#[test]
fn confirm_delivered_for_card_selects_oldest_matching_batch() {
    struct Case {
        name: &'static str,
        sent: &'static [(u64, Option<u64>, MessageBody)],
        confirmed: MessageBody,
        delivered: &'static [u64],
        survivors: &'static [u64],
    }

    let cases = [
        Case {
            name: "no batch delivers only the oldest",
            sent: &[
                (1, None, MessageBody::Prompt),
                (2, None, MessageBody::Prompt),
            ],
            confirmed: MessageBody::Prompt,
            delivered: &[1],
            survivors: &[2],
        },
        Case {
            name: "a shared batch delivers every member",
            sent: &[
                (1, Some(1), MessageBody::Prompt),
                (2, Some(1), MessageBody::Prompt),
                (3, Some(99), MessageBody::Prompt),
            ],
            confirmed: MessageBody::Prompt,
            delivered: &[1, 2],
            survivors: &[3],
        },
        Case {
            name: "a batch member with another body stays",
            sent: &[
                (1, Some(1), MessageBody::Prompt),
                (2, Some(1), MessageBody::Command),
            ],
            confirmed: MessageBody::Prompt,
            delivered: &[1],
            survivors: &[2],
        },
        Case {
            name: "a mismatched body is skipped",
            sent: &[
                (1, None, MessageBody::Prompt),
                (2, None, MessageBody::Command),
            ],
            confirmed: MessageBody::Command,
            delivered: &[2],
            survivors: &[1],
        },
    ];

    for case in cases {
        let q = Queue::new();
        let mut head = None;
        for (id, batch_id, body) in case.sent {
            let sent = q.sent_with(*id, |record| {
                record.body = *body;
                record.batch_id = batch_id.map(message_id);
            });
            head.get_or_insert(sent);
        }
        let head = head.expect("at least one sent record");
        let ids = |ids: &[u64]| ids.iter().copied().map(message_id).collect::<Vec<_>>();

        let ack = match case.confirmed {
            MessageBody::Prompt => DeliveryAck::TurnStarted { prompt: None },
            MessageBody::Command => DeliveryAck::Compaction,
        };
        let delivered = q
            .confirm_delivered_for_card(&head.kind, &head.agent_id, None, ack, "session")
            .unwrap();

        assert_eq!(
            delivered
                .iter()
                .map(|message| message.message_id.clone())
                .collect::<Vec<_>>(),
            ids(case.delivered),
            "{}",
            case.name
        );
        assert!(
            delivered
                .iter()
                .all(|message| message.status == MessageStatus::Delivered
                    && message.delivered_at.is_some()),
            "{}",
            case.name
        );
        let live = q.live();
        assert_eq!(
            live.iter()
                .map(|message| message.message_id.clone())
                .collect::<Vec<_>>(),
            ids(case.survivors),
            "{}",
            case.name
        );
        assert!(
            live.iter()
                .all(|message| message.status == MessageStatus::Sent),
            "{}",
            case.name
        );
        assert_eq!(
            q.count("message.delivered"),
            case.delivered.len(),
            "{}",
            case.name
        );
    }
}

#[test]
fn textless_ack_prefers_an_unexpired_sent_prompt_batch() {
    for (prompt, deferred_member) in [
        (None, None),
        (Some(" \n"), None),
        (None, Some(1)),
        (None, Some(2)),
    ] {
        let q = Queue::new();
        let now = Timestamp::now();
        let expired = now - MessageBody::Prompt.delivery_window() - Duration::from_secs(60);
        for id in [1, 2] {
            q.queue_with(id, |message| {
                message.status = MessageStatus::Sent;
                message.batch_id = Some(message_id(1));
                message.last_sent_at = Some(expired);
                message.updated_at = expired;
                message.retry_after =
                    (deferred_member == Some(id)).then_some(now + Duration::from_secs(60));
            });
        }
        let oldest = q.by_id(&message_id(1));
        for id in [3, 4] {
            q.queue_with(id, |message| {
                message.status = MessageStatus::Sent;
                message.batch_id = Some(message_id(3));
                message.last_sent_at = Some(now);
            });
        }

        let delivered = q
            .confirm_delivered_for_card(
                &oldest.kind,
                &oldest.agent_id,
                None,
                DeliveryAck::TurnStarted { prompt },
                "session",
            )
            .unwrap();
        let (selected, remaining) = if deferred_member.is_some() {
            ([1, 2], [3, 4])
        } else {
            ([3, 4], [1, 2])
        };
        assert_eq!(
            delivered
                .iter()
                .map(|message| message.message_id.clone())
                .collect::<Vec<_>>(),
            selected.map(message_id)
        );
        assert!(
            delivered
                .iter()
                .all(|message| message.status == MessageStatus::Delivered)
        );
        assert_eq!(
            q.live()
                .iter()
                .map(|message| message.message_id.clone())
                .collect::<Vec<_>>(),
            remaining.map(message_id)
        );
        assert!(
            q.live()
                .iter()
                .all(|message| message.status == MessageStatus::Sent)
        );
    }
}

#[test]
fn textless_ack_keeps_the_oldest_when_all_sent_prompts_expired() {
    for count in [1, 2] {
        let q = Queue::new();
        let expired =
            Timestamp::now() - MessageBody::Prompt.delivery_window() - Duration::from_secs(60);
        for id in 1..=count {
            q.queue_with(id, |message| {
                message.status = MessageStatus::Sent;
                message.last_sent_at = Some(expired);
                message.updated_at = expired;
            });
        }
        let oldest = q.by_id(&message_id(1));
        let delivered = q
            .confirm_delivered_for_card(
                &oldest.kind,
                &oldest.agent_id,
                None,
                DeliveryAck::TurnStarted { prompt: None },
                "session",
            )
            .unwrap();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].message_id, oldest.message_id);
        assert_eq!(delivered[0].status, MessageStatus::Delivered);
        assert_eq!(q.live().len(), (count - 1) as usize);
        if count == 2 {
            assert_eq!(q.by_id(&message_id(2)).status, MessageStatus::Sent);
        }
    }
}

#[test]
fn correlated_ack_confirms_matching_prompt_instead_of_oldest_sent() {
    let q = Queue::new();
    let oldest = q.sent_with(1, |message| message.text = "human typed this".to_owned());
    let matching = q.sent_with(2, |message| message.text = "rimz prompt".to_owned());

    let delivered = q
        .confirm_delivered_for_card(
            &matching.kind,
            &matching.agent_id,
            None,
            DeliveryAck::TurnStarted {
                prompt: Some(&user_message("rimz prompt")),
            },
            "session",
        )
        .unwrap();

    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].message_id, matching.message_id);
    assert_eq!(q.live(), vec![oldest]);
}

#[test]
fn correlated_ack_settles_before_only_mixed_submit_with_reason() {
    let q = Queue::new();
    let sent = q.sent_with(1, |message| message.text = "rimz prompt".to_owned());

    let delivered = q
        .confirm_delivered_for_card(
            &sent.kind,
            &sent.agent_id,
            None,
            DeliveryAck::TurnStarted {
                prompt: Some(&format!("before{}", user_message("rimz prompt"))),
            },
            "session",
        )
        .unwrap();

    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].message_id, sent.message_id);
    assert_eq!(
        q.reason("message.delivered"),
        "confirmed inside a mixed submit; 6 stray bytes before"
    );
}

#[test]
fn later_human_turn_with_prompt_does_not_confirm_launcher_steer() {
    assert_later_human_turn_does_not_confirm_launcher_steer(Some("human follow-up"));
}

#[test]
fn later_human_turn_without_prompt_confirms_launcher_steer_by_fallback() {
    assert_later_human_turn_does_not_confirm_launcher_steer(None);
}

fn assert_later_human_turn_does_not_confirm_launcher_steer(prompt: Option<&str>) {
    let q = Queue::new();
    let append_lifecycle = |signal| {
        let observation = AgentLifecycleObservation::new(Some("sess-1".into()), signal);
        q.append_event(&EventEnvelope::agent_lifecycle(
            q.workspace_id.clone(),
            "session",
            "claude",
            "hook",
            &observation,
        ))
        .unwrap();
    };
    append_lifecycle(LifecycleSignal::Registered);
    append_lifecycle(LifecycleSignal::TurnStarted { turn_id: None });
    let steer = q.queue_with(1, |message| {
        message.gate = DeliveryGate::Any;
        message.text = "launcher correction during the human turn".to_owned();
        message.sender = MessageSender::Agent {
            agent_id: None,
            kind: AgentKind::new_unchecked("codex"),
            name: Some("launcher".to_owned()),
            profile: None,
            role: None,
            channel: None,
        };
        message.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
    });
    let sent = q.record_sent_batch(&[steer], "session").unwrap();
    assert_eq!(sent[0].status, MessageStatus::Sent);
    append_lifecycle(LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: None,
    });
    append_lifecycle(LifecycleSignal::TurnStarted { turn_id: None });

    let mut selection = None;
    let delivered: Vec<_> = q
        .confirm_delivered_for_card_with(
            AgentCardRef::new(&sent[0].kind, &sent[0].agent_id, None),
            DeliveryAck::TurnStarted { prompt },
            None,
            0,
            "session",
            |_, selected| selection = Some(selected),
        )
        .unwrap()
        .into_iter()
        .flat_map(|batch| batch.records)
        .collect();

    if prompt.is_some() {
        assert_eq!(selection, None);
        assert!(
            delivered.is_empty(),
            "later human turn confirmed the mid-turn steer: {delivered:?}"
        );
        assert_eq!(q.live(), sent);
    } else {
        assert_eq!(selection, Some(DeliveryAckMatch::OldestSentBatch));
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].message_id, sent[0].message_id);
        assert_eq!(delivered[0].status, MessageStatus::Delivered);
        assert!(q.live().is_empty());
    }
}

#[test]
fn correlated_ack_settles_mixed_submit_with_reason() {
    let q = Queue::new();
    let sent = q.sent_with(1, |message| message.text = "rimz prompt".to_owned());

    let delivered = q
        .confirm_delivered_for_card(
            &sent.kind,
            &sent.agent_id,
            None,
            DeliveryAck::TurnStarted {
                prompt: Some(&format!("before{}after", user_message("rimz prompt"))),
            },
            "session",
        )
        .unwrap();

    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].message_id, sent.message_id);
    assert_eq!(
        q.reason("message.delivered"),
        "confirmed inside a mixed submit; 6 stray bytes before, 5 stray bytes after"
    );
}

#[test]
fn correlated_ack_aligns_headered_and_mixed_batches() {
    for (first_sender, first_text, second_text, prompt) in [
        (
            MessageSender::Human,
            "first",
            "second",
            format!("{}\n\n{}", user_message("first"), user_message("second")),
        ),
        (
            MessageSender::Agent {
                agent_id: None,
                kind: AgentKind::new_unchecked("codex"),
                name: None,
                profile: None,
                role: Some("planner".to_owned()),
                channel: None,
            },
            "first",
            "second",
            format!(
                "{}\n\nType: AGENT_MESSAGE\nFrom: @planner\nContent:\nfirst",
                user_message("second")
            ),
        ),
        (
            MessageSender::Agent {
                agent_id: None,
                kind: AgentKind::new_unchecked("codex"),
                name: None,
                profile: None,
                role: Some("planner".to_owned()),
                channel: None,
            },
            "first",
            "second",
            format!(
                "{}\n\nType: AGENT_MESSAGE\nFrom: @planner, wants a reply\nContent:\nfirst",
                user_message("second")
            ),
        ),
        (
            MessageSender::Human,
            "first\n",
            "second",
            format!("{}\n\n{}", user_message("first\n"), user_message("second")),
        ),
        (
            MessageSender::Human,
            "first",
            "\nsecond",
            format!("{}\n\n{}", user_message("first"), user_message("\nsecond")),
        ),
        (
            MessageSender::Human,
            "\nfirst",
            "second\n",
            format!(
                "{}\n\n{}",
                user_message("\nfirst"),
                user_message("second\n")
            ),
        ),
    ] {
        let q = Queue::new();
        let first = q.queue_with(1, |message| {
            message.text = first_text.to_owned();
            message.sender = first_sender;
        });
        q.queue_with(2, |message| message.text = second_text.to_owned());
        let claimed = q
            .claim_delivery_batch(&first.message_id, AgentStatus::Idle, Timestamp::now())
            .unwrap()
            .expect("batch claimed");
        let sent = q.record_sent_batch(&claimed, "session").unwrap();

        let delivered = q
            .confirm_delivered_for_card(
                &first.kind,
                &first.agent_id,
                None,
                DeliveryAck::TurnStarted {
                    prompt: Some(&prompt),
                },
                "session",
            )
            .unwrap();

        assert_eq!(
            delivered
                .iter()
                .map(|message| message.message_id.clone())
                .collect::<Vec<_>>(),
            sent.iter()
                .map(|message| message.message_id.clone())
                .collect::<Vec<_>>()
        );
        assert!(q.live().is_empty());
        let later = Timestamp::now() + Duration::from_secs(3600);
        q.reconcile_stale_messages("session", later, 3).unwrap();
        assert!(
            q.live().is_empty(),
            "a confirmed batch is not written again"
        );
    }
}

#[test]
fn correlated_ack_confirms_younger_batch_ahead_of_older_in_prompt_order() {
    for (name, older_texts, younger_texts, prompt) in [
        (
            "younger directly before older",
            &["older text"][..],
            &["younger text"][..],
            "younger text\n\nolder text",
        ),
        (
            "stray prefix before younger then older",
            &["older text"][..],
            &["younger text"][..],
            "stray prefix\n\nyounger text\n\nolder text",
        ),
        (
            "multi-member younger batch before multi-member older batch",
            &["older one", "older two"][..],
            &["younger one", "younger two"][..],
            "younger one\n\nyounger two\n\nolder one\n\nolder two",
        ),
    ] {
        let q = Queue::new();
        let mut next_id = 1u64;
        let older_batch_id = message_id(next_id);
        let mut older_ids = Vec::new();
        let mut head = None;
        for text in older_texts {
            let id = next_id;
            next_id += 1;
            let sent = q.sent_with(id, |record| {
                record.batch_id = Some(older_batch_id.clone());
                record.text = (*text).to_owned();
            });
            older_ids.push(sent.message_id.clone());
            head.get_or_insert(sent);
        }
        let younger_batch_id = message_id(next_id);
        let mut younger_ids = Vec::new();
        for text in younger_texts {
            let id = next_id;
            next_id += 1;
            let sent = q.sent_with(id, |record| {
                record.batch_id = Some(younger_batch_id.clone());
                record.text = (*text).to_owned();
            });
            younger_ids.push(sent.message_id.clone());
        }
        let head = head.expect("older record");
        let card = AgentCardRef::new(&head.kind, &head.agent_id, None);
        let confirmed = q
            .confirm_delivered_for_card_with(
                card,
                DeliveryAck::TurnStarted {
                    prompt: Some(prompt),
                },
                None,
                0,
                "session",
                |_, _| {},
            )
            .unwrap();

        let confirmed_ids: Vec<Vec<MessageId>> = confirmed
            .iter()
            .map(|batch| {
                batch
                    .records
                    .iter()
                    .map(|record| record.message_id.clone())
                    .collect()
            })
            .collect();
        assert_eq!(
            confirmed_ids,
            vec![younger_ids, older_ids],
            "{name}: batches must confirm in prompt order"
        );
        let ranges: Vec<&str> = confirmed
            .iter()
            .map(|batch| &prompt[batch.prompt_range.clone().expect("prompt range")])
            .collect();
        assert!(
            ranges[0].contains(younger_texts[0]) && !ranges[0].contains(older_texts[0]),
            "{name}: first slice was {:?}",
            ranges[0]
        );
        assert!(
            ranges[1].contains(older_texts[0]) && !ranges[1].contains(younger_texts[0]),
            "{name}: second slice was {:?}",
            ranges[1]
        );
        assert!(
            q.live().is_empty(),
            "{name}: both batches must leave the live queue"
        );
    }
}

#[test]
fn correlated_ack_prefers_longest_match_at_same_start_position() {
    for (name, older_texts, younger_texts, prompt, expected_ranges) in [
        (
            "younger extends older at start",
            &["ship it"][..],
            &["ship it now"][..],
            "ship it now\n\nship it",
            ["ship it now", "ship it"],
        ),
        (
            "younger extends older after stray prefix",
            &["ship it"][..],
            &["ship it now"][..],
            "note\n\nship it now\n\nship it",
            ["note\n\nship it now", "ship it"],
        ),
        (
            "multi-member younger starts with older text",
            &["ship it"][..],
            &["ship it", "follow up"][..],
            "ship it\n\nfollow up\n\nship it",
            ["ship it\n\nfollow up", "ship it"],
        ),
    ] {
        let q = Queue::new();
        let mut next_id = 1u64;
        let older_batch_id = message_id(next_id);
        let mut older_ids = Vec::new();
        let mut head = None;
        for text in older_texts {
            let id = next_id;
            next_id += 1;
            let sent = q.sent_with(id, |record| {
                record.batch_id = Some(older_batch_id.clone());
                record.text = (*text).to_owned();
            });
            older_ids.push(sent.message_id.clone());
            head.get_or_insert(sent);
        }
        let younger_batch_id = message_id(next_id);
        let mut younger_ids = Vec::new();
        for text in younger_texts {
            let id = next_id;
            next_id += 1;
            let sent = q.sent_with(id, |record| {
                record.batch_id = Some(younger_batch_id.clone());
                record.text = (*text).to_owned();
            });
            younger_ids.push(sent.message_id.clone());
        }
        let head = head.expect("older record");
        let card = AgentCardRef::new(&head.kind, &head.agent_id, None);
        let confirmed = q
            .confirm_delivered_for_card_with(
                card,
                DeliveryAck::TurnStarted {
                    prompt: Some(prompt),
                },
                None,
                0,
                "session",
                |_, _| {},
            )
            .unwrap();

        let confirmed_ids: Vec<Vec<MessageId>> = confirmed
            .iter()
            .map(|batch| {
                batch
                    .records
                    .iter()
                    .map(|record| record.message_id.clone())
                    .collect()
            })
            .collect();
        assert_eq!(
            confirmed_ids,
            vec![younger_ids, older_ids],
            "{name}: batches must confirm in prompt order"
        );
        let ranges: Vec<&str> = confirmed
            .iter()
            .map(|batch| prompt[batch.prompt_range.clone().expect("prompt range")].trim())
            .collect();
        assert_eq!(ranges, expected_ranges, "{name}");
        assert!(
            q.live().is_empty(),
            "{name}: both batches must leave the live queue"
        );
    }
}

#[test]
fn in_flight_user_text_inside_a_later_notice_does_not_confirm_the_user() {
    use crate::store::message::{HarnessNotice, classify_submitted_prompt};
    use crate::transcript::SectionOrigin;

    let q = Queue::new();
    let user = q.queue_with(1, |message| message.text = "go".to_owned());
    let user = q.record_sent_batch(&[user], "session").unwrap();
    let stage = q.queue_with(2, |message| {
        message.text = "going on: Implement is yours.".to_owned();
        message.sender = MessageSender::Harness {
            notice: HarnessNotice::Stage,
        };
    });
    let stage = q.record_sent_batch(&[stage], "session").unwrap();
    let prompt = "Type: STAGE\nFrom: @rimz\nContent:\ngoing on: Implement is yours.";

    let delivered = q
        .confirm_delivered_for_card(
            &stage[0].kind,
            &stage[0].agent_id,
            None,
            DeliveryAck::TurnStarted {
                prompt: Some(prompt),
            },
            "session",
        )
        .unwrap();

    assert_eq!(
        delivered
            .iter()
            .map(|message| &message.message_id)
            .collect::<Vec<_>>(),
        vec![&stage[0].message_id]
    );
    assert_eq!(
        q.live()
            .iter()
            .map(|message| (&message.message_id, message.status))
            .collect::<Vec<_>>(),
        vec![(&user[0].message_id, MessageStatus::Sent)]
    );
    let delivered = delivered.iter().collect::<Vec<_>>();
    let sections = classify_submitted_prompt(prompt, &delivered, &[]);
    assert_eq!(
        sections
            .iter()
            .map(|section| (section.origin.clone(), section.record.is_some()))
            .collect::<Vec<_>>(),
        vec![(SectionOrigin::Notice("@rimz".to_owned()), true)]
    );
}

#[test]
fn correlated_ack_ignores_unmatched_reported_text() {
    let q = Queue::new();
    let sent = q.sent_with(1, |message| message.text = "rimz prompt".to_owned());

    let delivered = q
        .confirm_delivered_for_card(
            &sent.kind,
            &sent.agent_id,
            None,
            DeliveryAck::TurnStarted {
                prompt: Some("human prompt"),
            },
            "session",
        )
        .unwrap();

    assert!(delivered.is_empty());
    assert_eq!(q.live(), vec![sent]);
}

#[test]
fn correlated_ack_absorbs_queued_late_ack_but_not_a_claimed_record() {
    let q = Queue::new();
    let queued = q.sent_with(1, |message| message.text = "late prompt".to_owned());
    let claimed = q.sent_with(2, |message| message.text = "claimed prompt".to_owned());
    let reconcile_at =
        claimed.last_sent_at.expect("sent timestamp") + MessageBody::Prompt.delivery_window();
    let report = q
        .reconcile_stale_messages("session", reconcile_at, 3)
        .unwrap();
    assert_eq!(report.requeued, 2);
    q.claim_message_for_steer(&claimed.message_id, reconcile_at)
        .unwrap()
        .expect("claimed");

    let late = q
        .confirm_delivered_for_card(
            &queued.kind,
            &queued.agent_id,
            None,
            DeliveryAck::TurnStarted {
                prompt: Some(&user_message("late prompt")),
            },
            "session",
        )
        .unwrap();
    let claimed_ack = q
        .confirm_delivered_for_card(
            &claimed.kind,
            &claimed.agent_id,
            None,
            DeliveryAck::TurnStarted {
                prompt: Some(&user_message("claimed prompt")),
            },
            "session",
        )
        .unwrap();

    assert_eq!(late.len(), 1);
    assert_eq!(late[0].message_id, queued.message_id);
    assert!(claimed_ack.is_empty());
    assert_eq!(q.live()[0].message_id, claimed.message_id);
    assert_eq!(q.live()[0].status, MessageStatus::Claimed);
}

#[test]
fn stale_sent_message_requeues_before_attempt_cap() {
    let q = Queue::new();
    let sent = q.sent_with(1, |message| {
        message.batch_id = Some(message.message_id.clone());
    });
    let last_sent_at = sent.last_sent_at.expect("last sent");

    let report = q
        .reconcile_stale_messages("session", last_sent_at + sent.body.delivery_window(), 3)
        .unwrap();

    assert_eq!(report.requeued, 1);
    assert_eq!(report.timed_out, 0);
    let messages = q.live();
    assert_eq!(messages[0].status, MessageStatus::Queued);
    assert_eq!(messages[0].pane_id, None);
    assert_eq!(messages[0].batch_id, None);
    assert_eq!(messages[0].attempts, 0);
    assert_eq!(messages[0].unconfirmed_sends, 1);
    assert_eq!(messages[0].last_attempt_at, None);
    assert_eq!(messages[0].last_sent_at, Some(last_sent_at));
    assert_eq!(
        messages[0].last_error.as_deref(),
        Some("delivery unconfirmed; re-queued")
    );
    assert_eq!(q.reason("message.queued"), "reconcile");
}

#[test]
fn expired_claim_requeues_at_ttl_and_is_claimable_by_another_sender() {
    let q = Queue::new();
    let queued = q.queue(1);
    let now = Timestamp::from_second(1_000).unwrap();
    let held = q
        .claim_message_for_delivery(&queued.message_id, now)
        .unwrap()
        .unwrap();
    let report = q
        .reconcile_stale_messages("session", now + CLAIM_TTL - Duration::from_secs(1), 3)
        .unwrap();
    assert_eq!(report, ReconcileReport::default());
    assert_eq!(q.live(), vec![held.clone()]);
    let report = q
        .reconcile_stale_messages("session", now + CLAIM_TTL, 3)
        .unwrap();
    assert_eq!(report.requeued, 1);
    assert_eq!(report.timed_out, 0);
    assert_eq!(report.abandoned, 0);
    let requeued = q.by_id(&held.message_id);
    assert_eq!(requeued.status, MessageStatus::Queued);
    assert_eq!(requeued.attempts, 1);
    assert_eq!(requeued.last_attempt_at, None);
    assert_eq!(q.methods(), ["message.queued", "message.queued"]);
    assert_eq!(q.reason("message.queued"), "claim expired; sender gone");
    let reclaimed = q
        .claim_message_for_delivery(&held.message_id, now + CLAIM_TTL)
        .unwrap()
        .unwrap();
    assert_eq!(reclaimed.attempts, 2);
}

#[test]
fn fifth_expired_claim_abandons_once() {
    let q = Queue::new();
    let queued = q.queue(1);
    let mut now = Timestamp::from_second(1_000).unwrap();
    for attempt in 1..=MAX_DELIVERY_ATTEMPTS {
        let held = q
            .claim_message_for_delivery(&queued.message_id, now)
            .unwrap()
            .unwrap();
        assert_eq!(held.attempts, attempt);
        now += CLAIM_TTL;
        let report = q.reconcile_stale_messages("session", now, 3).unwrap();
        assert_eq!(
            report.requeued,
            usize::from(attempt < MAX_DELIVERY_ATTEMPTS)
        );
        assert_eq!(
            report.abandoned,
            usize::from(attempt == MAX_DELIVERY_ATTEMPTS)
        );
    }
    assert!(q.live().is_empty());
    assert_eq!(q.history().len(), 1);
    assert_eq!(q.history()[0].status, MessageStatus::Abandoned);
    assert_eq!(q.history()[0].attempts, MAX_DELIVERY_ATTEMPTS);
    assert_eq!(q.count("message.abandoned"), 1);
    assert_eq!(q.reason("message.abandoned"), "claim expired; sender gone");
    assert_eq!(
        q.reconcile_stale_messages("session", now, 3).unwrap(),
        ReconcileReport::default()
    );
    assert_eq!(q.count("message.abandoned"), 1);
}

#[test]
fn registration_deadline_round_trips_and_defaults_to_absent() {
    let q = Queue::new();
    let record = q.record(1);
    let mut wire = serde_json::to_value(&record).unwrap();
    assert!(wire.get("register_by").is_none());
    let deadline = record.enqueued_at + Duration::from_secs(120);
    wire["register_by"] = serde_json::to_value(deadline).unwrap();
    let decoded: MessageRecord = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(decoded).unwrap(),
        wire,
        "resume deadline must survive a queue rewrite"
    );
}

#[test]
fn reconcile_registration_deadline_is_card_aware() {
    for (end_after_enqueue, remaining, has_deadline, expires) in [
        (Some(-1), -1, true, true),
        (None, -1, true, false),
        (Some(-1), 0, true, true),
        (Some(-1), 1, true, false),
        (Some(-1), -1, false, false),
        (Some(0), -1, true, true),
        (Some(1), -1, true, false),
    ] {
        let q = Queue::new();
        let receiver = agent();
        let now = Timestamp::now();
        let mut record = q.record(1);
        record.enqueued_at = now - Duration::from_secs(120);
        record.register_by = has_deadline.then(|| now + jiff::SignedDuration::from_secs(remaining));
        q.append_event(&EventEnvelope::agent_lifecycle(
            q.workspace_id.clone(),
            "session",
            receiver.kind.as_str(),
            "test",
            &AgentLifecycleObservation::new(Some("parent".into()), LifecycleSignal::Registered),
        ))
        .unwrap();
        for (signal, timestamp) in [
            Some((
                LifecycleSignal::Registered,
                record.enqueued_at - Duration::from_secs(2),
            )),
            end_after_enqueue.map(|offset| {
                (
                    LifecycleSignal::Ended,
                    record.enqueued_at + jiff::SignedDuration::from_secs(offset),
                )
            }),
        ]
        .into_iter()
        .flatten()
        {
            let mut observation =
                AgentLifecycleObservation::new(Some(receiver.agent_id.clone()), signal);
            observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
            observation.launch.parent_agent_id = Some("parent".into());
            observation.launch.parent_agent_kind = Some(receiver.kind.clone());
            observation.launch.launch_depth = Some(1);
            let mut event = EventEnvelope::agent_lifecycle(
                q.workspace_id.clone(),
                "session",
                receiver.kind.as_str(),
                "test",
                &observation,
            );
            event.timestamp = timestamp;
            q.append_event(&event).unwrap();
        }
        let snapshot = q.snapshot().unwrap();
        let observed_receiver = snapshot
            .agents
            .iter()
            .find(|agent| record.same_agent_card(agent))
            .expect("ended child stays visible while its parent is live");
        assert_eq!(
            observed_receiver.ended_at,
            end_after_enqueue
                .map(|offset| record.enqueued_at + jiff::SignedDuration::from_secs(offset))
        );
        q.queue_message(&record, "session").unwrap();
        let report = q.reconcile_stale_messages("session", now, 3).unwrap();
        assert_eq!(
            report.expired,
            usize::from(expires),
            "end_after_enqueue={end_after_enqueue:?}, remaining={remaining}, has_deadline={has_deadline}"
        );
        if expires {
            let history = q.history();
            assert_eq!(history[0].status, MessageStatus::Expired);
            let reason = history[0].last_error.as_deref().unwrap();
            assert!(
                reason.contains(&format!(
                    "did not register by {}",
                    record.register_by.unwrap()
                )),
                "{reason}"
            );
            assert!(
                reason.contains(
                    receiver
                        .name
                        .as_deref()
                        .unwrap_or(receiver.agent_id.as_str())
                ),
                "{reason}"
            );
        } else {
            assert_eq!(q.live()[0].status, MessageStatus::Queued);
        }
    }
}

#[test]
fn reconcile_expires_a_live_resumed_follow_up_only_when_its_kind_reports_a_start_on_resume() {
    for (kind, expires) in [("claude", true), ("droid", false)] {
        let q = Queue::new();
        let now = Timestamp::now();
        let receiver = crate::testkit::agent_state(kind, "sess-1", now);
        let mut record = MessageRecord::new(
            q.workspace_id.clone(),
            &receiver,
            "next".to_owned(),
            DeliveryGate::Done,
        );
        record.message_id = message_id(1);
        record.enqueued_at = now - Duration::from_secs(120);
        record.register_by = Some(now - Duration::from_secs(1));
        let mut observation = AgentLifecycleObservation::new(
            Some(receiver.agent_id.clone()),
            LifecycleSignal::Registered,
        );
        observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
        let mut event = EventEnvelope::agent_lifecycle(
            q.workspace_id.clone(),
            "session",
            kind,
            "rimz.agent-resumed",
            &observation,
        );
        event.timestamp = now - Duration::from_secs(60);
        q.append_event(&event).unwrap();
        assert!(
            q.snapshot()
                .unwrap()
                .agents
                .iter()
                .any(|agent| record.same_agent_card(agent) && agent.resumed_at.is_some()),
            "{kind}: the resumed row must be live"
        );
        q.queue_message(&record, "session").unwrap();
        let report = q.reconcile_stale_messages("session", now, 3).unwrap();
        assert_eq!(report.expired, usize::from(expires), "{kind}");
        if !expires {
            assert_eq!(q.live()[0].status, MessageStatus::Queued, "{kind}");
        }
    }
}

#[test]
fn reconcile_failed_resume_expires_every_queued_record_on_the_card_including_operator_commands() {
    let q = Queue::new();
    let now = Timestamp::now();
    let receiver = crate::testkit::agent_state("claude", "sess-1", now);
    let other = crate::testkit::agent_state("claude", "sess-2", now);
    let mut observation = AgentLifecycleObservation::new(
        Some(receiver.agent_id.clone()),
        LifecycleSignal::Registered,
    );
    observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
    let mut event = EventEnvelope::agent_lifecycle(
        q.workspace_id.clone(),
        "session",
        "claude",
        "rimz.agent-resumed",
        &observation,
    );
    event.timestamp = now - Duration::from_secs(60);
    q.append_event(&event).unwrap();

    let mut operator_before = MessageRecord::new(
        q.workspace_id.clone(),
        &receiver,
        "/compact".to_owned(),
        DeliveryGate::Done,
    );
    operator_before.message_id = message_id(1);
    operator_before.body = MessageBody::Command;
    operator_before.automated = false;
    operator_before.enqueued_at = now - Duration::from_secs(120);

    let mut follow_up = MessageRecord::new(
        q.workspace_id.clone(),
        &receiver,
        "resume follow-up".to_owned(),
        DeliveryGate::Done,
    );
    follow_up.message_id = message_id(2);
    follow_up.enqueued_at = now - Duration::from_secs(120);
    follow_up.register_by = Some(now - Duration::from_secs(1));

    let mut prompt_after = MessageRecord::new(
        q.workspace_id.clone(),
        &receiver,
        "later prompt".to_owned(),
        DeliveryGate::Done,
    );
    prompt_after.message_id = message_id(3);
    prompt_after.enqueued_at = now - Duration::from_secs(30);

    let mut other_operator = MessageRecord::new(
        q.workspace_id.clone(),
        &other,
        "/compact".to_owned(),
        DeliveryGate::Done,
    );
    other_operator.message_id = message_id(4);
    other_operator.body = MessageBody::Command;
    other_operator.automated = false;
    other_operator.enqueued_at = Timestamp::UNIX_EPOCH;

    for record in [&operator_before, &follow_up, &prompt_after, &other_operator] {
        q.queue_message(record, "session").unwrap();
    }

    let report = q.reconcile_stale_messages("session", now, 3).unwrap();
    assert_eq!(report.expired, 3);
    assert_eq!(q.live(), vec![other_operator]);
    let history = q.history();
    assert_eq!(history.len(), 3);
    for expired in &history {
        assert_eq!(expired.status, MessageStatus::Expired);
        let reason = expired.last_error.as_deref().expect("expiry reason");
        assert!(reason.contains("did not start a session by"), "{reason}");
        assert!(reason.contains("launch a fresh child"), "{reason}");
    }
    assert_eq!(
        history
            .iter()
            .map(|record| record.message_id.clone())
            .collect::<Vec<_>>(),
        vec![message_id(1), message_id(2), message_id(3)]
    );
}

#[test]
fn reconcile_expires_only_past_window_automatic_queued_commands() {
    let q = Queue::new();
    let now = Timestamp::now();
    let expired = q.queue_with(1, |record| {
        record.body = MessageBody::Command;
        record.automated = true;
        record.enqueued_at = now - message::DEFAULT_COMMAND_VALIDITY;
        record.updated_at = now;
    });
    let fresh = q.queue_with(2, |record| {
        record.body = MessageBody::Command;
        record.automated = true;
        record.enqueued_at = now - message::DEFAULT_COMMAND_VALIDITY + Duration::from_secs(1);
    });
    let operator = q.queue_with(3, |record| {
        record.body = MessageBody::Command;
        record.enqueued_at = Timestamp::UNIX_EPOCH;
    });
    let prompt = q.queue_with(4, |record| {
        record.automated = true;
        record.enqueued_at = Timestamp::UNIX_EPOCH;
    });
    let report = q.reconcile_stale_messages("session", now, 3).unwrap();
    assert_eq!(report.expired, 1);
    assert_eq!(report.requeued + report.timed_out + report.abandoned, 0);
    assert_eq!(q.live(), vec![fresh, operator, prompt]);
    let history = q.history();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].message_id, expired.message_id);
    assert_eq!(history[0].status, MessageStatus::Expired);
    assert_eq!(
        history[0].last_error.as_deref(),
        Some("expired: automatic command not delivered within 10m of queueing")
    );
    assert_eq!(q.count("message.expired"), 1);
    assert_eq!(
        q.reason("message.expired"),
        history[0].last_error.as_deref().unwrap()
    );
    assert_eq!(
        q.reconcile_stale_messages("session", now, 3).unwrap(),
        ReconcileReport::default()
    );
}

#[test]
fn stale_command_times_out_without_resend_regardless_of_counter() {
    let q = Queue::new();
    let sent = q.sent_with(1, |message| {
        message.body = MessageBody::Command;
        message.text = "/compact".to_owned();
        message.unconfirmed_sends = 99;
    });
    let now = sent.last_sent_at.expect("last sent") + sent.body.delivery_window();

    let report = q.reconcile_stale_messages("session", now, 3).unwrap();

    assert_eq!(
        report,
        ReconcileReport {
            requeued: 0,
            timed_out: 1,
            abandoned: 0,
            expired: 0,
            held_on_ingress: 0,
        }
    );
    assert!(q.live().is_empty());
    let history = q.history();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].status, MessageStatus::TimedOut);
    assert_eq!(history[0].unconfirmed_sends, 99);
    assert_eq!(
        history[0].last_error.as_deref(),
        Some("delivery unconfirmed; command not resent")
    );
}

fn check_ingress_hold(body: MessageBody, frame_secs: i64, other_kind: bool, applied: bool) {
    use crate::disk::lock::{SharedAppendLock, WorkspaceLock};
    use crate::ids::EventId;
    use crate::store::ingress::{self, HookDrainCursor, HookIngress};

    let q = Queue::new();
    let sent = q.sent_with(1, |message| message.body = body);
    let sent_at = sent.last_sent_at.unwrap();
    let window = sent.body.delivery_window();
    let now = sent_at + window;
    let frame = HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: EventId::new(),
        ts: sent_at + jiff::SignedDuration::from_secs(frame_secs),
        source: if other_kind {
            AgentKind::new_unchecked("codex")
        } else {
            sent.kind.clone()
        },
        event: Some("UserPromptSubmit".into()),
        payload: "{}".into(),
        cwd: q._dir.path().to_owned(),
        hook_pid: std::process::id(),
        env: Default::default(),
    };
    let end = {
        let lock = SharedAppendLock::acquire(&q.inner.paths.hook_ingress_lock).unwrap();
        ingress::append(&q.inner.paths, &frame, &lock).unwrap()
    };
    let lock = WorkspaceLock::acquire(&q.inner.paths.workspace_lock).unwrap();
    ingress::write_cursor(
        &q.inner.paths,
        &HookDrainCursor {
            applied: if applied { end } else { 0 },
            applied_event_id: applied.then(|| frame.event_id.clone()),
            claimed: end,
            claimed_event_id: Some(frame.event_id),
            ..Default::default()
        },
        &lock,
    )
    .unwrap();
    drop(lock);
    let events_before = std::fs::read(&q.inner.paths.events_log).unwrap();
    let report = q.reconcile_stale_messages("session", now, 3).unwrap();
    let messages = q.live();
    assert_eq!(messages.len(), 1, "reconcile must retain the record");
    let message = &messages[0];
    let window_secs = i64::try_from(window.as_secs()).unwrap();
    if !(0..window_secs).contains(&frame_secs) || other_kind || applied {
        assert_eq!(message.status, MessageStatus::Queued);
        assert_eq!(message.unconfirmed_sends, 1);
        assert_eq!(report.requeued, 1);
        assert_eq!(report.held_on_ingress, 0);
    } else {
        assert_eq!(message.status, MessageStatus::Sent);
        assert_eq!(message.unconfirmed_sends, 0);
        assert_eq!(message.attempts, sent.attempts);
        assert_eq!(message.retry_after, Some(now + window));
        assert_eq!(message.wake_deadline(now), Some(now + window));
        assert_eq!(
            report,
            ReconcileReport {
                held_on_ingress: 1,
                ..Default::default()
            }
        );
        assert_eq!(
            message.last_error.as_deref(),
            Some("delivery held: hook drain is lagging behind the acknowledgement window")
        );
        assert_eq!(
            std::fs::read(&q.inner.paths.events_log).unwrap(),
            events_before
        );
        let ack = match body {
            MessageBody::Prompt => DeliveryAck::TurnStarted { prompt: None },
            MessageBody::Command => DeliveryAck::Compaction,
        };
        let delivered = q
            .confirm_delivered_for_card(&sent.kind, &sent.agent_id, None, ack, "session")
            .unwrap();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].status, MessageStatus::Delivered);
        assert_eq!(
            delivered[0].last_error, None,
            "a confirmed record must not keep the hold reason"
        );
    }
}

#[test]
fn stale_sent_ingress_holds_prompt() {
    check_ingress_hold(MessageBody::Prompt, 0, false, false);
}

#[test]
fn stale_sent_ingress_holds_command() {
    check_ingress_hold(MessageBody::Command, 0, false, false);
}

#[test]
fn stale_sent_ingress_ignores_older_frame() {
    check_ingress_hold(MessageBody::Prompt, -1, false, false);
}

#[test]
fn stale_sent_ingress_ignores_frame_stamped_at_deadline() {
    let window = i64::try_from(MessageBody::Prompt.delivery_window().as_secs()).unwrap();
    check_ingress_hold(MessageBody::Prompt, window, false, false);
}

#[test]
fn stale_sent_ingress_ignores_other_kind() {
    check_ingress_hold(MessageBody::Prompt, 0, true, false);
}

#[test]
fn stale_sent_ingress_ignores_applied_frame() {
    check_ingress_hold(MessageBody::Prompt, 0, false, true);
}

#[test]
fn stale_sent_ingress_ignores_frame_stamped_during_deferral() {
    use crate::disk::lock::SharedAppendLock;
    use crate::ids::EventId;
    use crate::store::ingress::{self, HookIngress};

    let q = Queue::new();
    let sent_at = Timestamp::now();
    let window = MessageBody::Prompt.delivery_window();
    let deadline = sent_at + window * 2;
    let sent = q.queue_with(1, |message| {
        message.status = MessageStatus::Sent;
        message.last_sent_at = Some(sent_at);
        message.retry_after = Some(deadline);
    });
    let frame = HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: EventId::new(),
        ts: sent_at + window + window / 2,
        source: sent.kind.clone(),
        event: Some("UserPromptSubmit".into()),
        payload: "{}".into(),
        cwd: q._dir.path().to_owned(),
        hook_pid: std::process::id(),
        env: Default::default(),
    };
    let lock = SharedAppendLock::acquire(&q.inner.paths.hook_ingress_lock).unwrap();
    ingress::append(&q.inner.paths, &frame, &lock).unwrap();
    drop(lock);

    assert_eq!(
        q.reconcile_stale_messages("session", deadline, 3).unwrap(),
        ReconcileReport {
            requeued: 1,
            ..Default::default()
        }
    );
    let requeued = q.by_id(&sent.message_id);
    assert_eq!(requeued.status, MessageStatus::Queued);
    assert_eq!(requeued.unconfirmed_sends, 1);
    assert_eq!(requeued.retry_after, None);
}

#[test]
fn stale_sent_message_is_deferred_while_receiver_compacts() {
    let q = Queue::new();
    let sent = q.sent(1);
    let window = sent.body.delivery_window();
    let now = sent.last_sent_at.expect("last sent") + window;
    let registered = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::Registered,
    );
    q.append_event(&EventEnvelope::agent_lifecycle(
        q.workspace_id.clone(),
        "session",
        "claude",
        "SessionStart",
        &registered,
    ))
    .unwrap();
    let compacting = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::Compacting,
    );
    let mut event = EventEnvelope::agent_lifecycle(
        q.workspace_id.clone(),
        "session",
        "claude",
        "PreCompact",
        &compacting,
    );
    event.timestamp = Timestamp::now()
        - jiff::SignedDuration::from_secs(crate::agents::COMPACTING_WINDOW_SECS + 1);
    q.append_event(&event).unwrap();

    let report = q.reconcile_stale_messages("session", now, 3).unwrap();

    assert_eq!(report, ReconcileReport::default());
    let messages = q.live();
    assert_eq!(messages[0].status, MessageStatus::Sent);
    assert_eq!(messages[0].unconfirmed_sends, 0);
    assert_eq!(messages[0].retry_after, Some(now + window));
    assert_eq!(messages[0].wake_deadline(now), Some(now + window));
}

#[test]
fn stale_sent_message_waits_for_deferral_after_compaction_closes() {
    let q = Queue::new();
    let sent = q.sent(1);
    let window = sent.body.delivery_window();
    let now = sent.last_sent_at.unwrap() + window;
    for (event_name, signal) in [
        ("SessionStart", LifecycleSignal::Registered),
        ("PreCompact", LifecycleSignal::Compacting),
    ] {
        let observation = AgentLifecycleObservation::new(Some(sent.agent_id.clone()), signal);
        q.append_event(&EventEnvelope::agent_lifecycle(
            q.workspace_id.clone(),
            "session",
            sent.kind.as_str(),
            event_name,
            &observation,
        ))
        .unwrap();
    }
    assert_eq!(
        q.reconcile_stale_messages("session", now, 3).unwrap(),
        ReconcileReport::default()
    );
    let held = q.by_id(&sent.message_id);
    let retry_after = held.retry_after.unwrap();
    let observation = AgentLifecycleObservation::new(
        Some(sent.agent_id.clone()),
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            echo: false,
        },
    );
    q.append_event(&EventEnvelope::agent_lifecycle(
        q.workspace_id.clone(),
        "session",
        sent.kind.as_str(),
        "PostCompact",
        &observation,
    ))
    .unwrap();
    let events_before = std::fs::read(&q.inner.paths.events_log).unwrap();

    assert_eq!(
        q.reconcile_stale_messages("session", retry_after - Duration::from_nanos(1), 3)
            .unwrap(),
        ReconcileReport::default()
    );
    assert_eq!(q.by_id(&sent.message_id), held);
    assert_eq!(
        std::fs::read(&q.inner.paths.events_log).unwrap(),
        events_before
    );
    assert_eq!(
        q.reconcile_stale_messages("session", retry_after, 3)
            .unwrap()
            .requeued,
        1
    );
    let message = q.by_id(&sent.message_id);
    assert_eq!(message.status, MessageStatus::Queued);
    assert_eq!(message.unconfirmed_sends, 1);
    assert_eq!(q.reason("message.queued"), "reconcile");
}

#[test]
fn stale_sent_prompt_is_held_while_receiver_starts() {
    for kind in ["claude", "codex"] {
        for (resume_gap, unconfirmed_sends) in [(Duration::ZERO, 0), (Duration::from_secs(1), 3)] {
            let q = Queue::new();
            let sent = q.sent_with(1, |message| {
                message.kind = AgentKind::new_unchecked(kind);
                message.unconfirmed_sends = unconfirmed_sends;
                message.gate = DeliveryGate::Any;
            });
            let window = sent.body.delivery_window();
            let sent_at = sent.last_sent_at.unwrap();
            append_receiver_lifecycle(
                &q,
                &sent,
                "rimz.agent-resumed",
                LifecycleSignal::Registered,
                sent_at - resume_gap,
            );
            let events_before = std::fs::read(&q.inner.paths.events_log).unwrap();
            let now = sent_at + window;

            assert_eq!(
                q.reconcile_stale_messages("session", now, 3).unwrap(),
                ReconcileReport::default(),
                "{kind}, {resume_gap:?}, {unconfirmed_sends}"
            );
            let held = q.by_id(&sent.message_id);
            let mut expected = sent.clone();
            expected.retry_after = Some(now + window);
            assert_eq!(held, expected);
            assert_eq!(
                std::fs::read(&q.inner.paths.events_log).unwrap(),
                events_before
            );
            let following = q.queue_with(2, |message| message.kind = sent.kind.clone());
            assert!(
                q.claim_delivery_batch(&following.message_id, AgentStatus::Idle, now)
                    .unwrap()
                    .is_none(),
                "the startup hold must retain the prompt's FIFO slot"
            );
        }
    }
}

fn append_receiver_lifecycle(
    q: &Queue,
    message: &MessageRecord,
    event_name: &str,
    signal: LifecycleSignal,
    at: Timestamp,
) {
    let observation = AgentLifecycleObservation::new(Some(message.agent_id.clone()), signal);
    let mut event = EventEnvelope::agent_lifecycle(
        q.workspace_id.clone(),
        "session",
        message.kind.as_str(),
        event_name,
        &observation,
    );
    event.timestamp = at;
    q.append_event(&event).unwrap();
}

#[test]
fn stale_sent_prompt_requeues_after_receiver_starts_and_deferral_expires() {
    let q = Queue::new();
    let sent = q.sent(1);
    let window = sent.body.delivery_window();
    let sent_at = sent.last_sent_at.unwrap();
    append_receiver_lifecycle(
        &q,
        &sent,
        "rimz.agent-resumed",
        LifecycleSignal::Registered,
        sent_at,
    );
    let now = sent_at + window;
    assert_eq!(
        q.reconcile_stale_messages("session", now, 3).unwrap(),
        ReconcileReport::default()
    );
    append_receiver_lifecycle(
        &q,
        &sent,
        "SessionStart",
        LifecycleSignal::Registered,
        now + Duration::from_nanos(1),
    );
    let retry_after = q.by_id(&sent.message_id).retry_after.unwrap();
    assert_eq!(
        q.reconcile_stale_messages("session", retry_after - Duration::from_nanos(1), 3)
            .unwrap(),
        ReconcileReport::default()
    );
    assert_eq!(q.by_id(&sent.message_id).status, MessageStatus::Sent);
    assert_eq!(
        q.reconcile_stale_messages("session", retry_after, 3)
            .unwrap()
            .requeued,
        1
    );
    let message = q.by_id(&sent.message_id);
    assert_eq!(message.status, MessageStatus::Queued);
    assert_eq!(message.unconfirmed_sends, 1);
    assert_eq!(q.reason("message.queued"), "reconcile");
}

#[test]
fn stale_sent_prompt_startup_hold_ends_at_ten_windows() {
    for unconfirmed_sends in [0, 3] {
        let q = Queue::new();
        let sent = q.sent_with(1, |message| message.unconfirmed_sends = unconfirmed_sends);
        let resumed_at = sent.last_sent_at.unwrap();
        let window = sent.body.delivery_window();
        append_receiver_lifecycle(
            &q,
            &sent,
            "rimz.agent-resumed",
            LifecycleSignal::Registered,
            resumed_at,
        );
        assert_eq!(
            q.reconcile_stale_messages("session", resumed_at + window * 9, 3)
                .unwrap(),
            ReconcileReport::default()
        );
        let report = q
            .reconcile_stale_messages("session", resumed_at + window * 10, 3)
            .unwrap();
        if unconfirmed_sends == 3 {
            assert_eq!(report.timed_out, 1);
            assert_eq!(q.history()[0].status, MessageStatus::TimedOut);
            assert_eq!(q.reason("message.timed_out"), "reconcile");
        } else {
            assert_eq!(report.requeued, 1);
            assert_eq!(q.by_id(&sent.message_id).status, MessageStatus::Queued);
            assert_eq!(q.by_id(&sent.message_id).unconfirmed_sends, 1);
            assert_eq!(q.reason("message.queued"), "reconcile");
        }
    }
}

#[test]
fn argv_prompt_is_in_flight_before_spawn_and_never_retyped() {
    let mut outcomes = Vec::new();
    for confirmed in [true, false] {
        let q = Queue::new();
        let record = q.record(1).with_sender(MessageSender::System);
        let resumed_at = Timestamp::now();
        append_receiver_lifecycle(
            &q,
            &record,
            "rimz.agent-resumed",
            LifecycleSignal::Registered,
            resumed_at,
        );
        q.record_argv_prompt(&record, "session").unwrap();
        let sent = q
            .live()
            .into_iter()
            .find(|message| message.message_id == record.message_id);
        let written = sent.as_ref().map(|sent| {
            (
                sent.status,
                sent.on_argv,
                sent.pane_id.clone(),
                sent.attempts,
            )
        });
        let window = record.body.delivery_window();
        let outcome = if confirmed {
            let delivered = q
                .confirm_delivered_for_card(
                    &record.kind,
                    &record.agent_id,
                    None,
                    DeliveryAck::TurnStarted {
                        prompt: Some(&record.text),
                    },
                    "session",
                )
                .unwrap();
            delivered
                .first()
                .map(|message| (message.status, message.unconfirmed_sends, None))
        } else {
            let held = q
                .reconcile_stale_messages("session", resumed_at + window * 9, 3)
                .unwrap();
            assert_eq!(held, ReconcileReport::default());
            let report = q
                .reconcile_stale_messages("session", resumed_at + window * 10, 3)
                .unwrap();
            assert_eq!((report.timed_out, report.requeued), (1, 0));
            q.history().first().map(|message| {
                (
                    message.status,
                    message.unconfirmed_sends,
                    message.last_error.clone(),
                )
            })
        };
        let methods = q
            .methods()
            .into_iter()
            .filter(|method| method.starts_with("message."))
            .collect::<Vec<_>>();
        outcomes.push((written, outcome, methods));
    }
    let reason =
        "the provider took this prompt on its command line and did not confirm it; not typed";
    assert_eq!(
        outcomes,
        [
            (
                Some((MessageStatus::Sent, true, None, 1)),
                Some((MessageStatus::Delivered, 0, None)),
                vec![
                    "message.queued".to_owned(),
                    "message.sent".to_owned(),
                    "message.delivered".to_owned()
                ]
            ),
            (
                Some((MessageStatus::Sent, true, None, 1)),
                Some((MessageStatus::TimedOut, 0, Some(reason.to_owned()))),
                vec![
                    "message.queued".to_owned(),
                    "message.sent".to_owned(),
                    "message.timed_out".to_owned()
                ]
            ),
        ]
    );
}

#[test]
fn starting_receiver_retries_pre_resume_writes_and_times_out_commands() {
    for body in [MessageBody::Prompt, MessageBody::Command] {
        let q = Queue::new();
        let sent = q.sent_with(1, |message| message.body = body);
        let sent_at = sent.last_sent_at.unwrap();
        let resumed_at = if body == MessageBody::Prompt {
            sent_at + Duration::from_nanos(1)
        } else {
            sent_at - Duration::from_nanos(1)
        };
        append_receiver_lifecycle(
            &q,
            &sent,
            "rimz.agent-resumed",
            LifecycleSignal::Registered,
            resumed_at,
        );
        let report = q
            .reconcile_stale_messages("session", sent_at + body.delivery_window(), 3)
            .unwrap();
        if body == MessageBody::Prompt {
            assert_eq!(report.requeued, 1);
            assert_eq!(q.by_id(&sent.message_id).unconfirmed_sends, 1);
        } else {
            assert_eq!(report.timed_out, 1);
            assert_eq!(q.history()[0].status, MessageStatus::TimedOut);
            assert_eq!(q.history()[0].unconfirmed_sends, 0);
        }
    }
}

#[test]
fn correlated_turn_start_confirms_prompt_during_startup_hold() {
    let q = Queue::new();
    let sent = q.sent(1);
    let sent_at = sent.last_sent_at.unwrap();
    append_receiver_lifecycle(
        &q,
        &sent,
        "rimz.agent-resumed",
        LifecycleSignal::Registered,
        sent_at,
    );
    let now = sent_at + sent.body.delivery_window();
    assert_eq!(
        q.reconcile_stale_messages("session", now, 3).unwrap(),
        ReconcileReport::default()
    );
    append_receiver_lifecycle(
        &q,
        &sent,
        "UserPromptSubmit",
        LifecycleSignal::TurnStarted { turn_id: None },
        now + Duration::from_nanos(1),
    );
    let delivered = q
        .confirm_delivered_for_card(
            &sent.kind,
            &sent.agent_id,
            None,
            DeliveryAck::TurnStarted {
                prompt: Some(&user_message(&sent.text)),
            },
            "session",
        )
        .unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].status, MessageStatus::Delivered);
    assert_eq!(delivered[0].unconfirmed_sends, 0);
    assert_eq!(delivered[0].last_error, None);
}

#[test]
fn stale_sent_message_requeues_once_compaction_bracket_closes() {
    let q = Queue::new();
    let sent = q.sent(1);
    let now = sent.last_sent_at.expect("last sent") + sent.body.delivery_window();
    for (event_name, signal) in [
        ("SessionStart", LifecycleSignal::Registered),
        ("PreCompact", LifecycleSignal::Compacting),
        (
            "PostCompact",
            LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed: false,
                echo: false,
            },
        ),
    ] {
        let observation =
            AgentLifecycleObservation::new(Some(AgentSessionId::from("sess-1")), signal);
        q.append_event(&EventEnvelope::agent_lifecycle(
            q.workspace_id.clone(),
            "session",
            "claude",
            event_name,
            &observation,
        ))
        .unwrap();
    }

    let report = q.reconcile_stale_messages("session", now, 3).unwrap();

    assert_eq!(report.requeued, 1);
    let message = &q.live()[0];
    assert_eq!(message.status, MessageStatus::Queued);
    assert_eq!(message.unconfirmed_sends, 1);
    assert_eq!(q.reason("message.queued"), "reconcile");
}

#[test]
fn stale_sent_message_times_out_at_attempt_cap() {
    let q = Queue::new();
    let sent = q.sent_with(1, |message| message.unconfirmed_sends = 3);
    let now = sent.last_sent_at.expect("last sent") + sent.body.delivery_window();

    let report = q.reconcile_stale_messages("session", now, 3).unwrap();

    assert_eq!(report.requeued, 0);
    assert_eq!(report.timed_out, 1);
    assert!(q.live().is_empty());
    assert_eq!(q.reason("message.timed_out"), "reconcile");
}

#[test]
fn stale_sent_reconcile_preserves_cross_message_event_order() {
    let q = Queue::new();
    let first = q.sent_with(1, |message| message.unconfirmed_sends = 3);
    let second = q.sent(2);
    let now = [first, second]
        .into_iter()
        .filter_map(|message| message.sent_reconcile_deadline())
        .max()
        .expect("deadline");

    q.reconcile_stale_messages("session", now, 3).unwrap();

    let methods = q.methods();
    assert_eq!(
        methods.iter().rev().take(2).collect::<Vec<_>>(),
        ["message.queued", "message.timed_out"]
    );
}

#[test]
fn fresh_sent_message_waits_for_reconcile_deadline() {
    let q = Queue::new();
    q.sent(1);

    let report = q
        .reconcile_stale_messages("session", Timestamp::now(), 3)
        .unwrap();

    assert_eq!(report, ReconcileReport::default());
    assert_eq!(q.live()[0].status, MessageStatus::Sent);
}

#[test]
fn queue_commit_wake_includes_sent_reconcile_deadline() {
    let q = Queue::new();
    let sent = q.sent(1);
    q.queue_with(2, |scheduled| {
        scheduled.not_before = Some(sent.updated_at + Duration::from_secs(120));
    });

    let path = q.runtime_paths().message_wake_path();
    assert!(path.is_file(), "queue commit must publish its wake stamp");
    let wake: Option<Timestamp> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();

    assert_eq!(wake, sent.sent_reconcile_deadline());
}
