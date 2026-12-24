use super::*;
use crate::store::message::{HarnessNotice, sender_notice};

#[test]
fn sender_resolution_uses_live_launch_or_session_identity_then_legacy_name() {
    let mut card = agent();
    card.agent_id = "sender-session".into();
    card.launch_id = Some("sender-launch".into());
    card.prior_launch_ids = vec!["sender-prior".into()];
    card.name = Some("sender".into());
    let mut origin = sender();
    for identity in [
        Some("sender-session"),
        Some("sender-launch"),
        Some("sender-prior"),
        None,
    ] {
        if let MessageSender::Agent { agent_id, .. } = &mut origin {
            *agent_id = identity.map(Into::into);
        }
        assert_eq!(
            sender_notice::resolve_sender(&origin, std::slice::from_ref(&card))
                .map(|agent| &agent.agent_id),
            Some(&card.agent_id)
        );
    }
    for (kind, identity, name, ended) in [
        ("claude", Some("old-launch"), Some("sender"), false),
        ("codex", Some("sender-launch"), Some("sender"), false),
        ("claude", None, None, false),
        ("claude", None, Some("someone-else"), false),
        ("claude", Some("sender-session"), Some("sender"), true),
    ] {
        let mut card = card.clone();
        card.ended_at = ended.then(Timestamp::now);
        let origin = MessageSender::Agent {
            kind: AgentKind::new_unchecked(kind),
            agent_id: identity.map(Into::into),
            name: name.map(Into::into),
            profile: None,
            role: None,
            channel: None,
        };
        assert!(sender_notice::resolve_sender(&origin, &[card]).is_none());
    }
}

#[test]
fn a_name_shared_across_lanes_resolves_by_the_senders_channel() {
    let lane = |session: &str, channel: &str| {
        let mut card = agent();
        card.agent_id = session.into();
        card.name = Some("sender".into());
        crate::testkit::set_lane(&mut card, channel);
        card
    };
    let cards = [lane("docs-session", "docs"), lane("auth-session", "auth")];
    let origin = |channel: Option<&str>| MessageSender::Agent {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: None,
        name: Some("sender".into()),
        profile: None,
        role: None,
        channel: channel.map(crate::ids::LaneName::dashed),
    };
    assert_eq!(
        sender_notice::resolve_sender(&origin(Some("auth")), &cards)
            .map(|agent| agent.agent_id.as_str()),
        Some("auth-session")
    );
    assert!(sender_notice::resolve_sender(&origin(None), &cards).is_none());
    assert!(sender_notice::resolve_sender(&origin(Some("gone")), &cards).is_none());
    assert_eq!(
        sender_notice::resolve_sender(&origin(Some("gone")), &cards[..1])
            .map(|agent| agent.agent_id.as_str()),
        Some("docs-session"),
        "a name only one live card holds needs no channel"
    );
}

#[test]
fn a_provider_subagent_never_stands_in_for_its_named_sender() {
    let mut card = agent();
    card.agent_id = "sender-session".into();
    card.name = Some("sender".into());
    let mut child = card.clone();
    child.agent_id = "child-session".into();
    child.parent_agent_id = Some("sender-session".into());
    child.launch_depth = None;
    assert!(child.is_provider_subagent());
    let origin = MessageSender::Agent {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: None,
        name: Some("sender".into()),
        profile: None,
        role: None,
        channel: None,
    };
    for cards in [[child.clone(), card.clone()], [card.clone(), child.clone()]] {
        assert_eq!(
            sender_notice::resolve_sender(&origin, &cards).map(|agent| agent.agent_id.as_str()),
            Some("sender-session")
        );
    }
    assert!(sender_notice::resolve_sender(&origin, &[child]).is_none());
}

