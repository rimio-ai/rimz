use super::*;

fn wrap_up(q: &Queue) -> MessageRecord {
    let mut encoded = serde_json::to_value(
        q.record(1)
            .with_sender(MessageSender::System)
            .with_automated(true)
            .with_pane_id(PaneId::from_parts(MuxName::Tmux, "%1")),
    )
    .unwrap();
    encoded["soft_compact"] = serde_json::json!("wrap_up");
    encoded["gate"] = serde_json::json!("any");
    serde_json::from_value(encoded).unwrap()
}

fn sent_wrap_up(q: &Queue) -> MessageRecord {
    let record = wrap_up(q);
    q.queue_message(&record, "session").unwrap();
    q.record_sent_message(&record, "session").unwrap().unwrap()
}

fn observe(q: &Queue, signal: LifecycleSignal, at: Timestamp) {
    let mut event = EventEnvelope::agent_lifecycle(
        q.workspace_id.clone(),
        "session",
        "claude",
        "test.lifecycle",
        &AgentLifecycleObservation::new(Some("sess-1".into()), signal),
    );
    event.timestamp = at;
    q.append_event(&event).unwrap();
}

#[test]
fn boundary_claim_skips_wrap_up_but_steer_can_claim_it() {
    let q = Queue::new();
    let wrap_up = wrap_up(&q);
    q.queue_message(&wrap_up, "session").unwrap();
    let next = q.queue(2);
    let now = Timestamp::now();
    let boundary = q
        .claim_delivery_batch(&wrap_up.message_id, AgentStatus::Idle, now)
        .unwrap();
    let next_batch = q
        .claim_delivery_batch(&next.message_id, AgentStatus::Idle, now)
        .unwrap();
    let steer = q.claim_message_for_steer(&wrap_up.message_id, now).unwrap();
    assert_eq!(
        (
            boundary.map(|batch| batch
                .into_iter()
                .map(|message| message.message_id)
                .collect::<Vec<_>>()),
            next_batch.map(|batch| batch
                .into_iter()
                .map(|message| message.message_id)
                .collect::<Vec<_>>()),
            steer.map(|message| message.message_id),
        ),
        (None, Some(vec![next.message_id]), Some(wrap_up.message_id))
    );
}

#[test]
fn reconcile_preserves_wrap_up_senders_until_the_claim_ttl() {
    let outcomes = [false, true].map(|claimed| {
        let q = Queue::new();
        let record = wrap_up(&q);
        q.queue_message(&record, "session").unwrap();
        if claimed {
            q.claim_message_for_steer(
                &record.message_id,
                record.updated_at + Duration::from_secs(10),
            )
            .unwrap()
            .unwrap();
        }
        let active = q.by_id(&record.message_id);
        let active_at = active.last_attempt_at.unwrap_or(active.updated_at);
        let deadline = active_at + CLAIM_TTL;
        for now in [active_at, deadline - Duration::from_nanos(1)] {
            assert_eq!(
                q.reconcile_stale_messages("session", now, 3).unwrap(),
                ReconcileReport::default()
            );
            assert_eq!(q.live(), vec![active.clone()], "live sender: {claimed}");
            assert!(q.history().is_empty());
        }
        let report = q.reconcile_stale_messages("session", deadline, 3).unwrap();
        let history = q.history();
        (
            q.live().len(),
            history.first().map(|message| message.status),
            q.count("message.canceled"),
            report.requeued,
        )
    });
    assert_eq!(outcomes, [(0, Some(MessageStatus::Canceled), 1, 0); 2]);
}

#[test]
fn reconcile_settles_sent_wrap_up_from_turn_end_without_a_resend() {
    let outcomes = [Some(-1), Some(0), Some(1), None].map(|ended_after_send| {
        let q = Queue::new();
        let sent = sent_wrap_up(&q);
        let sent_at = sent.last_sent_at.unwrap();
        if let Some(offset) = ended_after_send {
            observe(
                &q,
                LifecycleSignal::Registered,
                sent_at - Duration::from_secs(3),
            );
            observe(
                &q,
                LifecycleSignal::TurnStarted { turn_id: None },
                sent_at - Duration::from_secs(2),
            );
            observe(
                &q,
                LifecycleSignal::TurnEnded {
                    errored: false,
                    parked_on_background: false,
                    turn_id: None,
                },
                sent_at + jiff::SignedDuration::from_secs(offset),
            );
        }
        let report = q
            .reconcile_stale_messages("session", sent_at + sent.body.delivery_window(), 3)
            .unwrap();
        let history = q.history();
        (
            q.live().len(),
            history.first().map(|message| message.status),
            history.first().map(|message| message.unconfirmed_sends),
            report.requeued,
            report.timed_out,
            q.count("message.queued"),
        )
    });
    assert_eq!(
        outcomes,
        [
            (0, Some(MessageStatus::TimedOut), Some(0), 0, 1, 1),
            (0, Some(MessageStatus::Delivered), Some(0), 0, 0, 1),
            (0, Some(MessageStatus::Delivered), Some(0), 0, 0, 1),
            (0, Some(MessageStatus::TimedOut), Some(0), 0, 1, 1),
        ]
    );
}