#[test]
fn sender_notice_prose_carries_evidence_without_a_blind_resend() {
    let q = Queue::new();
    let card = register_sender(&q, false);
    let mut record = q
        .record(1)
        .with_address(Some("@receiver#docs".into()))
        .with_sender(sender());
    record.status = MessageStatus::TimedOut;
    record.attempts = 3;
    record.unconfirmed_sends = 2;
    record.last_sent_at = Some(Timestamp::now());
    record.text = format!("recognize\nthis {}", "x".repeat(100));
    let text = sender_notice::for_undelivered(
        q.workspace_id.clone(),
        &record,
        Some("delivery unconfirmed"),
        std::slice::from_ref(&card),
    )
    .expect("live sender resolves")
    .text;
    assert!(!text.contains(record.message_id.as_str()), "{text}");
    for evidence in [
        format!("Message {} to", record.message_id.shown()),
        "@receiver#docs".into(),
        "timed out".into(),
        "delivery unconfirmed".into(),
        "3 claims".into(),
        "2 unconfirmed writes".into(),
        record.last_sent_at.unwrap().to_string(),
        "recognize this".into(),
        "rimz agents show @receiver#docs".into(),
    ] {
        assert!(text.contains(&evidence), "missing {evidence}: {text}");
    }
    assert!(!text.contains(&"x".repeat(81)));
    assert!(!text.contains("rimz message @"));
    let notice = sender_notice::for_still_queued(
        q.workspace_id.clone(),
        &record,
        "busy in a turn",
        Duration::from_secs(1200),
        std::slice::from_ref(&card),
    )
    .expect("live sender resolves");
    let queued = &notice.text;
    assert!(queued.contains("@receiver#docs"));
    assert!(queued.contains("20m"));
    assert!(queued.contains("busy in a turn"));
    assert!(queued.contains("stays queued"));
    assert!(queued.contains(&format!("Message {} to", record.message_id.shown())));
    assert!(queued.contains(&format!(
        "rimz message cancel {}",
        record.message_id.shown()
    )));
    assert_eq!(
        notice.sender,
        MessageSender::Harness {
            notice: HarnessNotice::MessageQueued
        }
    );
    assert_eq!(notice.body, MessageBody::Prompt);
    assert_eq!(notice.gate, DeliveryGate::Done);
}

fn register_sender(q: &Queue, ended: bool) -> AgentState {
    let kind = AgentKind::new_unchecked("claude");
    let mut observation =
        AgentLifecycleObservation::new(Some("sender-session".into()), LifecycleSignal::Registered);
    observation.agent_name = Some("sender".into());
    observation.launch.lane = Some(
        crate::ids::Lane::own(crate::ids::LaneHome::Trunk, "/repo")
            .named("sender-lane".parse().unwrap()),
    );
    q.append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
        session_name: "session",
        agent_kind: kind.clone(),
        event_name: "test",
        observation: &observation,
        spawned_subagents: &[],
    })
    .unwrap();
    if ended {
        observation.signal = LifecycleSignal::Ended;
        q.append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "session",
            agent_kind: kind,
            event_name: "test",
            observation: &observation,
            spawned_subagents: &[],
        })
        .unwrap();
    }
    q.runtime_projection(crate::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .find(|agent| agent.name.as_deref() == Some("sender"))
        .unwrap()
}

fn sender() -> MessageSender {
    MessageSender::Agent {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: Some("sender-session".into()),
        name: Some("sender".into()),
        profile: None,
        role: None,
        channel: None,
    }
}

fn assert_notice(q: &Queue, original: &MessageRecord, status: &str) -> MessageRecord {
    let live = q.live();
    assert_eq!(
        live.len(),
        1,
        "the closing commit must queue one sender notice"
    );
    let notice = &live[0];
    assert_eq!(notice.agent_id.as_str(), "sender-session");
    assert_eq!(
        notice.channel.as_ref().map(crate::ids::LaneName::as_str),
        Some("sender-lane")
    );
    assert_eq!(notice.status, MessageStatus::Queued);
    assert_eq!(
        serde_json::to_value(&notice.sender).unwrap(),
        serde_json::json!({"origin": "harness", "notice": "message_undelivered"})
    );
    assert!(notice.text.contains(&original.message_id.shown()));
    assert!(!notice.text.contains(original.message_id.as_str()));
    assert!(notice.text.contains(status));
    assert!(notice.text.contains("next"));
    assert!(notice.text.contains("rimz agents show"));
    assert!(!notice.text.contains("rimz message @"));
    assert!(notice.in_reply_to.is_empty());
    assert_eq!(notice.pane_id, None);
    assert!(!notice.automated);
    let events = q.events();
    let event = events.last().unwrap();
    assert_eq!(event.method, "message.queued");
    assert_eq!(
        event.params_value()["message_id"],
        notice.message_id.as_str()
    );
    assert!(!serde_json::to_string(event).unwrap().contains(&notice.text));
    notice.clone()
}

#[test]
fn every_undelivered_ending_queues_one_nonrecursive_notice() {
    for (status, word) in [
        (MessageStatus::Archived, "archived"),
        (MessageStatus::TimedOut, "timed out"),
        (MessageStatus::Abandoned, "abandoned"),
        (MessageStatus::Expired, "expired"),
    ] {
        let q = Queue::new();
        register_sender(&q, false);
        let original = q.queue_with(1, |record| record.sender = sender());
        q.settle(&original.message_id, status, Some("test reason"));
        let notice = assert_notice(&q, &original, word);
        assert!(notice.text.contains("test reason"));
        assert!(q.settle(&original.message_id, status, None).is_none());
        assert_eq!(q.live(), vec![notice.clone()]);
        q.settle(
            &notice.message_id,
            MessageStatus::Archived,
            Some("sender ended"),
        );
        assert!(
            q.live().is_empty(),
            "a harness notice cannot cause another notice"
        );
    }
}

#[test]
fn deliberate_or_delivered_endings_do_not_notify() {
    for status in [MessageStatus::Canceled, MessageStatus::Delivered] {
        let q = Queue::new();
        register_sender(&q, false);
        let original = q.queue_with(1, |record| record.sender = sender());
        q.settle(&original.message_id, status, None);
        assert!(q.live().is_empty());
    }
}

#[test]
fn a_send_error_the_senders_own_command_reports_does_not_notify() {
    let q = Queue::new();
    register_sender(&q, false);
    let queued = q.queue_with(1, |record| record.sender = sender());
    let claimed = q
        .claim_message_for_delivery(&queued.message_id, Timestamp::now())
        .unwrap()
        .expect("claim");
    let errored = q
        .record_send_error(&claimed, "agent is waiting on input in its pane", "session")
        .unwrap()
        .expect("held");
    assert_eq!(errored.status, MessageStatus::Errored);
    assert!(q.live().is_empty());
}

#[test]
fn nonagent_senders_do_not_notify() {
    for sender in [
        MessageSender::Human,
        MessageSender::System,
        MessageSender::Subagent {
            kind: AgentKind::new_unchecked("claude"),
            name: "sender".into(),
        },
        MessageSender::Harness {
            notice: crate::store::message::HarnessNotice::Wait,
        },
    ] {
        let q = Queue::new();
        register_sender(&q, false);
        let original = q.queue_with(1, |record| record.sender = sender);
        q.settle(&original.message_id, MessageStatus::Archived, None);
        assert!(q.live().is_empty());
    }
}

#[test]
fn a_record_an_older_binary_sent_with_a_reply_wait_notifies_its_sender() {
    let q = Queue::new();
    register_sender(&q, false);
    let original = q.queue_with(1, |record| {
        record.sender = sender();
        let mut legacy = serde_json::to_value(&*record).unwrap();
        let fields = legacy.as_object_mut().unwrap();
        fields.insert("reply_wait".to_owned(), serde_json::Value::Bool(true));
        fields.insert("reply_wait_lease".to_owned(), "0123abcd".into());
        *record = serde_json::from_value(legacy).unwrap();
    });
    assert!(original.wants_queued_notice());
    q.settle(&original.message_id, MessageStatus::Archived, None);
    assert_notice(&q, &original, "archived");
}

#[test]
fn absent_or_ended_sender_has_nobody_to_notify() {
    for ended in [None, Some(true)] {
        let q = Queue::new();
        if let Some(ended) = ended {
            register_sender(&q, ended);
        }
        let original = q.queue_with(1, |record| record.sender = sender());
        q.settle(&original.message_id, MessageStatus::Archived, None);
        assert!(q.live().is_empty());
    }
}

#[test]
fn orphan_archival_queues_sender_notice() {
    let q = Queue::new();
    register_sender(&q, false);
    let original = q.queue_with(1, |record| record.sender = sender());
    assert_eq!(q.archive_orphan_messages("session").unwrap(), 1);
    assert!(
        assert_notice(&q, &original, "archived")
            .text
            .contains("receiver ended")
    );
}

#[test]
fn unconfirmed_send_cap_queues_sender_notice() {
    let q = Queue::new();
    register_sender(&q, false);
    let original = q.sent_with(1, |record| record.sender = sender());
    let report = q
        .reconcile_stale_messages(
            "session",
            Timestamp::now() + original.body.delivery_window() + Duration::from_secs(1),
            0,
        )
        .unwrap();
    assert_eq!(report.timed_out, 1);
    assert_notice(&q, &original, "timed out");
}