#[test]
fn reconcile_holds_wrap_up_silently_until_the_open_turn_ends() {
    let q = Queue::new();
    let sent = sent_wrap_up(&q);
    let sent_at = sent.last_sent_at.unwrap();
    observe(
        &q,
        LifecycleSignal::Registered,
        sent_at - Duration::from_secs(2),
    );
    observe(
        &q,
        LifecycleSignal::TurnStarted { turn_id: None },
        sent_at - Duration::from_secs(1),
    );
    let methods = q.methods();
    let deadline = sent_at + sent.body.delivery_window();
    let report = q.reconcile_stale_messages("session", deadline, 0).unwrap();
    let held = q.live().first().map(|held| {
        (
            held.status,
            held.unconfirmed_sends,
            held.attempts,
            held.last_error.clone(),
            held.retry_after,
        )
    });
    assert_eq!(
        (report, held, q.methods()),
        (
            ReconcileReport::default(),
            Some((
                MessageStatus::Sent,
                0,
                sent.attempts,
                None,
                Some(deadline + sent.body.delivery_window())
            )),
            methods
        )
    );
    observe(
        &q,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
        deadline + Duration::from_nanos(1),
    );
    q.reconcile_stale_messages("session", deadline + sent.body.delivery_window(), 0)
        .unwrap();
    assert_eq!(q.history()[0].status, MessageStatus::Delivered);
    assert!(q.live().is_empty());
}

#[test]
fn acknowledgement_confirms_a_tagged_wrap_up() {
    let q = Queue::new();
    let sent = sent_wrap_up(&q);
    let delivered = q
        .confirm_delivered_for_card(
            &sent.kind,
            &sent.agent_id,
            None,
            DeliveryAck::TurnStarted {
                prompt: Some(&sent.text),
            },
            "session",
        )
        .unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].status, MessageStatus::Delivered);
    assert_eq!(
        serde_json::to_value(&delivered[0]).unwrap()["soft_compact"],
        "wrap_up"
    );
    assert_eq!(q.count("message.delivered"), 1);
}

#[test]
fn a_timed_out_command_withdraws_the_continue_owed_past_its_stop() {
    let outcomes = [false, true].map(|past_stop| {
        let q = Queue::new();
        let command = q.record(1).with_body(MessageBody::Command);
        q.queue_message(&command, "session").unwrap();
        let tail = q.queue_with(2, |tail| {
            tail.soft_compact = Some(SoftCompactStep::Continue);
            tail.follows_command = Some(command.message_id.clone());
            tail.past_stop = past_stop;
        });
        let sent = q.record_sent_message(&command, "session").unwrap().unwrap();
        let deadline = sent.last_sent_at.unwrap() + sent.body.delivery_window();
        let report = q.reconcile_stale_messages("session", deadline, 3).unwrap();
        let status = |id: &MessageId| {
            q.live()
                .into_iter()
                .chain(q.history())
                .find(|message| message.message_id == *id)
                .map(|message| message.status)
        };
        (
            report.timed_out,
            status(&command.message_id),
            status(&tail.message_id),
        )
    });
    assert_eq!(
        outcomes,
        [
            (
                1,
                Some(MessageStatus::TimedOut),
                Some(MessageStatus::Queued)
            ),
            (
                1,
                Some(MessageStatus::TimedOut),
                Some(MessageStatus::Canceled)
            ),
        ]
    );
}

#[test]
fn join_queued_command_logs_cancel_before_queued_tail() {
    let q = Queue::new();
    let command = q.queue_with(1, |record| record.body = MessageBody::Command);
    let old_follower = q.queue_with(2, |record| {
        record.soft_compact = Some(SoftCompactStep::Continue);
        record.follows_command = Some(command.message_id.clone());
        record.past_stop = false;
    });
    let mut replacement = q.record(3);
    replacement.soft_compact = Some(SoftCompactStep::Continue);
    replacement.follows_command = Some(command.message_id.clone());
    replacement.past_stop = true;
    let events_before = q.events().len();

    let outcome = q
        .join_queued_command(&command.message_id, Some(&replacement), "session")
        .unwrap();

    assert!(
        matches!(outcome, Some((true, Some(ref replaced))) if replaced.message_id == old_follower.message_id),
        "{outcome:?}"
    );
    let new_follower = q
        .live()
        .into_iter()
        .find(|record| record.follows_command.as_ref() == Some(&command.message_id))
        .expect("replacement follower queued");
    assert_eq!(
        q.message_event_log()[events_before..],
        [
            (
                "message.canceled".to_owned(),
                old_follower.message_id.to_string(),
                Some("replaced by a continue owed past the stop that ends the turn now".to_owned(),),
            ),
            (
                "message.queued".to_owned(),
                new_follower.message_id.to_string(),
                None,
            ),
        ]
    );

    let fresh = Queue::new();
    let command = fresh.queue_with(1, |record| record.body = MessageBody::Command);
    let mut tail = fresh.record(2);
    tail.soft_compact = Some(SoftCompactStep::Continue);
    tail.follows_command = Some(command.message_id.clone());
    let events_before = fresh.events().len();
    assert_eq!(
        fresh
            .join_queued_command(&command.message_id, Some(&tail), "session")
            .unwrap(),
        Some((true, None))
    );
    let queued_tail = fresh
        .live()
        .into_iter()
        .find(|record| record.follows_command.as_ref() == Some(&command.message_id))
        .expect("joined tail queued");
    assert_eq!(
        fresh.message_event_log()[events_before..],
        [(
            "message.queued".to_owned(),
            queued_tail.message_id.to_string(),
            None,
        )]
    );
}