#[test]
fn queued_notice_stamp_survives_queue_and_history_codecs() {
    let q = Queue::new();
    let mut json = serde_json::to_value(q.record(1)).unwrap();
    let stamp = Timestamp::now();
    json["queued_notice_at"] = serde_json::to_value(stamp).unwrap();
    let record: MessageRecord = serde_json::from_value(json).unwrap();
    q.queue_message(&record, "session").unwrap();
    assert_eq!(
        serde_json::to_value(q.by_id(&record.message_id)).unwrap()["queued_notice_at"],
        serde_json::to_value(stamp).unwrap()
    );
    q.settle(&record.message_id, MessageStatus::Archived, None);
    assert_eq!(
        serde_json::to_value(&q.history()[0]).unwrap()["queued_notice_at"],
        serde_json::to_value(stamp).unwrap()
    );
    let requeued = MessageRecord::requeue_from(&q.history()[0]);
    assert!(
        serde_json::to_value(requeued)
            .unwrap()
            .get("queued_notice_at")
            .is_none()
    );
    assert!(
        serde_json::to_value(q.record(2))
            .unwrap()
            .get("queued_notice_at")
            .is_none()
    );
}

#[test]
fn queued_notice_stamp_and_record_commit_once() {
    let q = Queue::new();
    let card = register_sender(&q, false);
    let original = q.queue_with(1, |record| record.sender = sender());
    let notice = sender_notice::for_still_queued(
        q.workspace_id.clone(),
        &original,
        "still queued",
        Duration::from_secs(60),
        std::slice::from_ref(&card),
    )
    .expect("live sender resolves");
    assert_eq!(q.by_id(&original.message_id).queued_notice_at, None);
    assert!(
        q.queue_still_queued_notice(&original.message_id, &notice, "session")
            .unwrap()
    );
    let stamped = q.by_id(&original.message_id);
    assert!(stamped.queued_notice_at.is_some());
    assert_eq!(q.by_id(&notice.message_id), notice);
    assert_eq!(q.count("message.queued"), 2);
    let events = serde_json::to_value(q.events()).unwrap();
    let duplicate = sender_notice::for_still_queued(
        q.workspace_id.clone(),
        &original,
        "duplicate",
        Duration::from_secs(60),
        std::slice::from_ref(&card),
    )
    .expect("live sender resolves");
    assert!(
        !q.queue_still_queued_notice(&original.message_id, &duplicate, "session")
            .unwrap()
    );
    assert_eq!(q.by_id(&original.message_id), stamped);
    assert_eq!(q.live().len(), 2);
    assert_eq!(serde_json::to_value(q.events()).unwrap(), events);
}

#[test]
fn queued_notice_refuses_a_claimed_sent_or_terminal_record() {
    for status in [
        MessageStatus::Claimed,
        MessageStatus::Sent,
        MessageStatus::Delivered,
    ] {
        let q = Queue::new();
        let card = register_sender(&q, false);
        let record = q.queue_with(1, |record| {
            record.sender = sender();
            if !status.is_terminal() {
                record.status = status;
            }
        });
        if status.is_terminal() {
            q.settle(&record.message_id, status, None);
        }
        let notice = sender_notice::for_still_queued(
            q.workspace_id.clone(),
            &record,
            "not queued",
            Duration::from_secs(60),
            std::slice::from_ref(&card),
        )
        .expect("live sender resolves");
        let live = q.live();
        let events = serde_json::to_value(q.events()).unwrap();
        assert!(
            !q.queue_still_queued_notice(&record.message_id, &notice, "session")
                .unwrap()
        );
        assert_eq!(q.live(), live);
        assert_eq!(serde_json::to_value(q.events()).unwrap(), events);
    }
}

#[test]
fn an_unmet_after_on_an_ended_agent_archives_and_tells_its_sender() {
    let q = Queue::new();
    register_sender(&q, false);
    let watched = AgentState::stub("claude", "sess-planner", AgentStatus::Running);
    let after = |met_at| crate::store::message::AfterCondition {
        kind: watched.kind.clone(),
        agent_id: watched.agent_id.clone(),
        agent_name: Some("planner".to_owned()),
        launch_id: None,
        address: "@planner".to_owned(),
        met_at,
    };
    let original = q.queue_with(1, |record| {
        record.sender = sender();
        record.after = vec![after(None)];
    });

    let archived = q
        .archive_messages_watching_card(
            AgentCardRef::new(&watched.kind, &watched.agent_id, Some("planner")),
            None,
            "session",
        )
        .unwrap();

    assert_eq!(archived, 1);
    let history = q.history();
    let record = history
        .iter()
        .find(|message| message.message_id == original.message_id)
        .expect("archived into history");
    assert_eq!(
        (record.status, record.last_error.as_deref()),
        (
            MessageStatus::Archived,
            Some("watched agent @planner ended before it finished its queued work")
        )
    );
    assert_notice(&q, &original, "archived");
}

#[test]
fn announced_stamp_commits_once_and_only_on_queued_records() {
    let q = Queue::new();
    let older = q.queue_with(1, |record| {
        record.announced_at = Some(Timestamp::now() - jiff::SignedDuration::from_secs(60));
    });
    let fresh = q.queue_with(2, |_| {});
    let claimed = q.queue_with(3, |record| record.status = MessageStatus::Claimed);
    let not_due = q.queue_with(4, |record| {
        record.not_before = Some(Timestamp::now() + jiff::SignedDuration::from_secs(3600));
    });
    let since = Timestamp::now() - jiff::SignedDuration::from_secs(1);
    let events = serde_json::to_value(q.events()).unwrap();

    let announced = q.queue_announced(&agent(), since, "session").unwrap();
    assert_eq!(announced.len(), 1, "{announced:?}");
    assert_eq!(announced[0].message_id, fresh.message_id);
    let stamped = q.by_id(&fresh.message_id);
    let stamp = stamped.announced_at.expect("fresh record stamped");
    assert!(stamp >= since);
    assert_eq!(stamped.updated_at, fresh.updated_at);
    assert_eq!(q.by_id(&older.message_id), older);
    assert_eq!(q.by_id(&claimed.message_id).announced_at, None);
    assert_eq!(
        q.by_id(&not_due.message_id),
        not_due,
        "a record not yet due"
    );
    assert_eq!(serde_json::to_value(q.events()).unwrap(), events);

    let live = q.live();
    let again = q.queue_announced(&agent(), since, "session").unwrap();
    assert_eq!(again, vec![stamped]);
    assert_eq!(q.live(), live);
    assert_eq!(serde_json::to_value(q.events()).unwrap(), events);
}

#[test]
fn archived_and_expired_notices_use_records_last_error_over_close_reason() {
    let q = Queue::new();
    let card = register_sender(&q, false);
    for status in [MessageStatus::Archived, MessageStatus::Expired] {
        let mut with_error = q.record(1).with_sender(sender());
        with_error.status = status;
        with_error.last_error = Some("record error".into());
        let text = sender_notice::for_undelivered(
            q.workspace_id.clone(),
            &with_error,
            Some("caller reason"),
            std::slice::from_ref(&card),
        )
        .expect("live sender resolves")
        .text;
        assert!(
            text.contains("Reason: record error\n"),
            "{status:?}: {text}"
        );
        assert!(!text.contains("caller reason"), "{status:?}: {text}");

        let mut without_error = q.record(2).with_sender(sender());
        without_error.status = status;
        without_error.last_error = None;
        let text = sender_notice::for_undelivered(
            q.workspace_id.clone(),
            &without_error,
            Some("caller reason"),
            std::slice::from_ref(&card),
        )
        .expect("live sender resolves")
        .text;
        assert!(!text.contains("Reason:"), "{status:?}: {text}");
        assert!(!text.contains("caller reason"), "{status:?}: {text}");
    }
    for status in [MessageStatus::TimedOut, MessageStatus::Abandoned] {
        let mut record = q.record(3).with_sender(sender());
        record.status = status;
        record.last_error = Some("record error".into());
        let text = sender_notice::for_undelivered(
            q.workspace_id.clone(),
            &record,
            Some("caller reason"),
            std::slice::from_ref(&card),
        )
        .expect("live sender resolves")
        .text;
        assert!(
            text.contains("Reason: caller reason\n"),
            "{status:?}: {text}"
        );
        assert!(!text.contains("record error"), "{status:?}: {text}");
    }
}