#[test]
fn soften_untyped_command_logs_hold_release_withdrawal_and_restore_in_order() {
    let q = Queue::new();
    let command = q.queue_with(1, |record| {
        record.body = MessageBody::Command;
        record.typing_hold = Some(TypingHold {
            until: Timestamp::now() + Duration::from_secs(30),
            replay: Some(TypingHoldReplay::Interrupt),
            force: true,
        });
    });
    let owed = q.queue_with(2, |record| {
        record.soft_compact = Some(SoftCompactStep::Continue);
        record.follows_command = Some(command.message_id.clone());
        record.past_stop = true;
    });
    let mut restore = q.record(3);
    restore.soft_compact = Some(SoftCompactStep::Continue);
    restore.follows_command = Some(command.message_id.clone());
    restore.past_stop = false;
    let events_before = q.events().len();

    assert!(
        q.soften_untyped_command(&command.message_id, false, Some(&restore), "session")
            .unwrap()
    );

    let restored = q
        .live()
        .into_iter()
        .find(|record| record.follows_command.as_ref() == Some(&command.message_id))
        .expect("restored follower queued");
    assert_eq!(
        q.message_event_log()[events_before..],
        [
            (
                "message.queued".to_owned(),
                command.message_id.to_string(),
                Some("not typed at once; waits for the turn boundary".to_owned()),
            ),
            (
                "message.canceled".to_owned(),
                owed.message_id.to_string(),
                Some(format!(
                    "compaction {} was not typed at once",
                    command.message_id
                )),
            ),
            (
                "message.queued".to_owned(),
                restored.message_id.to_string(),
                None,
            ),
        ]
    );
}

#[test]
fn join_queued_command_clears_expiry_on_automatic_command() {
    let q = Queue::new();
    let command = q.queue_with(1, |record| {
        record.body = MessageBody::Command;
        record.sender = MessageSender::System;
        record.automated = true;
    });
    assert!(command.expires_at().is_some());

    assert_eq!(
        q.join_queued_command(&command.message_id, None, "session")
            .unwrap(),
        Some((false, None))
    );
    let joined = q.by_id(&command.message_id);
    assert!(!joined.automated);
    assert_eq!(joined.expires_at(), None);
    let report = q
        .reconcile_stale_messages(
            "session",
            command.enqueued_at + crate::store::message::command_validity(),
            3,
        )
        .unwrap();
    assert_eq!(report.expired, 0);
    assert_eq!(q.by_id(&command.message_id).status, MessageStatus::Queued);

    let with_follower = Queue::new();
    let command = with_follower.queue_with(1, |record| {
        record.body = MessageBody::Command;
        record.sender = MessageSender::System;
        record.automated = true;
    });
    with_follower.queue_with(2, |record| {
        record.soft_compact = Some(SoftCompactStep::Continue);
        record.follows_command = Some(command.message_id.clone());
        record.past_stop = false;
    });
    let mut tail = with_follower.record(3);
    tail.soft_compact = Some(SoftCompactStep::Continue);
    tail.follows_command = Some(command.message_id.clone());
    tail.past_stop = false;

    assert_eq!(
        with_follower
            .join_queued_command(&command.message_id, Some(&tail), "session")
            .unwrap(),
        Some((true, None))
    );
    let joined = with_follower.by_id(&command.message_id);
    assert!(!joined.automated);
    assert_eq!(joined.expires_at(), None);
}

#[test]
fn join_queued_command_rejects_expired_automatic_command() {
    let q = Queue::new();
    let command = q.queue_with(1, |record| {
        record.body = MessageBody::Command;
        record.sender = MessageSender::System;
        record.automated = true;
        record.enqueued_at =
            Timestamp::now() - crate::store::message::command_validity() - Duration::from_secs(1);
    });
    assert!(command.expired(Timestamp::now()));

    assert_eq!(
        q.join_queued_command(&command.message_id, None, "session")
            .unwrap(),
        None
    );
}
