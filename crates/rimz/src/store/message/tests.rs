use std::time::Duration;

use jiff::Timestamp;

use super::*;
use crate::agents::context::reading::{ContextReading, Occupancy, OccupancyMeasure};
use crate::agents::{AgentState, AgentStatus};
use crate::ids::{AgentKind, MessageId, MuxName, PaneId, WorkspaceId};

#[test]
fn typing_hold_round_trips_boundary_and_live_replay() {
    let record = delivery_message(1, &agent("receiver", None), DeliveryGate::Any, None);
    let outcomes = [None, Some("steer"), Some("interrupt")].map(|replay| {
        let mut value = serde_json::to_value(&record).unwrap();
        value["typing_hold"] = serde_json::json!({"until": "2026-01-01T00:00:00Z"});
        if let Some(replay) = replay {
            value["typing_hold"]["replay"] = serde_json::json!(replay);
        }
        let decoded: MessageRecord = serde_json::from_value(value.clone()).unwrap();
        serde_json::to_value(decoded).unwrap() == value
    });
    assert_eq!(outcomes, [true; 3]);
    let mut forced = serde_json::to_value(&record).unwrap();
    forced["typing_hold"] = serde_json::json!({
        "until": "2026-01-01T00:00:00Z", "replay": "steer", "force": true,
    });
    let decoded: MessageRecord = serde_json::from_value(forced.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), forced);
}

#[test]
fn typing_hold_on_a_non_head_replay_arms_its_own_wake() {
    let now = Timestamp::from_second(1_000).unwrap();
    let receiver = agent("receiver", None);
    let mut head = delivery_message(1, &receiver, DeliveryGate::Any, None);
    head.retry_after = Some(now + Duration::from_secs(90));
    let follower = delivery_message(2, &receiver, DeliveryGate::Any, None);
    let mut value = serde_json::to_value(follower).unwrap();
    let until = now + Duration::from_secs(10);
    value["typing_hold"] = serde_json::json!({"until": until, "replay": "steer"});
    let follower: MessageRecord = serde_json::from_value(value).unwrap();
    let follower_wake = queue_wake_deadline(&[head, follower.clone()], now);
    let head_wake = queue_wake_deadline(std::slice::from_ref(&follower), now);
    let mut resume = follower;
    resume.gate = DeliveryGate::Resume;
    let resume_wake = queue_wake_deadline(&[resume], now);
    assert_eq!([follower_wake, head_wake, resume_wake], [Some(until); 3]);
}

#[test]
fn expired_typing_hold_does_not_mask_another_records_later_wake() {
    let now = Timestamp::from_second(1_000).unwrap();
    let receiver = agent("receiver", None);
    let mut head = delivery_message(1, &receiver, DeliveryGate::Any, None);
    head.retry_after = Some(now + Duration::from_secs(90));
    let mut follower = delivery_message(2, &receiver, DeliveryGate::Any, None);
    follower.retry_after = Some(now);
    let mut scheduled = delivery_message(3, &agent("other", None), DeliveryGate::Any, None);
    let later = now + Duration::from_secs(10);
    scheduled.not_before = Some(later);
    let observed = [0, 1].map(|held| {
        let mut pending = [head.clone(), follower.clone(), scheduled.clone()];
        pending[held].typing_hold = Some(TypingHold {
            until: now,
            replay: None,
            force: false,
        });
        queue_wake_deadline(&pending, now)
    });
    assert_eq!(observed, [Some(later); 2]);
}

#[test]
fn expired_replay_and_resume_holds_arm_their_moved_retry_deadlines() {
    let now = Timestamp::from_second(1_000).unwrap();
    let receiver = agent("receiver", None);
    let mut head = delivery_message(1, &receiver, DeliveryGate::Any, None);
    head.retry_after = Some(now + Duration::from_secs(90));
    let retry = now + Duration::from_secs(30);
    let until = now - Duration::from_secs(5);
    let observed = [
        (DeliveryGate::Any, Some(retry)),
        (DeliveryGate::Resume, Some(retry)),
        (DeliveryGate::Any, None),
        (DeliveryGate::Resume, None),
    ]
    .map(|(gate, retry_after)| {
        let mut held = delivery_message(2, &receiver, gate, None);
        held.typing_hold = Some(TypingHold {
            until,
            replay: (gate != DeliveryGate::Resume).then_some(TypingHoldReplay::Steer),
            force: false,
        });
        held.retry_after = retry_after;
        queue_wake_deadline(&[head.clone(), held], now)
    });
    assert_eq!(
        observed,
        [Some(retry), Some(retry), Some(until), Some(until)]
    );
}

#[test]
fn typing_hold_stops_a_boundary_batch_at_each_held_member() {
    let now = Timestamp::from_second(1_000).unwrap();
    let receiver = agent("receiver", None);
    let records = [1, 2, 3].map(|id| delivery_message(id, &receiver, DeliveryGate::Any, None));
    let observed = [(0, false), (1, false), (0, true)].map(|(index, forced_keepalive)| {
        let mut records = records.clone();
        records[index].typing_hold = Some(TypingHold {
            until: now + Duration::from_secs(30),
            replay: None,
            force: false,
        });
        records[index].forced_keepalive = forced_keepalive;
        delivery_batch_indices(&records, &records[0].message_id, AgentStatus::Idle, now)
    });
    assert_eq!(
        observed,
        [None, Some(vec![0]), Some(vec![0])],
        "a forced keepalive claims past its stored hold, and alone"
    );
    let mut forced = records.clone();
    forced[0].forced_keepalive = true;
    assert_eq!(
        delivery_batch_indices(&forced, &forced[0].message_id, AgentStatus::Idle, now),
        Some(vec![0]),
        "no follower rides a forced keepalive past the hold"
    );
}

#[test]
fn idle_compaction_lapses_only_for_a_later_turn_on_its_card() {
    let at = Some(Timestamp::from_second(1_000).unwrap());
    let later = at.map(|at| at + Duration::from_secs(1));
    let receiver = agent("receiver", None);
    let record =
        delivery_message(1, &receiver, DeliveryGate::Done, None).with_body(MessageBody::Command);
    let cases = [
        (None, later, later, false, MessageStatus::Queued, false),
        (at, at, at, false, MessageStatus::Queued, false),
        (at, later, at, false, MessageStatus::Queued, true),
        (at, later, at, false, MessageStatus::Claimed, true),
        (at, None, None, false, MessageStatus::Queued, false),
        (at, at, later, false, MessageStatus::Queued, true),
        (at, None, later, false, MessageStatus::Queued, true),
        (later, later, at, false, MessageStatus::Queued, false),
        (at, later, at, true, MessageStatus::Queued, false),
        (at, later, at, false, MessageStatus::Sent, false),
        (at, later, at, false, MessageStatus::Canceled, false),
        (at, later, at, false, MessageStatus::Delivered, false),
    ];
    let actual = cases.map(|(idle_since, started, ended, other_card, status, _)| {
        let mut record = record.clone();
        record.idle_since = idle_since;
        record.status = status;
        let mut row = if other_card {
            agent("other", None)
        } else {
            receiver.clone()
        };
        row.turn_started_at = started;
        row.turn_ended_at = ended;
        row.pinged_at = later;
        record.idle_compaction_lapsed(&row)
    });
    assert_eq!(actual, cases.map(|(_, _, _, _, _, expected)| expected));
}

#[test]
fn soft_compact_tags_round_trip_through_records_events_and_requeue() {
    use crate::store::event::MessageEventPayload;

    let record = delivery_message(1, &agent("receiver", None), DeliveryGate::Any, None);
    let outcomes = ["wrap_up", "continue"].map(|tag| {
        let mut encoded = serde_json::to_value(&record).unwrap();
        encoded["soft_compact"] = serde_json::json!(tag);
        let tagged: MessageRecord = serde_json::from_value(encoded.clone()).unwrap();
        let event = MessageEventPayload::from_record(&tagged, None);
        let event_bytes = serde_json::to_vec(&event).unwrap();
        let decoded_event: MessageEventPayload = serde_json::from_slice(&event_bytes).unwrap();
        (
            serde_json::to_value(&tagged).unwrap(),
            serde_json::to_value(decoded_event).unwrap()["soft_compact"].clone(),
            serde_json::to_value(MessageRecord::requeue_from(&tagged)).unwrap()["soft_compact"]
                .clone(),
        )
    });
    let expected = ["wrap_up", "continue"].map(|tag| {
        let mut encoded = serde_json::to_value(&record).unwrap();
        encoded["soft_compact"] = serde_json::json!(tag);
        (encoded, serde_json::json!(tag), serde_json::json!(tag))
    });
    assert_eq!(outcomes, expected);
}

#[test]
fn wrap_up_wakes_only_when_its_unclaimed_or_claimed_lease_expires() {
    let now = Timestamp::from_second(1_000).unwrap();
    let mut record = delivery_message(1, &agent("receiver", None), DeliveryGate::Any, None);
    record.soft_compact = Some(SoftCompactStep::WrapUp);
    record.updated_at = now;
    for status in [MessageStatus::Queued, MessageStatus::Claimed] {
        record.status = status;
        record.last_attempt_at =
            (status == MessageStatus::Claimed).then_some(now + Duration::from_secs(10));
        let deadline = record.last_attempt_at.unwrap_or(now) + CLAIM_TTL;
        assert_eq!(record.wake_deadline(now), Some(deadline), "{status:?}");
        assert_eq!(queue_wake_deadline(&[record.clone()], now), Some(deadline));
    }
}

#[test]
fn untagged_message_keeps_legacy_bytes_and_the_constant_enter_key() {
    let workspace = WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-message"));
    let legacy = format!(
        concat!(
            "{{\"message_id\":\"msg_0000000000000001\",\"workspace_id\":\"{workspace}\",",
            "\"kind\":\"claude\",\"agent_id\":\"receiver\",\"sender\":{{\"origin\":\"human\"}},",
            "\"body\":\"prompt\",\"text\":\"next\",\"enter\":true,\"gate\":\"done\",",
            "\"force\":false,\"status\":\"queued\",\"enqueued_at\":\"2025-01-01T00:00:00Z\",",
            "\"updated_at\":\"2025-01-01T00:00:00Z\",\"attempts\":0,\"unconfirmed_sends\":0}}"
        ),
        workspace = workspace,
    );
    let record: MessageRecord = serde_json::from_str(&legacy).unwrap();
    assert_eq!(serde_json::to_string(&record).unwrap(), legacy);
    let unsubmitted: MessageRecord =
        serde_json::from_str(&legacy.replace("\"enter\":true", "\"enter\":false")).unwrap();
    assert_eq!(serde_json::to_string(&unsubmitted).unwrap(), legacy);

    #[derive(serde::Deserialize)]
    struct BeforeEnterRetired {
        text: String,
        enter: bool,
        gate: DeliveryGate,
    }
    let fresh = delivery_message(2, &agent("receiver", None), DeliveryGate::Any, None);
    let old: BeforeEnterRetired =
        serde_json::from_str(&serde_json::to_string(&fresh).unwrap()).unwrap();
    assert_eq!(
        (old.text, old.enter, old.gate),
        (fresh.text, true, DeliveryGate::Any)
    );
    let event = crate::store::event::MessageEventPayload::from_record(&record, None);
    assert!(
        serde_json::to_value(event)
            .unwrap()
            .get("soft_compact")
            .is_none()
    );
}

#[test]
fn soft_compact_wrap_up_never_enters_or_holds_the_boundary_fifo() {
    let now = Timestamp::now();
    let receiver = agent("receiver", Some("coder"));
    let tagged = |id, status| {
        let mut message = delivery_message(id, &receiver, DeliveryGate::Any, None);
        message.status = status;
        message.last_attempt_at = Some(now);
        message.last_sent_at = Some(now);
        let mut encoded = serde_json::to_value(message).unwrap();
        encoded["soft_compact"] = serde_json::json!("wrap_up");
        serde_json::from_value::<MessageRecord>(encoded).unwrap()
    };
    let statuses = [
        MessageStatus::Queued,
        MessageStatus::Claimed,
        MessageStatus::Sent,
    ];
    let outcomes = statuses.map(|status| {
        let live = [
            tagged(1, status),
            delivery_message(2, &receiver, DeliveryGate::Done, None),
            tagged(3, MessageStatus::Queued),
            delivery_message(4, &receiver, DeliveryGate::Done, None),
        ];
        (
            live[0].is_deliverable(now),
            queue_head(
                live.iter(),
                AgentCardRef::new(&receiver.kind, &receiver.agent_id, Some("coder")),
                now,
            )
            .map(|message| message.message_id.clone()),
            in_flight_claim(
                live.iter(),
                AgentCardRef::new(&receiver.kind, &receiver.agent_id, Some("coder")),
                now,
            )
            .is_some(),
            older_ready_blocker(live.iter(), &live[1], now).is_some(),
            delivery_batch_indices(&live, &live[1].message_id, AgentStatus::Idle, now),
            delivery_batch_indices(&live, &live[0].message_id, AgentStatus::Idle, now),
        )
    });
    assert_eq!(
        outcomes,
        statuses.map(|_| (
            false,
            Some(message_id(2)),
            false,
            false,
            Some(vec![1, 3]),
            None
        ))
    );
}

#[test]
fn about_run_codec_is_optional_and_requeue_preserves_the_link() {
    let record = delivery_message(1, &agent("child", None), DeliveryGate::Done, None);
    let mut encoded = serde_json::to_value(&record).unwrap();
    assert!(encoded.get("about_run").is_none());
    assert_eq!(
        serde_json::from_value::<MessageRecord>(encoded.clone()).unwrap(),
        record
    );

    let run_id = serde_json::to_value(crate::ids::RunId::new()).unwrap();
    encoded["about_run"] = run_id.clone();
    let linked: MessageRecord = serde_json::from_value(encoded).unwrap();
    assert_eq!(
        (
            serde_json::to_value(&linked).unwrap()["about_run"].clone(),
            serde_json::to_value(MessageRecord::requeue_from(&linked)).unwrap()["about_run"]
                .clone(),
        ),
        (run_id.clone(), run_id)
    );
}

#[test]
fn status_lookup_reads_live_and_all_retained_history_without_a_fold() {
    let dir = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        WorkspaceId::from_project_root(dir.path()),
        &dir.path().join("state"),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let mut message = delivery_message(1, &agent("child", None), DeliveryGate::Done, None);
    codec::write_queue(&paths.messages_dir, &[message.clone()]).unwrap();
    assert_eq!(
        read_status(&paths, &message.message_id).unwrap(),
        Some(MessageStatus::Queued)
    );
    codec::write_queue(&paths.messages_dir, &[]).unwrap();
    message.status = MessageStatus::Delivered;
    let mut history = vec![message.clone()];
    for id in 2..504 {
        let mut other = message.clone();
        other.message_id =
            delivery_message(id, &agent("child", None), DeliveryGate::Done, None).message_id;
        history.push(other);
    }
    codec::append_history_many(&paths.message_history_dir, &history).unwrap();
    assert!(
        !codec::list_history(&paths.message_history_dir)
            .unwrap()
            .iter()
            .any(|row| row.message_id == message.message_id)
    );
    assert_eq!(
        read_status(&paths, &message.message_id).unwrap(),
        Some(MessageStatus::Delivered)
    );
    assert_eq!(read_status(&paths, &MessageId::new()).unwrap(), None);
    std::fs::write(paths.message_queue_file(), "not json\n").unwrap();
    assert!(read_status(&paths, &message.message_id).is_err());
}

#[test]
fn append_history_many_truncates_torn_tail_before_appending() {
    use crate::disk::buckets::bucket_file_name;
    use crate::disk::retention::TRANSCRIPT_FILE_DAYS;

    let dir = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        WorkspaceId::from_project_root(dir.path()),
        &dir.path().join("state"),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let target = agent("child", None);
    let make_row = |id: u64, secs: i64| {
        let mut row = delivery_message(id, &target, DeliveryGate::Done, None);
        row.status = MessageStatus::Delivered;
        row.updated_at = jiff::Timestamp::from_second(secs).unwrap();
        row
    };
    let absent = message_id(99);

    let row_a = make_row(1, 604_800);
    let row_b = make_row(2, 604_800);
    codec::append_history_many(&paths.message_history_dir, std::slice::from_ref(&row_a)).unwrap();
    let bucket = paths
        .message_history_dir
        .join(bucket_file_name(row_a.updated_at, TRANSCRIPT_FILE_DAYS));
    let mut bytes = std::fs::read(&bucket).unwrap();
    bytes.extend_from_slice(b"{\"message_id\"");
    std::fs::write(&bucket, &bytes).unwrap();

    codec::append_history_many(&paths.message_history_dir, std::slice::from_ref(&row_b)).unwrap();
    assert_eq!(read_status(&paths, &absent).unwrap(), None);
    assert_eq!(read_record(&paths, &absent).unwrap(), None);
    assert_eq!(
        read_status(&paths, &row_a.message_id).unwrap(),
        Some(MessageStatus::Delivered)
    );
    assert_eq!(
        read_record(&paths, &row_b.message_id).unwrap(),
        Some(row_b.clone())
    );
    assert_eq!(
        codec::list_history(&paths.message_history_dir).unwrap(),
        vec![row_a.clone(), row_b.clone()]
    );
    assert_eq!(
        cached_messages(&paths, true)
            .into_iter()
            .map(|row| row.message_id.clone())
            .collect::<Vec<_>>(),
        vec![row_a.message_id.clone(), row_b.message_id.clone()]
    );

    let mut large_torn = std::fs::read(&bucket).unwrap();
    large_torn.extend_from_slice(b"{\"message_id\":\"torn\",\"text\":\"");
    large_torn.extend(std::iter::repeat_n(b'x', 9_000));
    std::fs::write(&bucket, &large_torn).unwrap();
    let row_c = make_row(3, 604_800);
    codec::append_history_many(&paths.message_history_dir, std::slice::from_ref(&row_c)).unwrap();
    assert_eq!(read_status(&paths, &absent).unwrap(), None);
    assert_eq!(
        codec::list_history(&paths.message_history_dir).unwrap(),
        vec![row_a, row_b, row_c]
    );

    let solo_paths = crate::StatePaths::under(
        WorkspaceId::from_project_root(dir.path()),
        &dir.path().join("solo-state"),
    )
    .unwrap();
    solo_paths.ensure_dirs().unwrap();
    std::fs::create_dir_all(&solo_paths.message_history_dir).unwrap();
    let row_d = make_row(4, 1_209_600);
    let solo_bucket = solo_paths
        .message_history_dir
        .join(bucket_file_name(row_d.updated_at, TRANSCRIPT_FILE_DAYS));
    std::fs::write(&solo_bucket, b"{\"message_id\"").unwrap();
    codec::append_history_many(
        &solo_paths.message_history_dir,
        std::slice::from_ref(&row_d),
    )
    .unwrap();
    assert_eq!(read_status(&solo_paths, &absent).unwrap(), None);
    assert_eq!(
        codec::list_history(&solo_paths.message_history_dir).unwrap(),
        vec![row_d]
    );
}

#[test]
fn append_history_many_terminates_unterminated_whole_row_before_appending() {
    use crate::disk::buckets::bucket_file_name;
    use crate::disk::retention::TRANSCRIPT_FILE_DAYS;

    let dir = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        WorkspaceId::from_project_root(dir.path()),
        &dir.path().join("state"),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let target = agent("child", None);
    let make_row = |id: u64, secs: i64| {
        let mut row = delivery_message(id, &target, DeliveryGate::Done, None);
        row.status = MessageStatus::Delivered;
        row.updated_at = jiff::Timestamp::from_second(secs).unwrap();
        row
    };
    let absent = message_id(99);

    let row_a = make_row(1, 604_800);
    let row_b = make_row(2, 604_800);
    let row_c = make_row(3, 604_800);
    codec::append_history_many(&paths.message_history_dir, std::slice::from_ref(&row_a)).unwrap();
    let bucket = paths
        .message_history_dir
        .join(bucket_file_name(row_a.updated_at, TRANSCRIPT_FILE_DAYS));
    let mut bytes = std::fs::read(&bucket).unwrap();
    serde_json::to_writer(&mut bytes, &row_b).unwrap();
    std::fs::write(&bucket, &bytes).unwrap();

    codec::append_history_many(&paths.message_history_dir, std::slice::from_ref(&row_c)).unwrap();
    assert_eq!(read_status(&paths, &absent).unwrap(), None);
    assert_eq!(
        read_record(&paths, &row_b.message_id).unwrap(),
        Some(row_b.clone())
    );
    assert_eq!(
        read_record(&paths, &row_c.message_id).unwrap(),
        Some(row_c.clone())
    );
    assert_eq!(
        codec::list_history(&paths.message_history_dir).unwrap(),
        vec![row_a.clone(), row_b.clone(), row_c.clone()]
    );
    assert_eq!(
        cached_messages(&paths, true)
            .into_iter()
            .map(|row| row.message_id.clone())
            .collect::<Vec<_>>(),
        vec![row_a.message_id, row_b.message_id, row_c.message_id]
    );

    let solo_paths = crate::StatePaths::under(
        WorkspaceId::from_project_root(dir.path()),
        &dir.path().join("solo-state"),
    )
    .unwrap();
    solo_paths.ensure_dirs().unwrap();
    std::fs::create_dir_all(&solo_paths.message_history_dir).unwrap();
    let first = make_row(4, 1_209_600);
    let second = make_row(5, 1_209_600);
    let solo_bucket = solo_paths
        .message_history_dir
        .join(bucket_file_name(first.updated_at, TRANSCRIPT_FILE_DAYS));
    std::fs::write(&solo_bucket, serde_json::to_vec(&first).unwrap()).unwrap();
    codec::append_history_many(
        &solo_paths.message_history_dir,
        std::slice::from_ref(&second),
    )
    .unwrap();
    assert_eq!(read_status(&solo_paths, &absent).unwrap(), None);
    assert_eq!(
        codec::list_history(&solo_paths.message_history_dir).unwrap(),
        vec![first, second]
    );
}

#[test]
fn agent_sender_codec_preserves_optional_identity_without_changing_headers() {
    let legacy = serde_json::json!({"origin": "agent", "kind": "claude", "name": "launcher"});
    let sender: MessageSender = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(serde_json::to_value(&sender).unwrap(), legacy);
    assert_eq!(sender.render(), "@launcher");
    let mut identified = legacy;
    identified["agent_id"] = serde_json::json!("launch-parent");
    let sender: MessageSender = serde_json::from_value(identified.clone()).unwrap();
    assert_eq!(serde_json::to_value(&sender).unwrap(), identified);
    assert_eq!(sender.render(), "@launcher");
}

#[test]
fn a_stored_subagent_paused_notice_decodes_as_an_unnamed_notice() {
    let stored = serde_json::json!({"origin": "harness", "notice": "subagent_paused"});
    let sender: MessageSender = serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(
        sender,
        MessageSender::Harness {
            notice: HarnessNotice::Other("subagent_paused".to_owned())
        }
    );
    assert_eq!(serde_json::to_value(&sender).unwrap(), stored);
}

#[test]
fn submitted_sections_cover_every_sender_and_body() {
    let mut cases = vec![
        (MessageSender::Human, SectionOrigin::Human),
        (
            agent_sender("coder", None),
            SectionOrigin::Agent("@coder".to_owned()),
        ),
        (MessageSender::System, SectionOrigin::Harness),
        (
            MessageSender::Subagent {
                kind: AgentKind::new_unchecked("claude"),
                name: "child".to_owned(),
            },
            SectionOrigin::Subagent("@child".to_owned()),
        ),
    ];
    for notice in [
        HarnessNotice::SubagentReport,
        HarnessNotice::AgentReport,
        HarnessNotice::TeamReport,
        HarnessNotice::Wait,
        HarnessNotice::Signal,
        HarnessNotice::Stage,
        HarnessNotice::CacheKeepalive,
        HarnessNotice::SubagentRestarted,
        HarnessNotice::SubagentStalled,
        HarnessNotice::TeamStalled,
        HarnessNotice::StallInterrupt,
        HarnessNotice::MessageUndelivered,
        HarnessNotice::MessageQueued,
        HarnessNotice::WorkflowReport,
        HarnessNotice::Other("future".to_owned()),
    ] {
        let origin = if matches!(
            notice,
            HarnessNotice::SubagentReport
                | HarnessNotice::AgentReport
                | HarnessNotice::TeamReport
                | HarnessNotice::WorkflowReport
        ) {
            SectionOrigin::Subagent("@rimz".to_owned())
        } else {
            SectionOrigin::Notice("@rimz".to_owned())
        };
        cases.push((MessageSender::Harness { notice }, origin));
    }
    for (sender, origin) in cases {
        for body in [MessageBody::Prompt, MessageBody::Command] {
            let mut record = delivery_message(1, &agent("sess", None), DeliveryGate::Done, None)
                .with_sender(sender.clone())
                .with_body(body);
            record.text = " /compact ".to_owned();
            record.status = MessageStatus::Sent;
            assert_eq!(record.sender.section_origin(), origin);
            let headerless = matches!(sender, MessageSender::System | MessageSender::Human)
                || body == MessageBody::Command;
            assert_eq!(record.ships_headerless(), headerless);
            assert!(record.in_flight());
            let sections = classify_submitted_prompt("/compact", &[], &[&record]);
            assert_eq!(sections.len(), 1);
            assert_eq!(
                sections[0].origin,
                if headerless {
                    origin.clone()
                } else {
                    SectionOrigin::Human
                }
            );
            assert_eq!(
                sections[0].record.map(|record| &record.message_id),
                headerless.then_some(&record.message_id)
            );
        }
    }
}

#[test]
fn identical_in_flight_records_are_each_matched_once() {
    let system = |text: &str| {
        let mut record = delivery_message(1, &agent("sess", None), DeliveryGate::Done, None)
            .with_sender(MessageSender::System);
        record.text = text.to_owned();
        record.status = MessageStatus::Sent;
        record
    };
    let first = system("/compact");
    let second = system("/compact");
    let mut aligned = delivery_message(1, &agent("sess", None), DeliveryGate::Done, None)
        .with_sender(agent_sender("wire", None));
    aligned.text = "queued".to_owned();
    let sections = classify_submitted_prompt(
        "/compact\nType: AGENT_MESSAGE\nFrom: @wire\nContent:\nqueued/compact",
        &[&aligned],
        &[&first, &second],
    );
    assert_eq!(
        sections
            .iter()
            .map(|section| (section.text.as_str(), section.record.map(|r| &r.message_id)))
            .collect::<Vec<_>>(),
        vec![
            ("/compact", Some(&first.message_id)),
            ("queued", Some(&aligned.message_id)),
            ("/compact", Some(&second.message_id)),
        ],
        "a consumed record cannot answer for a second section"
    );
}

#[test]
fn submitted_sections_preserve_headers_and_composer_residue() {
    let mut record = delivery_message(1, &agent("sess", None), DeliveryGate::Done, None)
        .with_sender(agent_sender("stored", None));
    record.text = "queued".to_owned();
    let sections = classify_submitted_prompt(
        "before\nType: AGENT_MESSAGE\nFrom: @wire\nContent:\nqueuedafter",
        &[&record],
        &[],
    );
    assert_eq!(
        sections
            .iter()
            .map(|section| section.text.as_str())
            .collect::<Vec<_>>(),
        vec!["before", "queued", "after"]
    );
    assert_eq!(sections[0].origin, SectionOrigin::Human);
    assert_eq!(sections[1].origin, SectionOrigin::Agent("@wire".to_owned()));
    assert!(sections[1].record.is_some());
    assert_eq!(sections[2].origin, SectionOrigin::Human);
    assert_eq!(
        classify_submitted_prompt("typed", &[], &[])[0].origin,
        SectionOrigin::Human
    );
}

#[test]
fn conversation_senders_exclude_system_traffic() {
    assert!(MessageSender::Human.is_conversation());
    assert!(
        MessageSender::Agent {
            agent_id: None,
            kind: AgentKind::new_unchecked("codex"),
            name: None,
            profile: None,
            role: None,
            channel: None,
        }
        .is_conversation()
    );
    for notice in [
        HarnessNotice::Wait,
        HarnessNotice::Signal,
        HarnessNotice::Stage,
        HarnessNotice::SubagentReport,
        HarnessNotice::Other("future".to_owned()),
    ] {
        assert!(!MessageSender::Harness { notice }.is_conversation());
    }
    assert!(
        !MessageSender::Subagent {
            kind: AgentKind::new_unchecked("codex"),
            name: "child".to_owned(),
        }
        .is_conversation()
    );
    assert!(!MessageSender::System.is_conversation());
}

#[test]
fn delivery_gates_follow_agent_lifecycle() {
    let cases = [
        (AgentStatus::Running, false, false, false),
        (AgentStatus::Waiting, false, false, false),
        (AgentStatus::Idle, true, true, false),
        (AgentStatus::Success, true, true, false),
        (AgentStatus::Sleeping, true, true, false),
        (AgentStatus::Failed, false, true, false),
        (AgentStatus::Paused, false, false, true),
    ];
    for (status, done, any, resume) in cases {
        assert_eq!(gate_open(DeliveryGate::Done, status), done, "{status:?}");
        assert_eq!(gate_open(DeliveryGate::Any, status), any, "{status:?}");
        assert_eq!(
            gate_open(DeliveryGate::Resume, status),
            resume,
            "{status:?}"
        );
    }
}

#[test]
fn normalized_paste_is_harness_delivered() {
    let raw = "<pasted_content id=\"e676\">\nType: STAGE\nFrom: @rimz\nContent:\nImplement is yours.\n</pasted_content id=\"e676\">";
    let prompt = crate::agents::sanitize_user_prompt(Some(raw)).unwrap();
    assert!(prompt_is_harness_delivered(&prompt));
}

#[test]
fn prompt_origin_requires_only_non_user_headers() {
    assert!(prompt_is_harness_delivered(
        "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nPrompt cache keepalive."
    ));
    let labeled = "Type: AGENT_MESSAGE\nFrom: @calm-fox (planner)\nContent:\nfirst";
    assert!(prompt_is_harness_delivered(labeled));
    assert!(prompt_is_harness_delivered(&format!(
        "{labeled}\n\nType: STAGE\nFrom: @rimz\nContent:\nimplement"
    )));
    let agent = "Type: AGENT_MESSAGE\nFrom: @planner\nContent:\nfirst";
    let report = "Type: AGENT_REPORT\nFrom: @rimz\nContent:\nfinished";
    let wait = "Type: WAIT\nFrom: @rimz\nContent:\ncheck back";
    let signal = "Type: SIGNAL\nFrom: @rimz\nContent:\nCI failed";
    let stage = "Type: STAGE\nFrom: @rimz\nContent:\nImplement is yours.";
    let human = "next task";
    for prompt in [
        agent.to_owned(),
        report.to_owned(),
        wait.to_owned(),
        signal.to_owned(),
        stage.to_owned(),
        "Type: FUTURE_NOTICE\nFrom: @rimz\nContent:\nunknown".to_owned(),
        "Type: SUBAGENT_STALLED\nFrom: @rimz\nContent:\nstalled".to_owned(),
        "Type: MESSAGE_UNDELIVERED\nFrom: @rimz\nContent:\nundelivered".to_owned(),
        "Type: MESSAGE_QUEUED\nFrom: @rimz\nContent:\nqueued".to_owned(),
        format!("{signal}\n\n{stage}"),
        format!("{report}\n\n{wait}"),
        format!("\n\n{agent}\n\n"),
        "Type: AGENT_MESSAGE\nFrom: @planner\nContent:\n".to_owned(),
    ] {
        assert!(prompt_is_harness_delivered(&prompt), "{prompt:?}");
    }
    for prompt in [
        human.to_owned(),
        "bare composer text".to_owned(),
        format!("composer text\n\n{agent}"),
        format!("{human}\n\n{agent}"),
        format!("{human}\n\n{stage}"),
        format!("{human}\n\n{wait}"),
        format!("{OLD_USER_HEADER}{human}"),
        format!("{agent}\n\nType: WAIT\nFrom: rimz\nContent:\ninvalid"),
        "Type: FUTURE_NOTICE\nFrom: @coder\nContent:\nunknown".to_owned(),
        String::new(),
        " \n\t\n".to_owned(),
    ] {
        assert!(!prompt_is_harness_delivered(&prompt), "{prompt:?}");
    }
}

#[test]
fn keepalive_only_prompt_requires_every_section_to_be_a_keepalive() {
    let keepalive =
        "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.";
    let pasted = crate::agents::sanitize_user_prompt(Some(&format!(
        "<pasted_content id=\"e676\">\n{keepalive}\n</pasted_content id=\"e676\">"
    )))
    .unwrap();
    for prompt in [
        keepalive.to_owned(),
        pasted,
        format!("{keepalive}\n\n{keepalive}"),
        format!("\n\n{keepalive}"),
        format!(" \n\n{keepalive}\n\n "),
    ] {
        assert!(prompt_is_keepalive_only(&prompt), "{prompt:?}");
    }
    for prompt in [
        format!("{keepalive}\n\nType: STAGE\nFrom: @rimz\nContent:\nImplement is yours."),
        format!("Type: AGENT_MESSAGE\nFrom: @planner\nContent:\nfirst\n\n{keepalive}"),
        "bare composer text".to_owned(),
        "Type: CACHE_KEEPALIVE\nFrom: rimz\nContent:\nmalformed".to_owned(),
        String::new(),
        " \n\t\n".to_owned(),
    ] {
        assert!(!prompt_is_keepalive_only(&prompt), "{prompt:?}");
    }
    for notice in every_named_harness_notice()
        .into_iter()
        .chain([HarnessNotice::Other("future_notice".to_owned())])
        .filter(|notice| *notice != HarnessNotice::CacheKeepalive)
    {
        let other = format!(
            "Type: {}\nFrom: @rimz\nContent:\nNext task.",
            notice.header_type()
        );
        for prompt in [other.clone(), format!("{keepalive}\n\n{other}")] {
            assert!(!prompt_is_keepalive_only(&prompt), "{prompt:?}");
        }
    }
}

#[test]
fn wake_only_prompt_requires_every_section_to_be_a_wake() {
    let wait = "Type: WAIT\nFrom: @rimz\nContent:\nCheck back.";
    let signal = "Type: SIGNAL\nFrom: @rimz\nContent:\nCI finished.";
    let pasted = crate::agents::sanitize_user_prompt(Some(&format!(
        "<pasted_content id=\"e676\">\n{wait}\n</pasted_content id=\"e676\">"
    )))
    .unwrap();
    for prompt in [
        wait.to_owned(),
        signal.to_owned(),
        pasted,
        format!("{wait}\n\n{signal}"),
        format!("\n\n{wait}"),
        format!(" \n\n{wait}\n\n{signal}\n\n "),
    ] {
        assert!(prompt_is_wake_only(&prompt), "{prompt:?}");
    }
    let other_headers = every_named_harness_notice()
        .into_iter()
        .chain([HarnessNotice::Other("future_notice".to_owned())])
        .filter(|notice| !matches!(notice, HarnessNotice::Wait | HarnessNotice::Signal))
        .map(|notice| notice.header_type())
        .chain(["AGENT_MESSAGE".to_owned()]);
    for header in other_headers {
        let other = format!("Type: {header}\nFrom: @rimz\nContent:\nNext task.");
        for prompt in [other.clone(), format!("{wait}\n\n{other}")] {
            assert!(!prompt_is_wake_only(&prompt), "{prompt:?}");
        }
    }
    for prompt in [
        "bare composer text",
        "Type: WAIT\nFrom: rimz\nContent:\nmalformed",
        "Type: SIGNAL\nFrom: @\nContent:\nmalformed",
        "",
        " \n\t\n",
    ] {
        assert!(!prompt_is_wake_only(prompt), "{prompt:?}");
    }
}

#[test]
fn message_header_parser_rejects_near_misses() {
    for text in [
        "Type: AGENT_MESSAGE\nFrom: @coder (plan ner)\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder (planner) extra\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder ()\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder planner\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder ((planner))\nContent:\nship it",
        "Type: SYSTEM_MESSAGE\nFrom: @coder\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder\nship it",
        "Type: AGENT_MESSAGE\nFrom: coder\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @code r\nContent:\nship it",
        "Type: SIGNAL\nFrom: @\nContent:\nship it",
        "Type: SIGNAL_EXTRA\nFrom: @coder\nContent:\nship it",
        "Type: FUTURE_NOTICE\nFrom: @coder\nContent:\nship it",
        "Type: FUTURE_NOTICE\nFrom: @rimz (system)\nContent:\nship it",
        "Type: FUTURE_NOTICE\nFrom: @rimz#root\nContent:\nship it",
        "Type: signal_extra\nFrom: @rimz\nContent:\nship it",
        "Type: Wait\nFrom: @rimz\nContent:\nship it",
        "Type: _NOTICE\nFrom: @rimz\nContent:\nship it",
        "Type: 2NOTICE\nFrom: @rimz\nContent:\nship it",
        "Type: FUTURE-NOTICE\nFrom: @rimz\nContent:\nship it",
        "Type: FUTURE_NOTICE \nFrom: @rimz\nContent:\nship it",
        "Type: NÖTICE\nFrom: @rimz\nContent:\nship it",
        "Type: \nFrom: @rimz\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder (planner), wants a reply extra\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder (planner), wants a reply \nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder (planner),wants a reply\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder (planner) , wants a reply\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder (planner) wants a reply\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder (planner), Wants a reply\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder, wants  a reply\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder, wants a reply, wants a reply\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @, wants a reply\nContent:\nship it",
        "Type: AGENT_MESSAGE\nFrom: @coder (), wants a reply\nContent:\nship it",
        "ordinary text: with colon",
    ] {
        assert_eq!(parse_message_header(text), None, "{text}");
    }
}

#[test]
fn message_header_parser_strips_only_a_valid_label() {
    for (header, kind) in [
        ("AGENT_MESSAGE", HeaderKind::Agent),
        (
            "AGENT_REPORT",
            HeaderKind::Notice(HarnessNotice::AgentReport),
        ),
        ("TEAM_REPORT", HeaderKind::Notice(HarnessNotice::TeamReport)),
        (
            "AGENT_REPORT",
            HeaderKind::Notice(HarnessNotice::AgentReport),
        ),
        (
            "SUBAGENT_REPORT",
            HeaderKind::Notice(HarnessNotice::SubagentReport),
        ),
    ] {
        let prompt = format!("Type: {header}\nFrom: @calm-fox#docs (planner)\nContent:\nship it");
        assert_eq!(
            parse_message_header(&prompt),
            Some((kind, "@calm-fox#docs".to_owned(), "ship it".to_owned()))
        );
    }
}

#[test]
fn marked_from_lines_parse_as_their_unmarked_sender() {
    for (from, handle) in [
        ("@swift-otter (planner), wants a reply", "@swift-otter"),
        ("@planner, wants a reply", "@planner"),
        (
            "@swift-otter#auth (planner), wants a reply",
            "@swift-otter#auth",
        ),
        (
            "@swift-otter#a,b (planner), wants a reply",
            "@swift-otter#a,b",
        ),
        ("@planner#a,b, wants a reply", "@planner#a,b"),
    ] {
        let prompt = format!("Type: AGENT_MESSAGE\nFrom: {from}\nContent:\nDid it land?");
        assert_eq!(
            parse_message_header(&prompt),
            Some((
                HeaderKind::Agent,
                handle.to_owned(),
                "Did it land?".to_owned()
            )),
            "{from}"
        );
    }
}

#[test]
fn marked_agent_message_aligns_beside_unmarked_and_harness_sections() {
    let recipient = agent("session-recipient", None);
    let record = |id: u64, text: &str, sender: MessageSender, reply_wanted: bool| {
        let mut record = MessageRecord::new(
            WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-target-test")),
            &recipient,
            text.to_owned(),
            DeliveryGate::Done,
        )
        .with_sender(sender);
        record.message_id = message_id(id);
        record.reply_wanted = reply_wanted;
        record
    };
    let marked = record(1, "Did it land?", agent_sender("planner", None), true);
    let unmarked = record(2, "noted", agent_sender("coder", Some("a,b")), false);
    let wait = record(
        3,
        "check back",
        MessageSender::Harness {
            notice: HarnessNotice::Wait,
        },
        false,
    );
    let sections = [
        "Type: AGENT_MESSAGE\nFrom: @planner, wants a reply\nContent:\nDid it land?",
        "Type: AGENT_MESSAGE\nFrom: @coder#a,b\nContent:\nnoted",
        "Type: WAIT\nFrom: @rimz\nContent:\ncheck back",
    ];
    let prompt = sections.join("\n\n");
    let records = [&marked, &unmarked, &wait];

    assert_eq!(
        align_submitted_prompt(&prompt, &records),
        Some((None, sections.to_vec(), None))
    );
    assert_eq!(
        align_submitted_prompt(sections[0], &[&marked]),
        Some((None, vec![sections[0]], None))
    );
    assert_eq!(split_batched_prompt(&prompt), sections);
    let classified = classify_submitted_prompt(&prompt, &records, &[])
        .into_iter()
        .map(|section| {
            (
                section.origin,
                section.text,
                section.record.map(|record| record.message_id.clone()),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        classified,
        vec![
            (
                SectionOrigin::Agent("@planner".to_owned()),
                "Did it land?".to_owned(),
                Some(marked.message_id.clone())
            ),
            (
                SectionOrigin::Agent("@coder#a,b".to_owned()),
                "noted".to_owned(),
                Some(unmarked.message_id.clone())
            ),
            (
                SectionOrigin::Notice("@rimz".to_owned()),
                "check back".to_owned(),
                Some(wait.message_id.clone())
            ),
        ]
    );
    assert!(!prompt_is_wake_only(&prompt));
    assert!(!prompt_is_wake_only(sections[0]));
    assert!(prompt_is_wake_only(sections[2]));
    assert!(prompt_is_harness_delivered(sections[0]));
}

#[test]
fn reply_wanted_round_trips_through_record_queue_and_requeue() {
    let unmarked = delivery_message(1, &agent("child", None), DeliveryGate::Done, None)
        .with_sender(agent_sender("planner", None));
    assert!(
        serde_json::to_value(&unmarked)
            .unwrap()
            .get("reply_wanted")
            .is_none()
    );
    let mut marked = unmarked.clone();
    marked.message_id = message_id(2);
    marked.reply_wanted = true;
    let encoded = serde_json::to_value(&marked).unwrap();
    assert_eq!(encoded["reply_wanted"], true);
    assert_eq!(
        serde_json::from_value::<MessageRecord>(encoded).unwrap(),
        marked
    );
    assert!(MessageRecord::requeue_from(&marked).reply_wanted);
    assert!(!MessageRecord::requeue_from(&unmarked).reply_wanted);

    let dir = tempfile::tempdir().unwrap();
    let messages_dir = dir.path().join("messages");
    std::fs::create_dir_all(&messages_dir).unwrap();
    codec::write_queue(&messages_dir, &[unmarked.clone(), marked.clone()]).unwrap();
    assert_eq!(
        codec::read_queue(&messages_dir).unwrap(),
        vec![unmarked, marked]
    );
}

#[test]
fn signal_headers_split_mixed_batches() {
    let agent = "Type: AGENT_MESSAGE\nFrom: @planner\nContent:\nfirst";
    let signal = "Type: SIGNAL\nFrom: @rimz\nContent:\nCI failed\n\ninspect the log";
    let wait = "Type: WAIT\nFrom: @rimz\nContent:\ncheck back";
    let report = "Type: AGENT_REPORT\nFrom: @rimz\nContent:\nfinished";
    let sections = [agent, signal, wait, report, signal];
    let prompt = sections.join("\n\n");
    assert_eq!(split_batched_prompt(&prompt), sections);
    assert!(
        split_batched_prompt(&prompt)
            .iter()
            .all(|section| parse_message_header(section).is_some())
    );
    let near_miss = format!("{signal}\n\nType: SIGNAL_EXTRA\nFrom: @coder\nContent:\nnot a signal");
    assert_eq!(split_batched_prompt(&near_miss), vec![near_miss.as_str()]);
    let unknown = "Type: SIGNAL_EXTRA\nFrom: @rimz\nContent:\nnew notice";
    assert_eq!(
        split_batched_prompt(&format!("{signal}\n\n{unknown}")),
        vec![signal, unknown]
    );
}

#[test]
fn split_batched_prompt_splits_only_on_typed_sections() {
    let agent = "Type: AGENT_MESSAGE\nFrom: @planner\nContent:\nfirst";
    let subagent = "Type: AGENT_REPORT\nFrom: @rimz\nContent:\nreport";
    let wait = "Type: WAIT\nFrom: @rimz\nContent:\nsecond";
    assert_eq!(
        split_batched_prompt(&format!("{agent}\n\n{wait}")),
        vec![agent, wait]
    );
    assert_eq!(
        split_batched_prompt(&format!("human note\n\n{agent}")),
        vec!["human note", agent]
    );
    assert_eq!(
        split_batched_prompt(&format!("{agent}\n\n\n{wait}")),
        vec![agent, wait]
    );
    assert_eq!(
        split_batched_prompt(&format!("{agent}\n\n{subagent}\n\n{wait}")),
        vec![agent, subagent, wait]
    );
    assert_eq!(
        split_batched_prompt(&format!("{agent}\n\nsecond paragraph")),
        vec![format!("{agent}\n\nsecond paragraph")]
    );
}

#[test]
fn message_status_classifies_queue_and_terminal_lifecycle() {
    assert!(MessageStatus::Queued.is_open());
    assert!(MessageStatus::Claimed.is_open());
    assert!(!MessageStatus::Sent.is_open());
    assert!(!MessageStatus::Sent.is_terminal());
    for status in [
        MessageStatus::Delivered,
        MessageStatus::TimedOut,
        MessageStatus::Errored,
        MessageStatus::Canceled,
        MessageStatus::Abandoned,
        MessageStatus::Expired,
        MessageStatus::Archived,
    ] {
        assert!(status.is_terminal(), "{status}");
    }
    let legacy: MessageStatus = serde_json::from_str("\"pending\"").unwrap();
    assert_eq!(legacy, MessageStatus::Queued);
    let legacy: MessageStatus = serde_json::from_str("\"removed\"").unwrap();
    assert_eq!(legacy, MessageStatus::Canceled);
}

#[test]
fn automatic_command_expires_only_while_queued() {
    let now = Timestamp::from_second(10_000).unwrap();
    let mut command = delivery_message(1, &agent("sess", None), DeliveryGate::Done, None)
        .with_body(MessageBody::Command)
        .with_automated(true);
    command.enqueued_at = now - DEFAULT_COMMAND_VALIDITY;
    command.updated_at = now;
    assert!(!command.is_deliverable(now));
    assert!(command.perishable());
    assert_eq!(command.expires_at(), Some(now));
    assert!(command.expired(now));
    assert!(command.is_deliverable(now - Duration::from_secs(1)));
    for status in [
        MessageStatus::Claimed,
        MessageStatus::Sent,
        MessageStatus::Delivered,
    ] {
        command.status = status;
        assert!(!command.expired(now));
        assert!(command.is_deliverable(now));
    }
}

#[test]
fn expired_command_is_neither_a_head_nor_a_batch_blocker() {
    let now = Timestamp::from_second(10_000).unwrap();
    let receiver = agent("sess", None);
    let mut command = delivery_message(1, &receiver, DeliveryGate::Done, None)
        .with_body(MessageBody::Command)
        .with_automated(true);
    command.enqueued_at = now - DEFAULT_COMMAND_VALIDITY;
    let prompt = delivery_message(2, &receiver, DeliveryGate::Done, None);
    let live = [command.clone(), prompt.clone()];
    assert_eq!(
        queue_head(
            live.iter(),
            AgentCardRef::new(&receiver.kind, &receiver.agent_id, None),
            now
        ),
        Some(&prompt)
    );
    assert_eq!(
        queue_head(
            live.iter(),
            AgentCardRef::new(&receiver.kind, &receiver.agent_id, None),
            now - Duration::from_secs(1)
        ),
        Some(&command)
    );
    assert!(delivery_batch_indices(&live, &command.message_id, AgentStatus::Idle, now).is_none());
    assert_eq!(
        delivery_batch_indices(&live, &prompt.message_id, AgentStatus::Idle, now),
        Some(vec![1])
    );
    let mut later = command;
    later.message_id = message_id(3);
    assert_eq!(
        delivery_batch_indices(
            &[prompt.clone(), later],
            &prompt.message_id,
            AgentStatus::Idle,
            now
        ),
        Some(vec![0])
    );
}

#[test]
fn command_expiry_caps_a_scheduled_or_deferred_wake() {
    let now = Timestamp::from_second(10_000).unwrap();
    let mut command = delivery_message(1, &agent("sess", None), DeliveryGate::Done, None)
        .with_body(MessageBody::Command)
        .with_automated(true);
    command.enqueued_at = now;
    command.updated_at = now;
    command.not_before = Some(now + DEFAULT_COMMAND_VALIDITY + Duration::from_secs(60));
    assert_eq!(
        command.wake_deadline(now),
        Some(now + DEFAULT_COMMAND_VALIDITY)
    );
    command.retry_after = command.not_before.take();
    assert_eq!(
        command.wake_deadline(now),
        Some(now + DEFAULT_COMMAND_VALIDITY)
    );
    command.retry_after = None;
    assert_eq!(command.wake_deadline(now), Some(now));
}

#[test]
fn prompts_and_operator_commands_never_expire() {
    let now = Timestamp::from_second(10_000).unwrap();
    for (body, automated) in [
        (MessageBody::Prompt, true),
        (MessageBody::Prompt, false),
        (MessageBody::Command, false),
    ] {
        let mut record = delivery_message(1, &agent("sess", None), DeliveryGate::Done, None)
            .with_body(body)
            .with_automated(automated);
        record.enqueued_at = Timestamp::UNIX_EPOCH;
        assert!(record.is_deliverable(now));
        assert!(!record.perishable());
        assert_eq!(record.expires_at(), None);
        assert!(!record.expired(now));
    }
    let mut hand_off = delivery_message(1, &agent("sess", None), DeliveryGate::Done, None)
        .with_body(MessageBody::Command)
        .with_automated(true)
        .with_premises(vec![Premise::OverHandOffLimit { threshold: 100 }]);
    hand_off.enqueued_at = now - DEFAULT_COMMAND_VALIDITY * 10;
    assert!(hand_off.is_deliverable(now));
    assert!(!hand_off.perishable());
    assert_eq!(hand_off.expires_at(), None);
}

#[test]
fn auto_compact_parses_percent_and_token_forms() {
    assert_eq!(AutoCompact::parse("70%").unwrap(), AutoCompact::Percent(70));
    assert_eq!(AutoCompact::parse(" 0% ").unwrap(), AutoCompact::Percent(0));
    assert_eq!(
        AutoCompact::parse("120000").unwrap(),
        AutoCompact::Tokens(120_000)
    );
    assert_eq!(
        AutoCompact::parse("180k").unwrap(),
        AutoCompact::Tokens(180_000)
    );
    assert_eq!(
        AutoCompact::parse("2M").unwrap(),
        AutoCompact::Tokens(2_000_000)
    );
    for invalid in ["101%", "18446744073709551615k", "70.5%", "1.5m", "k"] {
        assert!(AutoCompact::parse(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn auto_compact_reached_uses_inclusive_token_and_percentage_thresholds() {
    assert!(AutoCompact::Tokens(180_000).reached(180_000, None));
    assert!(!AutoCompact::Tokens(180_000).reached(179_999, None));
    assert!(AutoCompact::Percent(70).reached(140_000, Some(200_000)));
    assert!(!AutoCompact::Percent(70).reached(139_999, Some(200_000)));
    assert!(!AutoCompact::Percent(0).reached(0, None));
    assert!(!AutoCompact::Percent(0).reached(0, Some(0)));
    assert!(AutoCompact::Percent(0).reached(0, Some(200_000)));
    assert!(AutoCompact::Percent(100).reached(u64::MAX, Some(u64::MAX)));
}

#[test]
fn auto_compact_triggers_from_supported_context_readings() {
    let mut a = agent("s1", None);
    assert!(!AutoCompact::Percent(70).triggered(&a));
    assert!(!AutoCompact::Tokens(1).triggered(&a));

    a.usage.set_percent(75);
    assert!(AutoCompact::Percent(70).triggered(&a));
    assert!(AutoCompact::Percent(75).triggered(&a));
    assert!(!AutoCompact::Percent(76).triggered(&a));

    a.usage
        .set_call_split(Some(20_000), None, Some(100_000), None);
    assert!(AutoCompact::Tokens(120_000).triggered(&a));
    assert!(!AutoCompact::Tokens(120_001).triggered(&a));

    let mut carried = agent("s2", None);
    carried.usage.set_tokens(120_000);
    carried.usage.context_window = Some(200_000);
    assert!(AutoCompact::Tokens(100_000).triggered(&carried));
    assert!(AutoCompact::Tokens(120_000).triggered(&carried));
    assert!(!AutoCompact::Tokens(120_001).triggered(&carried));

    let mut boundary = agent("s3", None);
    boundary.usage.set_tokens(139_999);
    boundary.usage.context_window = Some(200_000);
    assert!(!AutoCompact::Percent(70).triggered(&boundary));
    boundary.usage.set_tokens(140_000);
    assert!(AutoCompact::Percent(70).triggered(&boundary));

    let mut windowless_pct = agent("s4", None);
    let mut ctx = crate::agents::AgentContext::new("grok", Timestamp::UNIX_EPOCH);
    ctx.tokens = Some(crate::agents::AgentTokenUsage::from_reading(
        ContextReading::occupancy_only(
            Occupancy::percent(69.9).unwrap(),
            OccupancyMeasure::ProviderFigure,
            Timestamp::UNIX_EPOCH,
        ),
    ));
    windowless_pct.attach_context(Some(ctx));
    assert!(!AutoCompact::Percent(70).triggered(&windowless_pct));
    assert!(!AutoCompact::Tokens(1).triggered(&windowless_pct));
    let mut ctx_at = crate::agents::AgentContext::new("grok", Timestamp::UNIX_EPOCH);
    ctx_at.tokens = Some(crate::agents::AgentTokenUsage::from_reading(
        ContextReading::occupancy_only(
            Occupancy::percent(70.1).unwrap(),
            OccupancyMeasure::ProviderFigure,
            Timestamp::UNIX_EPOCH,
        ),
    ));
    windowless_pct.attach_context(Some(ctx_at));
    assert!(AutoCompact::Percent(70).triggered(&windowless_pct));
    assert!(!AutoCompact::Tokens(1).triggered(&windowless_pct));
}

#[test]
fn message_record_round_trips_current_schema_and_reads_legacy_defaults() {
    let now = Timestamp::from_second(1_000).unwrap();
    let receiver = agent("s1", Some("lucid-atlas"));
    let upstream = agent("s2", Some("planner"));
    let mut record = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-message")),
        &receiver,
        "next".to_owned(),
        DeliveryGate::Any,
    )
    .with_address(Some("@coder#docs".to_owned()))
    .with_channel(Some(crate::ids::LaneName::dashed("docs")))
    .with_sender(MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: Some("lucid-atlas".to_owned()),
        profile: Some("planner".to_owned()),
        role: Some("coder".to_owned()),
        channel: Some(crate::ids::LaneName::dashed("root")),
    })
    .with_in_reply_to(vec![message_id(7), message_id(8)])
    .with_automated(true)
    .with_body(MessageBody::Command)
    .with_force(true)
    .with_pane_id(PaneId::from_parts(MuxName::Zellij, "terminal_3"))
    .with_not_before(Some(now + jiff::SignedDuration::from_secs(60)))
    .with_after(vec![after_condition(&upstream, Some(now))])
    .with_auto_compact(Some(AutoCompact::Percent(70)));
    record.status = MessageStatus::Delivered;
    record.enqueued_at = now - jiff::SignedDuration::from_secs(120);
    record.updated_at = now;
    record.attempts = 3;
    record.unconfirmed_sends = 2;
    record.last_attempt_at = Some(now - jiff::SignedDuration::from_secs(5));
    record.last_error = Some("pane unavailable".to_owned());
    record.delivered_at = Some(now + jiff::SignedDuration::from_secs(1));
    record.retry_after = Some(now + jiff::SignedDuration::from_secs(30));
    record.queued_notice_at = Some(now);
    record.compacted_context_tokens = Some(150_000);
    record.batch_id = Some(message_id(1));
    record.team_return = vec![
        ReturningMember {
            launch_id: "launch-swapped".into(),
            epoch: 2,
        },
        ReturningMember {
            launch_id: "launch-first".into(),
            epoch: 0,
        },
    ];

    let json = serde_json::to_string(&record).unwrap();
    let back: MessageRecord = serde_json::from_str(&json).unwrap();
    assert_eq!(back, record);
    assert!(
        json.contains(
            r#""team_return":[{"launch_id":"launch-swapped","epoch":2},{"launch_id":"launch-first"}]"#
        ),
        "{json}"
    );

    let mut waited = serde_json::to_value(&record).unwrap();
    let fields = waited.as_object_mut().unwrap();
    fields.insert("reply_wait".to_owned(), serde_json::Value::Bool(true));
    fields.insert("reply_wait_lease".to_owned(), "0123abcd".into());
    let waited: MessageRecord = serde_json::from_value(waited).unwrap();
    assert_eq!(waited, record);
    assert_eq!(serde_json::to_string(&waited).unwrap(), json);

    let mut legacy = serde_json::to_value(&record).unwrap();
    for key in [
        "in_reply_to",
        "agent_name",
        "address",
        "channel",
        "sender",
        "automated",
        "body",
        "force",
        "pane_id",
        "attempts",
        "unconfirmed_sends",
        "last_attempt_at",
        "last_error",
        "delivered_at",
        "not_before",
        "after",
        "when",
        "retry_after",
        "queued_notice_at",
        "auto_compact",
        "compacted_context_tokens",
        "batch_id",
        "team_return",
    ] {
        legacy.as_object_mut().unwrap().remove(key);
    }
    let legacy: MessageRecord = serde_json::from_value(legacy).unwrap();
    assert!(legacy.in_reply_to.is_empty());
    assert_eq!(legacy.agent_name, None);
    assert_eq!(legacy.address, None);
    assert_eq!(legacy.channel, None);
    assert_eq!(legacy.sender, MessageSender::Human);
    assert!(!legacy.automated);
    assert_eq!(legacy.body, MessageBody::Prompt);
    assert!(!legacy.force);
    assert_eq!(legacy.pane_id, None);
    assert_eq!(legacy.attempts, 0);
    assert_eq!(legacy.unconfirmed_sends, 0);
    assert_eq!(legacy.last_attempt_at, None);
    assert_eq!(legacy.last_error, None);
    assert_eq!(legacy.delivered_at, None);
    assert_eq!(legacy.not_before, None);
    assert!(legacy.after.is_empty());
    assert!(legacy.when.is_empty());
    assert_eq!(legacy.retry_after, None);
    assert_eq!(legacy.queued_notice_at, None);
    assert_eq!(legacy.auto_compact, None);
    assert_eq!(legacy.compacted_context_tokens, None);
    assert_eq!(legacy.batch_id, None);
    assert!(legacy.team_return.is_empty());
    assert_eq!(legacy.status, MessageStatus::Delivered);
    assert_eq!(legacy.text, "next");
}

#[test]
fn requeue_preserves_intent_and_rearms_dependencies() {
    let now = Timestamp::from_second(1_000).unwrap();
    let receiver = agent("s1", Some("coder"));
    let mut upstream = agent("s2", Some("planner"));
    upstream.status = AgentStatus::Running;
    let mut original = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-message")),
        &receiver,
        "next".to_owned(),
        DeliveryGate::Any,
    )
    .with_address(Some("@coder#docs".to_owned()))
    .with_channel(Some(crate::ids::LaneName::dashed("docs")))
    .with_sender(agent_sender("reviewer", Some("docs")))
    .with_in_reply_to(vec![message_id(7), message_id(8)])
    .with_automated(true)
    .with_body(MessageBody::Command)
    .with_force(true)
    .with_pane_id(PaneId::from_parts(MuxName::Zellij, "terminal_3"))
    .with_not_before(Some(now - jiff::SignedDuration::from_secs(60)))
    .with_after(vec![after_condition(&upstream, Some(now))])
    .with_when(vec![when_condition(
        &upstream,
        AgentStatus::Running,
        60,
        Some(now),
    )])
    .with_auto_compact(Some(AutoCompact::Tokens(120_000)));
    original.status = MessageStatus::Errored;
    original.enqueued_at = now - jiff::SignedDuration::from_secs(120);
    original.updated_at = now;
    original.attempts = 4;
    original.unconfirmed_sends = 2;
    original.last_attempt_at = Some(now);
    original.last_error = Some("pane closed".to_owned());
    original.delivered_at = Some(now);
    original.retry_after = Some(now + jiff::SignedDuration::from_secs(30));
    original.queued_notice_at = Some(now);
    original.compacted_context_tokens = Some(120_000);
    original.batch_id = Some(message_id(1));
    original.past_stop = true;
    original.team_return = vec![ReturningMember {
        launch_id: "launch-first".into(),
        epoch: 0,
    }];

    assert!(original.is_deliverable(now));

    let requeued = MessageRecord::requeue_from(&original);

    assert_ne!(requeued.message_id, original.message_id);
    assert_eq!(requeued.workspace_id, original.workspace_id);
    assert_eq!(requeued.kind, original.kind);
    assert_eq!(requeued.agent_id, original.agent_id);
    assert_eq!(requeued.agent_name, original.agent_name);
    assert_eq!(requeued.address, original.address);
    assert_eq!(requeued.channel, original.channel);
    assert_eq!(requeued.sender, original.sender);
    assert_eq!(requeued.body, original.body);
    assert_eq!(requeued.text, original.text);
    assert_eq!(requeued.gate, original.gate);
    assert_eq!(requeued.force, original.force);
    assert_eq!(requeued.not_before, original.not_before);
    assert_eq!(requeued.auto_compact, original.auto_compact);
    assert_eq!(requeued.in_reply_to, original.in_reply_to);
    assert!(requeued.automated);
    let mut expected_after = original.after.clone();
    for condition in &mut expected_after {
        condition.met_at = None;
    }
    assert_eq!(requeued.after, expected_after);
    let mut expected_when = original.when.clone();
    for condition in &mut expected_when {
        condition.met_at = None;
    }
    assert_eq!(requeued.when, expected_when);
    assert!(!requeued.is_deliverable(now));
    assert_eq!(requeued.status, MessageStatus::Queued);
    assert_eq!(requeued.enqueued_at, requeued.updated_at);
    assert_eq!(requeued.attempts, 0);
    assert_eq!(requeued.unconfirmed_sends, 0);
    assert_eq!(requeued.queued_notice_at, None);
    assert_eq!(requeued.last_attempt_at, None);
    assert_eq!(requeued.last_sent_at, None);
    assert_eq!(requeued.last_error, None);
    assert_eq!(requeued.delivered_at, None);
    assert_eq!(requeued.retry_after, None);
    assert_eq!(requeued.pane_id, None);
    assert_eq!(requeued.batch_id, None);
    assert_eq!(requeued.compacted_context_tokens, None);
    assert!(
        !requeued.past_stop,
        "a requeued continue owes nothing past a stop"
    );
    assert!(requeued.team_return.is_empty());
}

#[test]
fn queued_resume_arms_no_wake_but_in_flight_recovery_does() {
    let now = Timestamp::from_second(1_000).unwrap();
    let mut message = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-message")),
        &agent("s1", None),
        "continue".to_owned(),
        DeliveryGate::Resume,
    );
    message.updated_at = now;
    for not_before in [None, Some(now + Duration::from_secs(60))] {
        message.not_before = not_before;
        for retry_after in [None, Some(now + Duration::from_secs(30))] {
            message.retry_after = retry_after;
            assert_eq!(message.wake_deadline(now), None);
        }
    }

    message.not_before = None;
    message.retry_after = None;
    message.status = MessageStatus::Claimed;
    message.last_attempt_at = Some(now);
    assert_eq!(message.wake_deadline(now), Some(now + CLAIM_TTL));
    message.status = MessageStatus::Sent;
    message.last_sent_at = Some(now);
    assert_eq!(
        message.wake_deadline(now),
        Some(now + MessageBody::Prompt.delivery_window()),
    );
    message.retry_after = Some(now + Duration::from_secs(90));
    assert_eq!(message.wake_deadline(now), message.retry_after);
}

#[test]
fn wait_deadline_arms_queue_retry_schedule_and_sent_reconciliation() {
    let base = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-message")),
        &agent("s1", None),
        "next".to_owned(),
        DeliveryGate::Done,
    );
    let now = Timestamp::from_second(1_000).unwrap();
    let updated_at = now - jiff::SignedDuration::from_secs(5);
    let retry_after = now + jiff::SignedDuration::from_secs(30);
    let window = MessageBody::Prompt.delivery_window();
    let mut message = base.clone();
    message.updated_at = updated_at;
    let cases = [
        (message.clone(), Some(updated_at)),
        (
            MessageRecord {
                retry_after: Some(retry_after),
                ..message.clone()
            },
            Some(retry_after),
        ),
        (
            MessageRecord {
                retry_after: Some(retry_after),
                ..message
                    .clone()
                    .with_not_before(Some(now + jiff::SignedDuration::from_secs(60)))
            },
            Some(now + jiff::SignedDuration::from_secs(60)),
        ),
        (
            MessageRecord {
                retry_after: Some(retry_after),
                not_before: Some(now - jiff::SignedDuration::from_secs(60)),
                ..message.clone()
            },
            Some(retry_after),
        ),
        (
            MessageRecord {
                status: MessageStatus::Sent,
                ..message.clone()
            },
            Some(updated_at + window),
        ),
        (
            MessageRecord {
                status: MessageStatus::Claimed,
                last_attempt_at: Some(now),
                ..message.clone()
            },
            Some(now + CLAIM_TTL),
        ),
        (
            MessageRecord {
                status: MessageStatus::Claimed,
                ..message.clone()
            },
            Some(updated_at + CLAIM_TTL),
        ),
        (
            MessageRecord {
                status: MessageStatus::Delivered,
                ..message
            },
            None,
        ),
    ];
    for (message, expected) in cases {
        assert_eq!(message.wake_deadline(now), expected);
    }
}

#[test]
fn delivery_policy_is_per_body_and_sent_time_survives_legacy_records() {
    assert_eq!(
        MessageBody::Prompt.delivery_window(),
        env_ms(DELIVERY_WINDOW_ENV).unwrap_or(DEFAULT_DELIVERY_WINDOW)
    );
    assert_eq!(
        MessageBody::Command.delivery_window(),
        env_ms(COMMAND_DELIVERY_WINDOW_ENV).unwrap_or(DEFAULT_COMMAND_DELIVERY_WINDOW)
    );
    let updated_at = Timestamp::from_second(1_000).unwrap();
    let last_sent_at = updated_at + jiff::SignedDuration::from_secs(10);
    let mut sent = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-message")),
        &agent("legacy", None),
        "next".to_owned(),
        DeliveryGate::Done,
    );
    assert!(sent.resends_unconfirmed());
    assert!(
        !sent
            .clone()
            .with_body(MessageBody::Command)
            .resends_unconfirmed()
    );
    sent.status = MessageStatus::Sent;
    sent.updated_at = updated_at;
    assert_eq!(
        sent.sent_reconcile_deadline(),
        Some(updated_at + MessageBody::Prompt.delivery_window())
    );
    sent.last_sent_at = Some(last_sent_at);
    assert_eq!(
        sent.sent_reconcile_deadline(),
        Some(last_sent_at + MessageBody::Prompt.delivery_window())
    );
    let mut queued = sent.clone();
    queued.status = MessageStatus::Queued;
    queued.unconfirmed_sends = 1;
    assert!(queued.awaiting_late_ack());
    queued.last_sent_at = None;
    assert!(!queued.awaiting_late_ack());

    let mut value = serde_json::to_value(&sent).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .remove("last_sent_at")
        .expect("serialized field");
    let legacy: MessageRecord = serde_json::from_value(value).unwrap();
    assert_eq!(legacy.last_sent_at, None);
    assert_eq!(
        legacy.sent_reconcile_deadline(),
        Some(updated_at + MessageBody::Prompt.delivery_window())
    );
    let retry_after = last_sent_at + MessageBody::Prompt.delivery_window() * 2;
    for mut record in [sent, legacy] {
        record.retry_after = Some(retry_after);
        assert_eq!(record.sent_reconcile_deadline(), Some(retry_after));
        assert_eq!(record.wake_deadline(updated_at), Some(retry_after));
        assert!(!record.sent_hold_expired(retry_after - Duration::from_nanos(1)));
        assert!(record.sent_hold_expired(retry_after));
    }
}

#[test]
fn sender_render_uses_attributed_address_precedence() {
    let cases = [
        (
            MessageSender::Agent {
                agent_id: None,
                kind: AgentKind::new_unchecked("claude"),
                name: None,
                profile: Some("planner".to_owned()),
                role: None,
                channel: None,
            },
            "@claude",
        ),
        (MessageSender::Human, "user"),
        (MessageSender::System, "rimz"),
        (
            MessageSender::Harness {
                notice: HarnessNotice::SubagentReport,
            },
            "@rimz",
        ),
        (
            MessageSender::Subagent {
                kind: AgentKind::new_unchecked("codex"),
                name: "lucid-atlas".to_owned(),
            },
            "@lucid-atlas",
        ),
        (
            MessageSender::Agent {
                agent_id: None,
                kind: AgentKind::new_unchecked("claude"),
                name: Some("lucid-atlas".to_owned()),
                profile: Some("planner".to_owned()),
                role: Some("coder".to_owned()),
                channel: Some(crate::ids::LaneName::dashed("docs")),
            },
            "@coder#docs",
        ),
        (
            MessageSender::Agent {
                agent_id: None,
                kind: AgentKind::new_unchecked("claude"),
                name: Some("lucid-atlas".to_owned()),
                profile: Some("planner".to_owned()),
                role: None,
                channel: None,
            },
            "@lucid-atlas",
        ),
        (
            MessageSender::Agent {
                agent_id: None,
                kind: AgentKind::new_unchecked("codex"),
                name: None,
                profile: None,
                role: None,
                channel: None,
            },
            "@codex",
        ),
    ];
    for (sender, expected) in cases {
        assert_eq!(sender.render(), expected);
    }
}

#[test]
fn subagent_sender_round_trips_with_its_own_origin() {
    let sender = MessageSender::Subagent {
        kind: AgentKind::new_unchecked("codex"),
        name: "lucid-atlas".to_owned(),
    };
    let json = serde_json::to_value(&sender).unwrap();

    assert_eq!(json["origin"], "subagent");
    assert_eq!(
        serde_json::from_value::<MessageSender>(json).unwrap(),
        sender
    );
}

#[test]
fn harness_sender_round_trips_with_stable_notice_wire() {
    let sender = MessageSender::Harness {
        notice: HarnessNotice::SubagentReport,
    };
    let json = serde_json::to_value(&sender).unwrap();

    assert_eq!(json["origin"], "harness");
    assert_eq!(json["notice"], "subagent_report");
    assert_eq!(
        serde_json::from_value::<MessageSender>(json).unwrap(),
        sender
    );
}

#[test]
fn open_and_due_covers_status_schedule_conditions_and_internal_lanes() {
    let now = Timestamp::from_second(10_000).unwrap();
    let receiver = agent("real-session", Some("coder"));
    let base = delivery_message(1, &receiver, DeliveryGate::Done, None);
    let statuses = [
        MessageStatus::Queued,
        MessageStatus::Claimed,
        MessageStatus::Sent,
        MessageStatus::Delivered,
        MessageStatus::TimedOut,
        MessageStatus::Errored,
        MessageStatus::Canceled,
        MessageStatus::Abandoned,
        MessageStatus::Expired,
        MessageStatus::Archived,
    ];
    let actual = statuses.map(|status| {
        let mut message = base.clone();
        message.status = status;
        message.is_open_and_due(now)
    });
    let mut resume = base.clone();
    resume.gate = DeliveryGate::Resume;
    let future = base
        .clone()
        .with_not_before(Some(now + Duration::from_secs(1)));
    let after = base
        .clone()
        .with_after(vec![after_condition(&receiver, None)]);
    let when = base.clone().with_when(vec![WhenCondition {
        kind: receiver.kind.clone(),
        agent_id: receiver.agent_id.clone(),
        agent_name: receiver.name.clone(),
        launch_id: None,
        address: "@coder".to_owned(),
        status: AgentStatus::Idle,
        dwell_secs: 0,
        met_at: None,
    }]);
    let mut expired = base
        .clone()
        .with_body(MessageBody::Command)
        .with_automated(true);
    expired.enqueued_at = now - DEFAULT_COMMAND_VALIDITY;
    let mut wrap_up = base.clone();
    wrap_up.soft_compact = Some(SoftCompactStep::WrapUp);
    let provisional = delivery_message(
        2,
        &agent("launch_1", Some("coder")),
        DeliveryGate::Any,
        None,
    );
    assert_eq!(
        (
            actual,
            [
                resume.is_open_and_due(now),
                future.is_open_and_due(now),
                future.is_open_and_due(now + Duration::from_secs(1)),
                after.is_open_and_due(now),
                when.is_open_and_due(now),
                expired.is_open_and_due(now),
                wrap_up.is_open_and_due(now),
                provisional.is_open_and_due(now) && provisional.same_agent_card(&receiver),
            ]
        ),
        (
            [
                true, true, false, false, false, false, false, false, false, false
            ],
            [true, false, true, false, false, false, false, true]
        )
    );
}

#[test]
fn queue_head_selects_oldest_deliverable_record_per_lane() {
    let now = Timestamp::now();
    let ws = WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-message"));
    {
        let provisional = agent("launch_1", Some("lucid-atlas"));
        let registered = agent("real-session", Some("lucid-atlas"));
        let mut older = MessageRecord::new(
            ws.clone(),
            &provisional,
            "first".to_owned(),
            DeliveryGate::Done,
        );
        let mut newer = MessageRecord::new(
            ws.clone(),
            &registered,
            "second".to_owned(),
            DeliveryGate::Done,
        );
        older.message_id = message_id(1);
        newer.message_id = message_id(2);
        let pending = [newer.clone(), older.clone()];

        assert!(older.same_agent_card(&registered));
        assert_eq!(
            queue_head(
                pending.iter(),
                AgentCardRef::new(
                    &registered.kind,
                    &registered.agent_id,
                    registered.name.as_deref()
                ),
                now
            )
            .unwrap()
            .message_id,
            older.message_id
        );
        assert_eq!(
            queue_head(
                pending.iter(),
                AgentCardRef::new(&registered.kind, &registered.agent_id, None),
                now
            )
            .unwrap()
            .message_id,
            newer.message_id
        );
    }

    {
        let receiver = agent("real-session", Some("lucid-atlas"));
        let mut future = MessageRecord::new(
            ws.clone(),
            &receiver,
            "later".to_owned(),
            DeliveryGate::Done,
        )
        .with_not_before(Some(now + jiff::SignedDuration::from_secs(60)));
        let mut ready =
            MessageRecord::new(ws.clone(), &receiver, "now".to_owned(), DeliveryGate::Done);
        future.message_id = message_id(1);
        ready.message_id = message_id(2);
        let pending = [future, ready.clone()];

        assert_eq!(
            queue_head(
                pending.iter(),
                AgentCardRef::new(&receiver.kind, &receiver.agent_id, receiver.name.as_deref()),
                now
            )
            .unwrap()
            .message_id,
            ready.message_id
        );
    }

    {
        let receiver = agent("sess-receiver", Some("coder"));
        let upstream = agent("sess-upstream", Some("planner"));
        let mut waiting = MessageRecord::new(
            ws.clone(),
            &receiver,
            "after planner".to_owned(),
            DeliveryGate::Done,
        )
        .with_after(vec![after_condition(&upstream, None)]);
        let mut ready = MessageRecord::new(
            ws.clone(),
            &receiver,
            "plain".to_owned(),
            DeliveryGate::Done,
        );
        waiting.message_id = message_id(1);
        ready.message_id = message_id(2);
        let pending = [waiting.clone(), ready.clone()];

        assert!(!waiting.is_deliverable(now));
        assert_eq!(
            queue_head(
                pending.iter(),
                AgentCardRef::new(&receiver.kind, &receiver.agent_id, receiver.name.as_deref()),
                now
            )
            .unwrap()
            .message_id,
            ready.message_id
        );
    }

    {
        let receiver = agent("real-session", Some("lucid-atlas"));
        let mut deferred =
            MessageRecord::new(ws.clone(), &receiver, "old".to_owned(), DeliveryGate::Done);
        deferred.message_id = message_id(1);
        deferred.retry_after = Some(now + jiff::SignedDuration::from_secs(60));
        let mut newer = MessageRecord::new(ws, &receiver, "new".to_owned(), DeliveryGate::Done);
        newer.message_id = message_id(2);
        let pending = [deferred.clone(), newer];

        assert_eq!(
            queue_head(
                pending.iter(),
                AgentCardRef::new(&receiver.kind, &receiver.agent_id, receiver.name.as_deref()),
                now
            )
            .unwrap()
            .message_id,
            deferred.message_id
        );
    }
}

#[test]
fn in_flight_claim_selects_unexpired_claims_and_sent_prompts_for_the_card() {
    let now = Timestamp::from_second(1_700_000_100).unwrap();
    let receiver = agent("receiver", Some("coder"));
    let provisional = agent("launch_1", Some("coder"));
    let other = agent("other", Some("reviewer"));
    let mut other_kind = receiver.clone();
    other_kind.kind = AgentKind::new_unchecked("codex");

    for (claim_agent, status, gate, last_attempt_at, selected) in [
        (
            &receiver,
            MessageStatus::Claimed,
            DeliveryGate::Done,
            Some(now),
            true,
        ),
        (
            &receiver,
            MessageStatus::Claimed,
            DeliveryGate::Any,
            Some(now - CLAIM_TTL + Duration::from_secs(1)),
            true,
        ),
        (
            &receiver,
            MessageStatus::Claimed,
            DeliveryGate::Done,
            Some(now - CLAIM_TTL),
            false,
        ),
        (
            &receiver,
            MessageStatus::Claimed,
            DeliveryGate::Done,
            Some(now - CLAIM_TTL - Duration::from_secs(1)),
            false,
        ),
        (
            &receiver,
            MessageStatus::Claimed,
            DeliveryGate::Resume,
            Some(now),
            false,
        ),
        (
            &other,
            MessageStatus::Claimed,
            DeliveryGate::Done,
            Some(now),
            false,
        ),
        (
            &other_kind,
            MessageStatus::Claimed,
            DeliveryGate::Done,
            Some(now),
            false,
        ),
        (
            &provisional,
            MessageStatus::Claimed,
            DeliveryGate::Done,
            Some(now),
            true,
        ),
        (
            &receiver,
            MessageStatus::Queued,
            DeliveryGate::Done,
            Some(now),
            false,
        ),
        (
            &receiver,
            MessageStatus::Sent,
            DeliveryGate::Done,
            Some(now),
            true,
        ),
        (
            &receiver,
            MessageStatus::Sent,
            DeliveryGate::Done,
            None,
            true,
        ),
        (
            &receiver,
            MessageStatus::Claimed,
            DeliveryGate::Done,
            None,
            false,
        ),
    ] {
        let mut message = delivery_message(1, claim_agent, gate, None);
        message.status = status;
        message.last_attempt_at = last_attempt_at;
        assert_eq!(
            in_flight_claim(
                [&message],
                AgentCardRef::new(&receiver.kind, &receiver.agent_id, receiver.name.as_deref()),
                now
            ),
            selected.then_some(&message),
            "{message:?}"
        );
    }

    for (claim_agent, gate, body, selected) in [
        (&receiver, DeliveryGate::Done, MessageBody::Command, false),
        (&receiver, DeliveryGate::Resume, MessageBody::Prompt, false),
        (&other, DeliveryGate::Done, MessageBody::Prompt, false),
        (&provisional, DeliveryGate::Any, MessageBody::Prompt, true),
    ] {
        let mut message = delivery_message(1, claim_agent, gate, None).with_body(body);
        message.status = MessageStatus::Sent;
        message.last_attempt_at = Some(now - CLAIM_TTL);
        assert_eq!(
            in_flight_claim(
                [&message],
                AgentCardRef::new(&receiver.kind, &receiver.agent_id, receiver.name.as_deref()),
                now
            ),
            selected.then_some(&message),
            "{message:?}"
        );
    }
}

#[test]
fn older_ready_blocker_names_claimed_and_sent_prompt_fifo_holds() {
    let now = Timestamp::from_second(1_700_000_100).unwrap();
    let receiver = agent("receiver", Some("coder"));
    let head = delivery_message(3, &receiver, DeliveryGate::Done, None);
    let queued = delivery_message(2, &receiver, DeliveryGate::Done, None);
    for status in [MessageStatus::Sent, MessageStatus::Claimed] {
        let mut blocker = delivery_message(1, &receiver, DeliveryGate::Any, None);
        blocker.status = status;
        blocker.last_attempt_at = Some(now);
        assert_eq!(
            older_ready_blocker([&queued, &head, &blocker], &head, now),
            Some(&blocker)
        );
        blocker.not_before = Some(now + Duration::from_secs(60));
        let expected = match status {
            MessageStatus::Sent => &blocker,
            _ => &queued,
        };
        assert_eq!(
            older_ready_blocker([&blocker, &queued], &head, now),
            Some(expected),
            "only an open hold yields the lane while unready"
        );
    }
    let mut command =
        delivery_message(1, &receiver, DeliveryGate::Done, None).with_body(MessageBody::Command);
    command.status = MessageStatus::Sent;
    assert!(older_ready_blocker([&command], &head, now).is_none());
}

#[test]
fn a_forced_keepalive_passes_queued_records_but_not_a_write_in_flight() {
    let now = Timestamp::from_second(1_700_000_100).unwrap();
    let receiver = agent("receiver", Some("coder"));
    let mut held = delivery_message(1, &receiver, DeliveryGate::Done, None);
    held.typing_hold = Some(TypingHold {
        until: now + Duration::from_secs(30),
        replay: None,
        force: false,
    });
    let queued = delivery_message(2, &receiver, DeliveryGate::Done, None);
    let ping = delivery_message(3, &receiver, DeliveryGate::Done, None);
    let follower = delivery_message(4, &receiver, DeliveryGate::Done, None);
    let observed = [false, true].map(|forced_keepalive| {
        let mut live = [held.clone(), queued.clone(), ping.clone(), follower.clone()];
        live[2].forced_keepalive = forced_keepalive;
        (
            delivery_batch_indices(&live, &live[2].message_id, AgentStatus::Idle, now),
            older_ready_blocker(&live, &live[2], now).map(|m| m.message_id.clone()),
        )
    });
    assert_eq!(
        observed,
        [(None, Some(held.message_id.clone())), (Some(vec![2]), None)],
        "a polite ping keeps its FIFO turn; a forced one claims alone ahead of queued records"
    );
    for status in [MessageStatus::Claimed, MessageStatus::Sent] {
        let mut in_flight = held.clone();
        in_flight.status = status;
        in_flight.last_attempt_at = Some(now);
        let mut forced = ping.clone();
        forced.forced_keepalive = true;
        let live = [in_flight.clone(), forced.clone()];
        assert_eq!(
            (
                delivery_batch_indices(&live, &forced.message_id, AgentStatus::Idle, now),
                older_ready_blocker(&live, &forced, now).map(|m| m.message_id.clone()),
            ),
            (None, Some(in_flight.message_id.clone())),
            "a {status:?} record ahead still holds the forced ping"
        );
    }
}

#[test]
fn compaction_command_and_continue_order_across_all_rank_pairs() {
    let now = Timestamp::from_second(1_700_000_100).unwrap();
    let receiver = agent("receiver", Some("coder"));
    let card = AgentCardRef::new(&receiver.kind, &receiver.agent_id, Some("coder"));

    let make = |kind: &str, id: u64, updated_at: Timestamp| {
        let mut record = delivery_message(id, &receiver, DeliveryGate::Done, None);
        record.updated_at = updated_at;
        match kind {
            "keepalive" => record.forced_keepalive = true,
            "command" => record = record.with_body(MessageBody::Command),
            "ordinary" => {}
            "continue" => record.soft_compact = Some(SoftCompactStep::Continue),
            _ => unreachable!(),
        }
        record
    };

    let ranks = ["keepalive", "command", "ordinary", "continue"];
    for (hi_idx, hi) in ranks.iter().enumerate() {
        for lo in &ranks[hi_idx + 1..] {
            for hi_first in [true, false] {
                let (hi_id, lo_id) = if hi_first { (1, 2) } else { (2, 1) };
                let hi_rec = make(hi, hi_id, now + Duration::from_secs(10));
                let lo_rec = make(lo, lo_id, now);
                let live = if hi_first {
                    vec![hi_rec.clone(), lo_rec.clone()]
                } else {
                    vec![lo_rec.clone(), hi_rec.clone()]
                };
                let hi_pos = if hi_first { 0 } else { 1 };
                assert_eq!(
                    queue_head(live.iter(), card, now).map(|m| &m.message_id),
                    Some(&hi_rec.message_id),
                    "{hi}({hi_id}) must outrank {lo}({lo_id}) in queue_head"
                );
                assert_eq!(
                    delivery_batch_indices(&live, &hi_rec.message_id, AgentStatus::Idle, now),
                    Some(vec![hi_pos]),
                    "{hi}({hi_id}) must be claimed alone ahead of {lo}({lo_id})"
                );
                assert_eq!(
                    delivery_batch_indices(&live, &lo_rec.message_id, AgentStatus::Idle, now),
                    None,
                    "{lo}({lo_id}) must be refused while {hi}({hi_id}) waits"
                );
                assert_eq!(
                    older_ready_blocker(&live, &hi_rec, now),
                    None,
                    "{hi}({hi_id}) has no blocker against {lo}({lo_id})"
                );
                assert_eq!(
                    older_ready_blocker(&live, &lo_rec, now).map(|m| &m.message_id),
                    Some(&hi_rec.message_id),
                    "{lo}({lo_id}) names {hi}({hi_id}) as blocker"
                );
                assert_eq!(
                    queue_wake_deadline(&live, now),
                    Some(hi_rec.updated_at),
                    "wake deadline follows the ranked head {hi}({hi_id}), not follower {lo}({lo_id})"
                );
            }
        }
    }

    let prompt_a = make("ordinary", 1, now);
    let prompt_b = make("ordinary", 2, now);
    let command = make("command", 3, now);
    let live = [prompt_a, prompt_b.clone(), command.clone()];
    assert_eq!(
        older_ready_blocker(&live, &prompt_b, now).map(|m| &m.message_id),
        Some(&command.message_id),
        "blocker must name the record typed next"
    );
}

#[test]
fn in_flight_records_hold_by_id_and_by_rank() {
    let now = Timestamp::from_second(1_700_000_100).unwrap();
    let receiver = agent("receiver", Some("coder"));

    for status in [MessageStatus::Claimed, MessageStatus::Sent] {
        let mut older_prompt = delivery_message(1, &receiver, DeliveryGate::Done, None);
        older_prompt.status = status;
        older_prompt.last_attempt_at = Some(now);
        older_prompt.last_sent_at = Some(now);
        let command = delivery_message(2, &receiver, DeliveryGate::Done, None)
            .with_body(MessageBody::Command);
        let live = [older_prompt.clone(), command.clone()];
        assert_eq!(
            (
                delivery_batch_indices(&live, &command.message_id, AgentStatus::Idle, now),
                older_ready_blocker(&live, &command, now).map(|m| m.message_id.clone()),
            ),
            (None, Some(older_prompt.message_id.clone())),
            "older {status:?} prompt must hold newer compaction command"
        );

        let mut continuation = delivery_message(1, &receiver, DeliveryGate::Done, None);
        continuation.soft_compact = Some(SoftCompactStep::Continue);
        let mut younger_prompt = delivery_message(2, &receiver, DeliveryGate::Done, None);
        younger_prompt.status = status;
        younger_prompt.last_attempt_at = Some(now);
        younger_prompt.last_sent_at = Some(now);
        let live = [continuation.clone(), younger_prompt.clone()];
        assert_eq!(
            (
                delivery_batch_indices(&live, &continuation.message_id, AgentStatus::Idle, now),
                older_ready_blocker(&live, &continuation, now).map(|m| m.message_id.clone()),
            ),
            (None, Some(younger_prompt.message_id.clone())),
            "younger {status:?} prompt must hold older continue"
        );

        let mut in_flight_continue = delivery_message(1, &receiver, DeliveryGate::Done, None);
        in_flight_continue.soft_compact = Some(SoftCompactStep::Continue);
        in_flight_continue.status = status;
        in_flight_continue.last_attempt_at = Some(now);
        in_flight_continue.last_sent_at = Some(now);
        let newer_prompt = delivery_message(2, &receiver, DeliveryGate::Done, None);
        let live = [in_flight_continue.clone(), newer_prompt.clone()];
        assert_eq!(
            (
                delivery_batch_indices(&live, &newer_prompt.message_id, AgentStatus::Idle, now),
                older_ready_blocker(&live, &newer_prompt, now).map(|m| m.message_id.clone()),
            ),
            (None, Some(in_flight_continue.message_id.clone())),
            "older {status:?} continue must hold newer prompt"
        );
    }
}

#[test]
fn compaction_continue_never_batches_or_blocks_fresh_sends_while_queued() {
    let now = Timestamp::from_second(1_700_000_100).unwrap();
    let receiver = agent("receiver", Some("coder"));
    let card = AgentCardRef::new(&receiver.kind, &receiver.agent_id, Some("coder"));

    let mut continuation = delivery_message(2, &receiver, DeliveryGate::Done, None);
    continuation.soft_compact = Some(SoftCompactStep::Continue);
    assert!(!continuation.batchable());

    let before = delivery_message(1, &receiver, DeliveryGate::Done, None);
    let after = delivery_message(3, &receiver, DeliveryGate::Done, None);
    let live = [before.clone(), continuation.clone(), after.clone()];
    assert_eq!(
        delivery_batch_indices(&live, &before.message_id, AgentStatus::Idle, now),
        Some(vec![0, 2]),
        "follower walk must step over a queued continue"
    );

    let mut earlier_continue = continuation.clone();
    earlier_continue.message_id = message_id(1);
    let first_after = delivery_message(2, &receiver, DeliveryGate::Done, None);
    let second_after = delivery_message(3, &receiver, DeliveryGate::Done, None);
    let live_after = [earlier_continue, first_after.clone(), second_after];
    assert_eq!(
        queue_head(live_after.iter(), card, now).map(|m| &m.message_id),
        Some(&first_after.message_id)
    );
    assert_eq!(
        delivery_batch_indices(&live_after, &first_after.message_id, AgentStatus::Idle, now),
        Some(vec![1, 2])
    );

    let mut claimed_continue = continuation.clone();
    claimed_continue.status = MessageStatus::Claimed;
    claimed_continue.last_attempt_at = Some(now);
    let live_claimed = [before.clone(), claimed_continue.clone(), after];
    assert_eq!(
        delivery_batch_indices(&live_claimed, &before.message_id, AgentStatus::Idle, now),
        Some(vec![0]),
        "a claimed continue must stop the follower walk"
    );

    assert_eq!(
        fresh_boundary_blocker([&continuation].into_iter(), card, now),
        None
    );
    for status in [MessageStatus::Claimed, MessageStatus::Sent] {
        let mut in_flight = continuation.clone();
        in_flight.status = status;
        in_flight.last_attempt_at = Some(now);
        in_flight.last_sent_at = Some(now);
        assert_eq!(
            fresh_boundary_blocker([&in_flight].into_iter(), card, now),
            Some(&in_flight),
            "fresh send must park behind a {status:?} continue"
        );
    }
    assert_eq!(
        fresh_boundary_blocker([&continuation, &before].into_iter(), card, now),
        Some(&before)
    );
}

#[test]
fn overdue_sent_prompt_releases_boundary_batch_without_reconciliation() {
    let now = Timestamp::from_second(1_700_000_100).unwrap();
    let receiver = agent("receiver", Some("coder"));
    let head = delivery_message(2, &receiver, DeliveryGate::Done, None);
    for (sent, held) in sent_hold_cases(now, &receiver) {
        assert_eq!(
            delivery_batch_indices(
                &[sent, head.clone()],
                &head.message_id,
                AgentStatus::Idle,
                now,
            ),
            (!held).then_some(vec![1]),
        );
    }
}

#[test]
fn overdue_sent_prompt_releases_older_ready_blocker_without_reconciliation() {
    let now = Timestamp::from_second(1_700_000_100).unwrap();
    let receiver = agent("receiver", Some("coder"));
    let head = delivery_message(2, &receiver, DeliveryGate::Done, None);
    for (sent, held) in sent_hold_cases(now, &receiver) {
        assert_eq!(
            older_ready_blocker([&sent], &head, now),
            held.then_some(&sent),
        );
    }
}

#[test]
fn overdue_sent_prompt_releases_in_flight_claim_without_reconciliation() {
    let now = Timestamp::from_second(1_700_000_100).unwrap();
    let receiver = agent("receiver", Some("coder"));
    for (sent, held) in sent_hold_cases(now, &receiver) {
        assert_eq!(
            in_flight_claim(
                [&sent],
                AgentCardRef::new(&receiver.kind, &receiver.agent_id, receiver.name.as_deref()),
                now
            ),
            held.then_some(&sent),
        );
    }
}

fn sent_hold_cases(now: Timestamp, receiver: &AgentState) -> Vec<(MessageRecord, bool)> {
    let mut overdue = delivery_message(1, receiver, DeliveryGate::Done, None).with_sender(
        MessageSender::Harness {
            notice: HarnessNotice::Wait,
        },
    );
    overdue.status = MessageStatus::Sent;
    overdue.updated_at = now - overdue.body.delivery_window() - Duration::from_millis(1);
    overdue.last_sent_at = Some(overdue.updated_at);
    let mut fallback = overdue.clone();
    fallback.last_sent_at = None;
    let mut at_deadline = overdue.clone();
    at_deadline.last_sent_at = Some(overdue.updated_at + Duration::from_millis(1));
    let mut fresh = overdue.clone();
    fresh.last_sent_at = Some(overdue.updated_at + Duration::from_millis(2));
    let mut compacting = overdue.clone();
    compacting.retry_after = Some(now + Duration::from_secs(30));
    let mut deferral_expired = compacting.clone();
    deferral_expired.retry_after = Some(now);
    vec![
        (overdue, false),
        (fallback, false),
        (at_deadline, false),
        (fresh, true),
        (compacting, true),
        (deferral_expired, false),
    ]
}

#[test]
fn sent_prompt_holds_boundary_batch_until_acknowledged() {
    let now = Timestamp::from_second(1_700_000_100).unwrap();
    let receiver = agent("receiver", Some("coder"));
    let mut sent = delivery_message(1, &receiver, DeliveryGate::Done, None);
    sent.status = MessageStatus::Sent;
    let command =
        delivery_message(2, &receiver, DeliveryGate::Done, None).with_body(MessageBody::Command);

    assert!(
        delivery_batch_indices(
            &[sent.clone(), command.clone()],
            &command.message_id,
            AgentStatus::Idle,
            now,
        )
        .is_none(),
        "an unacknowledged prompt holds even an idle-reading card"
    );
    let mut deferred = sent.clone();
    deferred.not_before = Some(now + Duration::from_secs(60));
    assert!(
        delivery_batch_indices(
            &[deferred, command.clone()],
            &command.message_id,
            AgentStatus::Idle,
            now,
        )
        .is_none(),
        "a written prompt holds whatever its own readiness"
    );
    let prompt = command.clone().with_body(MessageBody::Prompt);
    for sender in [MessageSender::Human, agent_sender("planner", None)] {
        sent.sender = sender;
        assert!(
            delivery_batch_indices(
                &[sent.clone(), prompt.clone()],
                &prompt.message_id,
                AgentStatus::Idle,
                now,
            )
            .is_none()
        );
    }
    let mut other_card = sent.clone();
    other_card.agent_id = "other".into();
    other_card.agent_name = Some("reviewer".to_owned());
    let mut resume = sent.clone();
    resume.gate = DeliveryGate::Resume;
    for non_blocker in [sent.with_body(MessageBody::Command), other_card, resume] {
        assert_eq!(
            delivery_batch_indices(
                &[non_blocker, prompt.clone()],
                &prompt.message_id,
                AgentStatus::Idle,
                now,
            ),
            Some(vec![1])
        );
    }
}

#[test]
fn delivery_batch_selector_pins_fifo_lanes_and_compatible_prefix() {
    let now = Timestamp::from_second(1_700_000_100).unwrap();
    let receiver = agent("receiver", Some("coder"));
    let other = agent("other", Some("reviewer"));

    let head = delivery_message(2, &receiver, DeliveryGate::Done, Some("same"));
    assert!(delivery_batch_indices(&[], &head.message_id, AgentStatus::Idle, now).is_none());
    let mut sent = head.clone();
    sent.status = MessageStatus::Sent;
    assert!(delivery_batch_indices(&[sent], &head.message_id, AgentStatus::Idle, now).is_none());
    let mut recently_claimed = head.clone();
    recently_claimed.last_attempt_at = Some(now);
    assert!(
        delivery_batch_indices(
            &[recently_claimed],
            &head.message_id,
            AgentStatus::Idle,
            now,
        )
        .is_none()
    );

    for blocker_status in [MessageStatus::Queued, MessageStatus::Claimed] {
        let mut blocker = delivery_message(1, &receiver, DeliveryGate::Any, Some("same"));
        blocker.status = blocker_status;
        assert!(
            delivery_batch_indices(
                &[blocker, head.clone()],
                &head.message_id,
                AgentStatus::Idle,
                now,
            )
            .is_none(),
            "older {blocker_status:?} same-lane record blocks"
        );
    }

    let unrelated_card = delivery_message(1, &other, DeliveryGate::Done, Some("same"));
    let unrelated_lane = delivery_message(2, &receiver, DeliveryGate::Resume, Some("same"));
    let mut future = delivery_message(3, &receiver, DeliveryGate::Done, Some("same"));
    future.not_before = Some(now + Duration::from_secs(60));
    let head = delivery_message(4, &receiver, DeliveryGate::Done, Some("same"));
    let compatible = delivery_message(5, &receiver, DeliveryGate::Any, Some("same"));
    let mut blocked = delivery_message(6, &receiver, DeliveryGate::Done, Some("same"));
    blocked.after.push(AfterCondition {
        kind: AgentKind::new_unchecked("codex"),
        agent_id: "upstream".into(),
        agent_name: None,
        launch_id: None,
        address: "@upstream".to_owned(),
        met_at: None,
    });
    let after_blocked = delivery_message(7, &receiver, DeliveryGate::Done, Some("same"));
    let other_channel = delivery_message(8, &receiver, DeliveryGate::Done, Some("other"));
    let back_in_channel = delivery_message(9, &receiver, DeliveryGate::Done, Some("same"));
    let live = vec![
        unrelated_card,
        unrelated_lane,
        future,
        head.clone(),
        compatible,
        blocked,
        after_blocked,
        other_channel,
        back_in_channel,
    ];
    let selected = delivery_batch_indices(&live, &head.message_id, AgentStatus::Idle, now).unwrap();
    assert_eq!(selected, vec![3, 4, 6, 7, 8]);

    let head = delivery_message(1, &receiver, DeliveryGate::Done, None);
    let mut expired = delivery_message(2, &receiver, DeliveryGate::Done, None);
    expired.status = MessageStatus::Claimed;
    expired.last_attempt_at = Some(now - CLAIM_TTL);
    let mut unexpired = delivery_message(3, &receiver, DeliveryGate::Done, None);
    unexpired.status = MessageStatus::Claimed;
    unexpired.last_attempt_at = Some(now);
    let tail = delivery_message(4, &receiver, DeliveryGate::Done, None);
    assert_eq!(
        delivery_batch_indices(
            &[head.clone(), expired, unexpired, tail],
            &head.message_id,
            AgentStatus::Idle,
            now,
        )
        .unwrap(),
        vec![0, 1]
    );

    let resume = delivery_message(1, &receiver, DeliveryGate::Resume, None);
    let resume_tail = delivery_message(2, &receiver, DeliveryGate::Resume, None);
    assert_eq!(
        delivery_batch_indices(
            &[resume.clone(), resume_tail],
            &resume.message_id,
            AgentStatus::Paused,
            now,
        )
        .unwrap(),
        vec![0]
    );

    let head = delivery_message(1, &receiver, DeliveryGate::Any, None);
    let closed_gate = delivery_message(2, &receiver, DeliveryGate::Done, None);
    let tail = delivery_message(3, &receiver, DeliveryGate::Any, None);
    assert_eq!(
        delivery_batch_indices(
            &[head.clone(), closed_gate, tail],
            &head.message_id,
            AgentStatus::Failed,
            now,
        )
        .unwrap(),
        vec![0]
    );
}

fn message_id(value: u64) -> MessageId {
    MessageId::parse(&format!("msg_{value:016}")).unwrap()
}

fn delivery_message(
    id: u64,
    agent: &AgentState,
    gate: DeliveryGate,
    channel: Option<&str>,
) -> MessageRecord {
    let mut message = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-message")),
        agent,
        format!("message {id}"),
        gate,
    )
    .with_channel(channel.map(crate::ids::LaneName::dashed));
    message.message_id = message_id(id);
    message
}

pub(crate) fn agent_sender(role: &str, channel: Option<&str>) -> MessageSender {
    MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("codex"),
        name: None,
        profile: None,
        role: Some(role.to_owned()),
        channel: channel.map(crate::ids::LaneName::dashed),
    }
}

pub(crate) fn agent(id: &str, name: Option<&str>) -> AgentState {
    let mut agent = AgentState::stub("claude", id, AgentStatus::Idle);
    agent.name = name.map(ToOwned::to_owned);
    agent
}

pub(crate) fn condition_snapshot(
    agents: Vec<AgentState>,
) -> crate::store::snapshot::SidebarSnapshot {
    crate::store::snapshot::SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-message")),
        agents,
        Timestamp::now(),
    )
}

pub(crate) fn after_condition(agent: &AgentState, met_at: Option<Timestamp>) -> AfterCondition {
    AfterCondition {
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        agent_name: agent.name.clone(),
        launch_id: None,
        address: format!("@{}", agent.name.as_deref().unwrap_or(agent.kind.as_str())),
        met_at,
    }
}

pub(crate) fn when_condition(
    agent: &AgentState,
    status: AgentStatus,
    dwell_secs: u64,
    met_at: Option<Timestamp>,
) -> WhenCondition {
    WhenCondition {
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        agent_name: agent.name.clone(),
        launch_id: None,
        address: format!("@{}", agent.name.as_deref().unwrap_or(agent.kind.as_str())),
        status,
        dwell_secs,
        met_at,
    }
}

const OLD_USER_HEADER: &str = concat!("Type: USER", "_MESSAGE\nFrom: @", "user\nContent:\n");

#[test]
fn align_submitted_prompt_finds_a_bare_human_record_inside_composer_text() {
    let recipient = agent("session-recipient", None);
    let record = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-target-test")),
        &recipient,
        "ship it".to_owned(),
        crate::store::message::DeliveryGate::Done,
    );
    assert_eq!(record.sender, MessageSender::Human);
    for (prompt, leading, trailing) in [
        ("ship it", None, None),
        ("first: ship it", Some("first:"), None),
        ("ship it, then rest", None, Some(", then rest")),
        ("so ship it now", Some("so"), Some("now")),
    ] {
        assert_eq!(
            align_submitted_prompt(prompt, &[&record]),
            Some((leading, vec!["ship it"], trailing)),
            "{prompt}"
        );
    }
    let old = format!("{OLD_USER_HEADER}ship it");
    assert_eq!(
        align_submitted_prompt(&old, &[&record]),
        Some((Some(OLD_USER_HEADER.trim()), vec!["ship it"], None)),
        "an older binary's headered paste confirms with the header as stray bytes"
    );
    assert_eq!(align_submitted_prompt("ship", &[&record]), None);
    assert_eq!(align_submitted_prompt("unrelated", &[&record]), None);
    for prompt in [
        "Type: AGENT_MESSAGE\nFrom: @coder\nContent:\nplease ship it today",
        "Type: AGENT_MESSAGE\nFrom: @coder\nContent:\nship it today",
        "Type: STAGE\nFrom: @rimz\nContent:\nyou may\nship it",
    ] {
        assert_eq!(
            align_submitted_prompt(prompt, &[&record]),
            None,
            "the user's text inside another sender's block is not its paste: {prompt}"
        );
    }
}

#[test]
fn align_submitted_prompt_consumes_harness_report_header() {
    let recipient = agent("session-recipient", None);
    for (notice, header_type) in [
        (HarnessNotice::SubagentReport, "SUBAGENT_REPORT"),
        (HarnessNotice::AgentReport, "AGENT_REPORT"),
        (HarnessNotice::TeamReport, "TEAM_REPORT"),
        (HarnessNotice::Wait, "WAIT"),
        (HarnessNotice::Signal, "SIGNAL"),
        (HarnessNotice::Stage, "STAGE"),
        (HarnessNotice::Deadline, "DEADLINE"),
    ] {
        let record = MessageRecord::new(
            WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-target-test")),
            &recipient,
            "ship it".to_owned(),
            crate::store::message::DeliveryGate::Done,
        )
        .with_sender(MessageSender::Harness { notice });
        let prompt = format!("Type: {header_type}\nFrom: @rimz\nContent:\nship it");
        if header_type == "DEADLINE" {
            assert_eq!(
                parse_message_header(&prompt),
                Some((
                    HeaderKind::Notice(HarnessNotice::Deadline),
                    "@rimz".into(),
                    "ship it".into()
                ))
            );
        }

        let (leading, segments, trailing) =
            align_submitted_prompt(&prompt, &[&record]).expect("aligned prompt");
        assert_eq!((leading, trailing), (None, None));
        assert_eq!(segments, vec![prompt.as_str()]);
        let mixed = format!("before{prompt}after");
        let (leading, segments, trailing) =
            align_submitted_prompt(&mixed, &[&record]).expect("embedded notice");
        assert_eq!((leading, trailing), (Some("before"), Some("after")));
        assert_eq!(segments, vec![prompt.as_str()]);
        assert_eq!(
            align_submitted_prompt(&prompt.replace("@rimz", "@other"), &[&record]),
            None
        );
        assert_eq!(
            align_submitted_prompt(&prompt.replace("ship it", "ship"), &[&record]),
            None
        );
    }
}

#[test]
fn fleet_reports_keep_durable_names_and_batch() {
    for (notice, name) in [
        (HarnessNotice::SubagentReport, "subagent_report"),
        (HarnessNotice::AgentReport, "agent_report"),
        (HarnessNotice::TeamReport, "team_report"),
    ] {
        let stored = serde_json::json!(name);
        assert_eq!(
            serde_json::from_value::<HarnessNotice>(stored.clone()).unwrap(),
            notice
        );
        assert_eq!(serde_json::to_value(&notice).unwrap(), stored);
        let record = MessageRecord::new(
            WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-target-test")),
            &agent("recipient", None),
            "settled".into(),
            DeliveryGate::Done,
        )
        .with_sender(MessageSender::Harness { notice });
        assert!(record.batchable(), "{name}");
    }
}

#[test]
fn stalled_notice_is_typed_batchable_and_not_a_fleet_digest() {
    let notice: HarnessNotice =
        serde_json::from_value(serde_json::json!("subagent_stalled")).unwrap();
    assert!(
        !matches!(notice, HarnessNotice::Other(_)),
        "a stall has its own notice type"
    );
    assert!(!notice.is_fleet_digest());
    assert_eq!(notice.header_type(), "SUBAGENT_STALLED");
    assert_eq!(serde_json::to_value(&notice).unwrap(), "subagent_stalled");
    let sender = MessageSender::Harness { notice };
    assert_eq!(
        sender.section_origin(),
        SectionOrigin::Notice("@rimz".to_owned())
    );
    let record = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-target-test")),
        &agent("recipient", None),
        "silent".into(),
        DeliveryGate::Done,
    )
    .with_sender(sender);
    assert!(record.batchable());
}

#[test]
fn align_submitted_prompt_separates_stray_composer_text() {
    let recipient = agent("session-recipient", None);
    let first = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-target-test")),
        &recipient,
        "first".to_owned(),
        crate::store::message::DeliveryGate::Done,
    );
    let second = MessageRecord::new(
        first.workspace_id.clone(),
        &recipient,
        "second".to_owned(),
        crate::store::message::DeliveryGate::Done,
    );
    let prompt = "noted first then first\n\nsecond after";

    let (leading, segments, trailing) =
        align_submitted_prompt(prompt, &[&first, &second]).expect("embedded batch aligned");
    assert_eq!(leading, Some("noted first then"));
    assert_eq!(segments, vec!["first", "second"]);
    assert_eq!(trailing, Some("after"));
}

#[test]
fn labeled_agent_batch_aligns_and_strips_labels() {
    let recipient = agent("session-recipient", None);
    let mut first = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-target-test")),
        &recipient,
        "first".to_owned(),
        DeliveryGate::Done,
    );
    first.sender = MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: Some("calm-fox".to_owned()),
        profile: Some("planner".to_owned()),
        role: None,
        channel: Some(crate::ids::LaneName::dashed("docs")),
    };
    let second = MessageRecord::new(
        first.workspace_id.clone(),
        &recipient,
        "second".to_owned(),
        DeliveryGate::Done,
    );
    let labeled = "Type: AGENT_MESSAGE\nFrom: @calm-fox#docs (planner)\nContent:\nfirst";
    let prompt = format!("second\n\n{labeled}");
    let (leading, segments, trailing) =
        align_submitted_prompt(&prompt, &[&first, &second]).expect("labeled batch aligns");
    assert_eq!(leading, None);
    assert_eq!(trailing, None);
    assert_eq!(segments, ["second", labeled]);
    assert_eq!(parse_message_header(segments[0]), None);
    assert_eq!(
        parse_message_header(segments[1]),
        Some((
            HeaderKind::Agent,
            "@calm-fox#docs".to_owned(),
            "first".to_owned()
        ))
    );
    assert_eq!(
        align_submitted_prompt(&format!("{labeled}\n\nsecond"), &[&first, &second]),
        None,
        "the queue order is not the paste order"
    );
}

#[test]
fn paste_order_leads_with_the_users_prompts_in_queue_order() {
    let recipient = agent("sess", None);
    let record =
        |id, sender| delivery_message(id, &recipient, DeliveryGate::Done, None).with_sender(sender);
    let agent_first = record(1, agent_sender("coder", None));
    let human_first = record(2, MessageSender::Human);
    let system = record(3, MessageSender::System);
    let human_second = record(4, MessageSender::Human);
    let notice = record(
        5,
        MessageSender::Harness {
            notice: HarnessNotice::Stage,
        },
    );
    let ids = |order: Vec<&MessageRecord>| {
        order
            .into_iter()
            .map(|record| record.message_id.clone())
            .collect::<Vec<_>>()
    };
    let queue = [&agent_first, &human_first, &system, &human_second, &notice];
    assert_eq!(
        ids(paste_order(queue)),
        [&human_first, &human_second, &agent_first, &system, &notice]
            .map(|record| record.message_id.clone())
    );
    let owned = [agent_first.clone(), system.clone(), notice.clone()];
    assert_eq!(
        ids(paste_order(&owned)),
        owned.each_ref().map(|record| record.message_id.clone()),
        "a batch with no user prompt keeps its queue order"
    );
}

#[test]
fn mixed_batch_aligns_and_classifies_with_the_user_first() {
    let recipient = agent("sess", None);
    let mut review = delivery_message(1, &recipient, DeliveryGate::Done, None)
        .with_sender(agent_sender("coder", None));
    review.text = "review".to_owned();
    let mut hello = delivery_message(2, &recipient, DeliveryGate::Done, None);
    hello.text = "say hi".to_owned();
    let mut resume = delivery_message(3, &recipient, DeliveryGate::Done, None)
        .with_sender(MessageSender::System);
    resume.text = "continue".to_owned();
    let agent_block = "Type: AGENT_MESSAGE\nFrom: @coder\nContent:\nreview";
    let prompt = format!("say hi\n\n{agent_block}\n\ncontinue");
    let queue = [&review, &hello, &resume];

    assert_eq!(
        align_submitted_prompt(&prompt, &queue),
        Some((None, vec!["say hi", agent_block, "continue"], None))
    );
    let sections = classify_submitted_prompt(&prompt, &queue, &[]);
    assert_eq!(
        sections
            .iter()
            .map(|section| (
                section.text.as_str(),
                section.origin.clone(),
                section.record.map(|record| &record.message_id)
            ))
            .collect::<Vec<_>>(),
        vec![
            ("say hi", SectionOrigin::Human, Some(&hello.message_id)),
            (
                "review",
                SectionOrigin::Agent("@coder".to_owned()),
                Some(&review.message_id)
            ),
            ("continue", SectionOrigin::Harness, Some(&resume.message_id)),
        ]
    );
    let observation = crate::agents::AgentLifecycleObservation::new(
        Some("sess".into()),
        crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
    );
    let delivered = [review.clone(), hello.clone(), resume.clone()];
    assert!(human_opened_turn(
        &observation,
        &serde_json::Value::Null,
        &sections,
        &delivered,
        false
    ));
    assert!(!prompt_is_harness_delivered(&prompt));

    let in_flight = classify_submitted_prompt("say hi", &[], &[&hello]);
    assert_eq!(
        in_flight[0].record.map(|record| &record.message_id),
        Some(&hello.message_id),
        "a bare section binds to its in-flight user record before acknowledgement"
    );
}

#[test]
fn an_old_user_header_is_the_users_text_and_no_header() {
    let prompt = format!("{OLD_USER_HEADER}ship it");
    assert_eq!(parse_message_header(&prompt), None);
    assert_eq!(split_batched_prompt(&format!("note\n\n{prompt}")).len(), 1);
    let sections = classify_submitted_prompt(&prompt, &[], &[]);
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].origin, SectionOrigin::Human);
    assert_eq!(sections[0].text, prompt);
}

#[test]
fn align_submitted_prompt_rejects_a_truncated_record() {
    let recipient = agent("session-recipient", None);
    let record = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-target-test")),
        &recipient,
        "ship it".to_owned(),
        crate::store::message::DeliveryGate::Done,
    );

    assert_eq!(align_submitted_prompt("ship", &[&record]), None);
}

#[test]
fn align_submitted_prompt_requires_exact_system_text() {
    let recipient = agent("session-recipient", None);
    let record = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-target-test")),
        &recipient,
        "continue".to_owned(),
        crate::store::message::DeliveryGate::Done,
    )
    .with_sender(MessageSender::System);

    assert_eq!(
        align_submitted_prompt("continue", &[&record]),
        Some((None, vec!["continue"], None))
    );
    for prompt in [
        "continue with the refactor",
        "please continue where you left off",
    ] {
        assert_eq!(align_submitted_prompt(prompt, &[&record]), None, "{prompt}");
    }
}

fn every_named_harness_notice() -> Vec<HarnessNotice> {
    let all = vec![
        HarnessNotice::CacheKeepalive,
        HarnessNotice::Deadline,
        HarnessNotice::SubagentReport,
        HarnessNotice::AgentReport,
        HarnessNotice::Wait,
        HarnessNotice::Signal,
        HarnessNotice::Stage,
        HarnessNotice::TeamReport,
        HarnessNotice::SubagentRestarted,
        HarnessNotice::SubagentStalled,
        HarnessNotice::TeamStalled,
        HarnessNotice::StallInterrupt,
        HarnessNotice::MessageUndelivered,
        HarnessNotice::MessageQueued,
        HarnessNotice::WorkflowReport,
    ];
    for notice in &all {
        match notice {
            HarnessNotice::CacheKeepalive
            | HarnessNotice::Deadline
            | HarnessNotice::SubagentReport
            | HarnessNotice::AgentReport
            | HarnessNotice::Wait
            | HarnessNotice::Signal
            | HarnessNotice::Stage
            | HarnessNotice::TeamReport
            | HarnessNotice::SubagentRestarted
            | HarnessNotice::SubagentStalled
            | HarnessNotice::TeamStalled
            | HarnessNotice::StallInterrupt
            | HarnessNotice::MessageUndelivered
            | HarnessNotice::MessageQueued
            | HarnessNotice::WorkflowReport => {}
            HarnessNotice::Other(_) => unreachable!("only named notices are listed"),
        }
    }
    all
}

#[test]
fn every_harness_notice_header_round_trips() {
    let notices = every_named_harness_notice()
        .into_iter()
        .chain([
            HarnessNotice::Other("future_notice".to_owned()),
            HarnessNotice::Other("system_message".to_owned()),
            HarnessNotice::Other("signal_extra".to_owned()),
            HarnessNotice::Other("future_notice_2".to_owned()),
        ])
        .collect::<Vec<_>>();
    let parsed = notices
        .iter()
        .map(|notice| {
            parse_message_header(&format!(
                "Type: {}\nFrom: @rimz\nContent:\nbody",
                notice.header_type()
            ))
        })
        .collect::<Vec<_>>();
    assert!(
        parsed.iter().all(Option::is_some),
        "every written notice must parse: {notices:?} -> {parsed:?}"
    );
    for (notice, parsed) in notices.into_iter().zip(parsed) {
        assert_eq!(
            parsed,
            Some((
                HeaderKind::Notice(notice),
                "@rimz".to_owned(),
                "body".to_owned()
            ))
        );
    }
}

#[test]
fn header_only_notices_preserve_origin() {
    for notice in every_named_harness_notice()
        .into_iter()
        .chain([HarnessNotice::Other("future_notice".to_owned())])
    {
        let prompt = format!(
            "Type: {}\nFrom: @rimz\nContent:\nbody",
            notice.header_type()
        );
        let sections = classify_submitted_prompt(&prompt, &[], &[]);
        let origin = if matches!(
            notice,
            HarnessNotice::SubagentReport
                | HarnessNotice::AgentReport
                | HarnessNotice::TeamReport
                | HarnessNotice::WorkflowReport
        ) {
            SectionOrigin::Subagent("@rimz".to_owned())
        } else {
            SectionOrigin::Notice("@rimz".to_owned())
        };
        assert_eq!(sections.len(), 1, "{notice:?}");
        assert_eq!(sections[0].origin, origin, "{notice:?}");
        assert_eq!(sections[0].text, "body", "{notice:?}");
        assert!(sections[0].record.is_none(), "{notice:?}");
        assert!(prompt_is_harness_delivered(&prompt), "{notice:?}");
    }
    let legacy = "Type: SUBAGENT_REPORT\nFrom: @child\nContent:\nfinished";
    assert_eq!(
        classify_submitted_prompt(legacy, &[], &[])[0].origin,
        SectionOrigin::Subagent("@child".to_owned())
    );
}

#[test]
fn notice_headers_split_unaligned_batches_and_bind_records() {
    let agent_prompt = "Type: AGENT_MESSAGE\nFrom: @coder\nContent:\nfirst";
    let unrelated = delivery_message(1, &agent("sess", None), DeliveryGate::Done, None);
    for notice in every_named_harness_notice()
        .into_iter()
        .chain([HarnessNotice::Other("future_notice".to_owned())])
    {
        let header = notice.header_type();
        let record = delivery_message(2, &agent("sess", None), DeliveryGate::Done, None)
            .with_sender(MessageSender::Harness { notice });
        let notice_prompt = format!("Type: {header}\nFrom: @rimz\nContent:\n{}", record.text);
        let prompt = format!("{agent_prompt}\n\n{notice_prompt}");
        assert_eq!(
            split_batched_prompt(&prompt),
            vec![agent_prompt, notice_prompt.as_str()]
        );
        assert!(align_submitted_prompt(&prompt, &[&unrelated, &record]).is_none());
        let sections = classify_submitted_prompt(&prompt, &[&unrelated, &record], &[]);
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].text, "first");
        assert_eq!(sections[1].origin, record.sender.section_origin());
        assert_eq!(sections[1].text, record.text);
        assert_eq!(
            sections[1].record.map(|record| &record.message_id),
            Some(&record.message_id)
        );
    }
}

#[test]
fn notice_opened_turn_is_not_human() {
    let observation = crate::agents::AgentLifecycleObservation::new(
        Some("sess".into()),
        crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
    );
    for notice in every_named_harness_notice()
        .into_iter()
        .chain([HarnessNotice::Other("future_notice".to_owned())])
    {
        let prompt = format!(
            "Type: {}\nFrom: @rimz\nContent:\nbody",
            notice.header_type()
        );
        let sections = classify_submitted_prompt(&prompt, &[], &[]);
        assert!(
            !human_opened_turn(
                &observation,
                &serde_json::Value::Null,
                &sections,
                &[],
                false
            ),
            "{notice:?} must not open a human turn"
        );
    }
}

#[test]
fn sender_notice_headers_preserve_recorded_origin_and_acknowledgement() {
    for (notice, wire, header) in [
        (
            HarnessNotice::MessageUndelivered,
            "message_undelivered",
            "MESSAGE_UNDELIVERED",
        ),
        (
            HarnessNotice::MessageQueued,
            "message_queued",
            "MESSAGE_QUEUED",
        ),
    ] {
        assert_eq!(notice.header_type(), header);
        assert_eq!(serde_json::to_value(&notice).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<HarnessNotice>(serde_json::json!(wire)).unwrap(),
            notice
        );
        let record = delivery_message(1, &agent("sess", None), DeliveryGate::Done, None)
            .with_sender(MessageSender::Harness { notice });
        let prompt = format!("Type: {header}\nFrom: @rimz\nContent:\n{}", record.text);
        let (_, aligned, _) = align_submitted_prompt(&prompt, &[&record]).unwrap();
        assert_eq!(aligned, vec![prompt.as_str()]);
        let sections = classify_submitted_prompt(&prompt, &[&record], &[]);
        assert_eq!(sections[0].origin, SectionOrigin::Notice("@rimz".into()));
        assert_eq!(sections[0].text, record.text);
        assert_eq!(
            sections[0].record.map(|record| &record.message_id),
            Some(&record.message_id)
        );
    }
}

#[test]
fn every_harness_notice_header_is_indexed_in_user_docs() {
    let guide = include_str!("../../../../../docs/guide/messaging.md");
    let reference = include_str!("../../../../../docs/reference/cli/message.md");
    for notice in every_named_harness_notice() {
        let header = format!("`{}`", notice.header_type());
        assert!(
            guide.contains(&header),
            "docs/guide/messaging.md does not list {header}"
        );
        assert!(
            reference.contains(&header),
            "docs/reference/cli/message.md does not list {header}"
        );
    }
}

#[test]
fn unknown_premise_round_trips_and_holds() {
    let receiver = agent("receiver", None);
    let record = delivery_message(1, &receiver, DeliveryGate::Any, None);
    let mut encoded = serde_json::to_value(&record).unwrap();
    encoded["premises"] = serde_json::json!([
        {"premise": "lifespan", "until": "2025-01-01T00:00:00Z"},
        {"premise": "board_quiet", "board": "/tmp/x", "since": 3},
    ]);
    let decoded: MessageRecord = serde_json::from_value(encoded.clone()).unwrap();
    assert!(matches!(decoded.premises[1], Premise::Other(_)));
    assert_eq!(serde_json::to_value(&decoded).unwrap(), encoded);
    assert_eq!(
        serde_json::to_value(MessageRecord::requeue_from(&decoded)).unwrap()["premises"],
        encoded["premises"]
    );
    let mut unknown_only = decoded;
    unknown_only.premises.remove(0);
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    assert_eq!(unknown_only.broken_row_premise(Some(&receiver), now), None);
    assert_eq!(unknown_only.broken_row_premise(None, now), None);
}

#[test]
fn hand_off_premise_reads_as_unknown_to_an_older_binary() {
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case", tag = "premise")]
    enum OlderPremise {
        Lifespan {
            until: Timestamp,
        },
        #[serde(untagged)]
        Other(serde_json::Value),
    }
    let encoded = serde_json::to_value(Premise::OverHandOffLimit { threshold: 160_000 }).unwrap();
    let older: OlderPremise = serde_json::from_value(encoded.clone()).unwrap();
    assert!(matches!(older, OlderPremise::Other(_)), "{older:?}");
    assert_eq!(serde_json::to_value(&older).unwrap(), encoded);
}

#[test]
fn hand_off_premise_withdraws_below_the_limit_or_on_a_cold_cache() {
    let at = Timestamp::from_second(10_000).unwrap();
    let lifetime = Duration::from_secs(300);
    let record = delivery_message(1, &agent("sess", None), DeliveryGate::Done, None)
        .with_body(MessageBody::Command)
        .with_automated(true)
        .with_premises(vec![Premise::OverHandOffLimit { threshold: 100 }]);
    let row = |occupied: Option<u64>, baseline: Option<u64>, request: Option<Timestamp>| {
        let mut row = agent("sess", None);
        if let Some(tokens) = occupied {
            row.usage.set_tokens(tokens);
        }
        row.last_compact_command_tokens = baseline;
        row.pinged_at = request;
        row
    };
    let below = Some("agent is no longer over the hand-off limit".to_owned());
    let cold = Some("agent's prompt cache went cold before the compaction was typed".to_owned());
    let warm = at + lifetime - Duration::from_secs(1);
    let judge =
        |row: &AgentState, ttl: Option<Duration>, now| record.lapsed_hand_off(row, |_| ttl, now);
    assert_eq!(
        judge(&row(Some(100), None, Some(at)), Some(lifetime), warm),
        None
    );
    assert_eq!(
        judge(&row(Some(99), None, Some(at)), Some(lifetime), warm),
        below
    );
    assert_eq!(
        judge(&row(None, None, Some(at)), Some(lifetime), warm),
        below
    );
    assert_eq!(
        judge(&row(Some(150), Some(150), Some(at)), Some(lifetime), warm),
        below
    );
    assert_eq!(
        judge(&row(Some(150), Some(120), Some(at)), Some(lifetime), warm),
        None
    );
    assert_eq!(
        judge(
            &row(Some(150), None, Some(at)),
            Some(lifetime),
            at + lifetime
        ),
        cold
    );
    assert_eq!(
        judge(&row(Some(150), None, Some(at)), None, at + lifetime * 100),
        None
    );
    assert_eq!(
        judge(
            &row(Some(150), None, None),
            Some(lifetime),
            at + lifetime * 100
        ),
        None
    );
    let mut open = row(Some(50), None, Some(at));
    open.status = AgentStatus::Running;
    assert_eq!(judge(&open, Some(lifetime), at + lifetime * 100), None);
    let mut asking = open.clone();
    asking.status = AgentStatus::Waiting;
    assert_eq!(judge(&asking, Some(lifetime), at + lifetime * 100), None);
    let mut background = open.clone();
    background.phase = crate::agents::TurnPhase::Parked;
    assert_eq!(judge(&background, Some(lifetime), warm), below);
    let mut limited = open.clone();
    limited.last_activity = at;
    let mut context = crate::agents::AgentContext::new("claude", at);
    context.turn_error = Some(crate::agents::context::AgentTurnError {
        at: at + Duration::from_secs(1),
        ..Default::default()
    });
    limited.context = Some(context);
    assert_eq!(judge(&limited, Some(lifetime), warm), below);
    let plain = record.clone().with_premises(Premise::NONE);
    assert_eq!(
        plain.lapsed_hand_off(
            &row(None, None, Some(at)),
            |_| Some(lifetime),
            at + lifetime
        ),
        None
    );
}

#[test]
fn row_premises_break_on_lifespan_prompt_idle_turn_and_cleared_continue() {
    use crate::agents::state::SoftCompactMark;

    let at = Timestamp::from_second(1_000).unwrap();
    let later = at + Duration::from_secs(1);
    let receiver = agent("receiver", None);
    let plain = delivery_message(1, &receiver, DeliveryGate::Any, None);
    let prompted = |stamp: Option<Timestamp>| {
        let mut row = receiver.clone();
        row.last_prompt_at = stamp;
        row
    };
    let copy = |stamp: Option<Timestamp>| {
        plain.clone().with_premises(vec![Premise::NotPromptedSince {
            last_prompt_at: stamp,
        }])
    };
    let lifespan = plain
        .clone()
        .with_premises(vec![Premise::Lifespan { until: later }]);
    let mut idle = plain.clone().with_body(MessageBody::Command);
    idle.idle_since = Some(at);
    let mut idle_turned = receiver.clone();
    idle_turned.turn_started_at = Some(later);
    let mut soft = plain.clone();
    soft.soft_compact = Some(SoftCompactStep::Continue);
    let mut soft_live = receiver.clone();
    soft_live.soft_compact = Some(SoftCompactMark {
        compactions: Some(1),
        continue_owed: Some(crate::agents::state::OwedContinue {
            message_id: soft.message_id.clone(),
            queued_at: at,
            past_stop: false,
        }),
        ..SoftCompactMark::default()
    });
    let mut soft_ended = soft_live.clone();
    soft_ended.ended_at = Some(later);
    let mut soft_reminded = receiver.clone();
    soft_reminded.soft_compact = Some(SoftCompactMark {
        compactions: Some(1),
        continue_owed: None,
        ..SoftCompactMark::default()
    });
    let mut compact = plain.clone().with_body(MessageBody::Command);
    compact.enqueued_at = at;
    let compacted = |stamp: Option<Timestamp>| {
        let mut row = receiver.clone();
        row.compacted_at = stamp;
        row
    };
    let cases: [(&MessageRecord, Option<AgentState>, Timestamp, Option<&str>); 18] = [
        (&plain, Some(prompted(Some(later))), later, None),
        (&lifespan, Some(receiver.clone()), at, None),
        (
            &lifespan,
            None,
            later,
            Some("lifespan ended before delivery"),
        ),
        (&copy(Some(at)), Some(prompted(Some(at))), later, None),
        (&copy(Some(at)), Some(prompted(None)), later, None),
        (&copy(None), Some(prompted(None)), later, None),
        (&copy(Some(at)), None, later, None),
        (
            &copy(Some(at)),
            Some(prompted(Some(later))),
            later,
            Some("agent was prompted after this message was queued"),
        ),
        (
            &copy(None),
            Some(prompted(Some(at))),
            later,
            Some("agent was prompted after this message was queued"),
        ),
        (
            &idle,
            Some(idle_turned),
            later,
            Some("agent took a turn after this idle compaction was queued"),
        ),
        (&soft, Some(soft_live), later, None),
        (
            &soft,
            Some(soft_ended),
            later,
            Some("compaction continue cleared before delivery"),
        ),
        (
            &soft,
            Some(soft_reminded),
            later,
            Some("compaction continue cleared before delivery"),
        ),
        (
            &soft,
            Some(receiver.clone()),
            later,
            Some("compaction continue cleared before delivery"),
        ),
        (&compact, Some(compacted(None)), later, None),
        (&compact, Some(compacted(Some(at))), later, None),
        (
            &compact,
            Some(compacted(Some(later))),
            later,
            Some("agent compacted before this compaction was typed"),
        ),
        (&plain, Some(compacted(Some(later))), later, None),
    ];
    let actual = cases
        .iter()
        .map(|(record, row, now, _)| record.broken_row_premise(row.as_ref(), *now))
        .collect::<Vec<_>>();
    let expected = cases
        .iter()
        .map(|(_, _, _, reason)| reason.map(ToOwned::to_owned))
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

#[test]
fn stage_visit_ends_on_another_stage_or_a_later_visit_to_the_same_stage() {
    let at = Timestamp::from_second(1_000).unwrap();
    let later = at + Duration::from_secs(1);
    let checkout = std::path::Path::new("/tmp/rimz-checkout");
    let record = delivery_message(1, &agent("receiver", None), DeliveryGate::Any, None)
        .with_premises(vec![Premise::StageVisit {
            checkout: checkout.to_path_buf(),
            stage: "Review".to_owned(),
            started_at: Some(at),
        }]);
    let ended = Some("stage Review ended before delivery".to_owned());
    let other = std::path::Path::new("/tmp/rimz-other");
    assert_eq!(
        [
            record.ended_stage_visit(checkout, "Review", Some(at)),
            record.ended_stage_visit(other, "Done", Some(later)),
            record.ended_stage_visit(checkout, "Done", Some(later)),
            record.ended_stage_visit(checkout, "Review", Some(later)),
            record.ended_stage_visit(checkout, "Review", None),
        ],
        [None, None, ended.clone(), ended.clone(), ended]
    );
}

#[test]
fn next_prompt_command_batches_immediate_continue_tail_and_respects_fifo_and_kind() {
    let now = Timestamp::from_second(10_000).unwrap();
    let pair = |kind: &str| {
        let mut receiver = agent("sess", None);
        receiver.kind = AgentKind::new_unchecked(kind);
        let command = delivery_message(1, &receiver, DeliveryGate::Done, None)
            .with_body(MessageBody::Command)
            .with_sender(MessageSender::System);
        let mut tail = delivery_message(2, &receiver, DeliveryGate::Done, None)
            .with_sender(MessageSender::System);
        tail.soft_compact = Some(SoftCompactStep::Continue);
        tail.follows_command = Some(command.message_id.clone());
        (receiver, command, tail)
    };

    let (agy, command, tail) = pair("antigravity");
    assert_eq!(
        steer_batch_indices(&[command.clone(), tail.clone()], &command.message_id, now),
        Some(vec![0, 1]),
        "a steered InlineNextPrompt command folds its continue tail onto its line"
    );
    let past_stop = MessageRecord {
        past_stop: true,
        ..tail.clone()
    };
    assert_eq!(
        steer_batch_indices(&[command.clone(), past_stop], &command.message_id, now),
        Some(vec![0, 1]),
        "a hard compaction's steer folds the continue owed past its stop onto its line too"
    );
    assert_eq!(
        delivery_batch_indices(
            &[command.clone(), tail.clone()],
            &command.message_id,
            AgentStatus::Idle,
            now
        ),
        Some(vec![0, 1]),
        "an InlineNextPrompt command claims its immediate continue tail at the boundary"
    );

    let peer = delivery_message(2, &agy, DeliveryGate::Done, None);
    let mut later_tail = tail;
    later_tail.message_id = message_id(3);
    assert_eq!(
        delivery_batch_indices(
            &[command.clone(), peer, later_tail.clone()],
            &command.message_id,
            AgentStatus::Idle,
            now
        ),
        Some(vec![0]),
        "a prompt ranking between the command and its continue leaves the command bare"
    );

    let older = delivery_message(0, &agy, DeliveryGate::Done, None);
    assert_eq!(
        delivery_batch_indices(
            &[older, command.clone(), later_tail.clone()],
            &command.message_id,
            AgentStatus::Idle,
            now
        ),
        Some(vec![1]),
        "an older waiting prompt ranks between the command and its continue too"
    );

    for kind in ["claude", "codex"] {
        let (_, command, tail) = pair(kind);
        assert_eq!(
            delivery_batch_indices(
                &[command.clone(), tail],
                &command.message_id,
                AgentStatus::Idle,
                now
            ),
            Some(vec![0]),
            "{kind} does not fold a command with its continue tail"
        );
    }
}

#[test]
fn over_ceiling_premise_holds_only_open_turn_at_or_above_threshold() {
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case", tag = "premise")]
    enum OlderPremise {
        Lifespan {
            until: Timestamp,
        },
        #[serde(untagged)]
        Other(serde_json::Value),
    }

    let now = Timestamp::from_second(10_000).unwrap();
    let encoded = serde_json::to_value(Premise::OverCeiling { threshold: 100_000 }).unwrap();
    assert_eq!(
        encoded,
        serde_json::json!({"premise": "over_ceiling", "threshold": 100_000})
    );
    let older: OlderPremise = serde_json::from_value(encoded.clone()).unwrap();
    assert!(matches!(older, OlderPremise::Other(_)), "{older:?}");
    assert_eq!(serde_json::to_value(&older).unwrap(), encoded);

    let record = delivery_message(1, &agent("sess", None), DeliveryGate::Done, None)
        .with_body(MessageBody::Command)
        .with_automated(true)
        .with_premises(vec![Premise::OverCeiling { threshold: 100_000 }]);

    let make_row = |status: AgentStatus, phase: crate::agents::TurnPhase, tokens: Option<u64>| {
        let mut row = agent("sess", None);
        row.status = status;
        row.phase = phase;
        if let Some(tokens) = tokens {
            row.usage.set_tokens(tokens);
        }
        row
    };

    assert_eq!(
        record.broken_row_premise(
            Some(&make_row(
                AgentStatus::Running,
                crate::agents::TurnPhase::Reasoning,
                Some(100_000)
            )),
            now
        ),
        None,
        "holds at exact ceiling during an open turn"
    );
    assert_eq!(
        record.broken_row_premise(
            Some(&make_row(
                AgentStatus::Running,
                crate::agents::TurnPhase::Reasoning,
                Some(150_000)
            )),
            now
        ),
        None,
        "holds above ceiling during an open turn"
    );
    for (case, row) in [
        (
            "below ceiling",
            Some(make_row(
                AgentStatus::Running,
                crate::agents::TurnPhase::Reasoning,
                Some(99_999),
            )),
        ),
        (
            "unmeasured",
            Some(make_row(
                AgentStatus::Running,
                crate::agents::TurnPhase::Reasoning,
                None,
            )),
        ),
        (
            "resting turn",
            Some(make_row(
                AgentStatus::Success,
                crate::agents::TurnPhase::Idle,
                Some(150_000),
            )),
        ),
        (
            "parked turn",
            Some(make_row(
                AgentStatus::Running,
                crate::agents::TurnPhase::Parked,
                Some(150_000),
            )),
        ),
        ("no row", None),
    ] {
        let reason = record.broken_row_premise(row.as_ref(), now);
        assert!(
            reason.is_some(),
            "OverCeiling must break on `{case}`, got None"
        );
    }

    let mut retired = record.clone();
    assert!(retired.retire_premises_at_key());
    assert!(retired.premises.is_empty(), "{:?}", retired.premises);
    assert_eq!(
        retired.broken_row_premise(
            Some(&make_row(
                AgentStatus::Success,
                crate::agents::TurnPhase::Idle,
                Some(50_000)
            )),
            now
        ),
        None,
        "past RimZ's key the command waits for the boundary its stop made"
    );
    assert!(!retired.retire_premises_at_key());
}

#[test]
fn stall_interrupt_prompt_rearm_and_unconfirmed_resend_rules() {
    let note = "Type: STALL_INTERRUPT\nFrom: @rimz\nContent:\nYour turn was quiet for 15m.";
    let keepalive =
        "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.";
    let agent_msg = "Type: AGENT_MESSAGE\nFrom: @peer\nContent:\ncheck this";
    let wait_notice = "Type: WAIT\nFrom: @rimz\nContent:\nwatch fired";
    let report = "Type: SUBAGENT_REPORT\nFrom: @child\nContent:\nfinished";

    for (label, prompt) in [
        ("empty", ""),
        ("whitespace", "  \n\t "),
        ("stall note only", note),
        ("keepalive only", keepalive),
        (
            "stall note batched with keepalive",
            &format!("{note}\n\n{keepalive}"),
        ),
    ] {
        assert!(
            !prompt_rearms_stall_interrupt(prompt),
            "{label} must not re-arm stall_interrupt"
        );
    }

    for (label, prompt) in [
        ("human text", "please continue"),
        ("agent message", agent_msg),
        ("wait notice", wait_notice),
        ("subagent report", report),
        (
            "human text joined with stall note",
            &format!("actually do this\n\n{note}"),
        ),
        (
            "stall note batched with agent message",
            &format!("{note}\n\n{agent_msg}"),
        ),
        (
            "stall note batched with another notice",
            &format!("{note}\n\n{wait_notice}"),
        ),
    ] {
        assert!(
            prompt_rearms_stall_interrupt(prompt),
            "{label} must re-arm stall_interrupt"
        );
    }

    let receiver = agent("sess", None);
    let stall_record = delivery_message(1, &receiver, DeliveryGate::Done, None).with_sender(
        MessageSender::Harness {
            notice: HarnessNotice::StallInterrupt,
        },
    );
    let plain_record = delivery_message(2, &receiver, DeliveryGate::Done, None);
    assert!(
        !stall_record.resends_unconfirmed(),
        "an unconfirmed stall interrupt is never resent"
    );
    assert!(
        !stall_record.batchable(),
        "a stall interrupt never joins a prompt batch"
    );
    assert!(plain_record.resends_unconfirmed());
    assert!(plain_record.batchable());
}

#[test]
fn still_stalled_premise_holds_only_matching_open_stalled_turn_and_retires_at_key() {
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case", tag = "premise")]
    enum OlderPremise {
        Lifespan {
            until: Timestamp,
        },
        #[serde(untagged)]
        Other(serde_json::Value),
    }

    let quiet = Timestamp::from_second(9_000).unwrap();
    let now = Timestamp::from_second(10_000).unwrap();
    let encoded = serde_json::to_value(Premise::StillStalled { quiet_since: quiet }).unwrap();
    assert_eq!(
        encoded,
        serde_json::json!({"premise": "still_stalled", "quiet_since": quiet})
    );
    let older: OlderPremise = serde_json::from_value(encoded.clone()).unwrap();
    assert!(matches!(older, OlderPremise::Other(_)), "{older:?}");
    assert_eq!(serde_json::to_value(&older).unwrap(), encoded);

    let record = delivery_message(1, &agent("sess", None), DeliveryGate::Done, None)
        .with_sender(MessageSender::Harness {
            notice: HarnessNotice::StallInterrupt,
        })
        .with_automated(true)
        .with_premises(vec![
            Premise::StillStalled { quiet_since: quiet },
            Premise::Lifespan {
                until: Timestamp::from_second(10_030).unwrap(),
            },
        ]);

    let make_row = |status: AgentStatus,
                    phase: crate::agents::TurnPhase,
                    last_activity: Timestamp,
                    mark: Option<MessageId>| {
        let mut row = agent("sess", None);
        row.status = status;
        row.phase = phase;
        row.last_activity = last_activity;
        row.stall_interrupt = mark.map(|message_id| crate::agents::state::StallInterruptMark {
            message_id,
            queued_at: now,
            typed_at: None,
            settled_at: None,
        });
        row
    };

    assert_eq!(
        record.broken_row_premise(
            Some(&make_row(
                AgentStatus::Running,
                crate::agents::TurnPhase::Reasoning,
                quiet,
                Some(record.message_id.clone()),
            )),
            now,
        ),
        None,
        "holds at exact quiet_since with matching open-turn mark"
    );
    assert_eq!(
        record.broken_row_premise(
            Some(&make_row(
                AgentStatus::Running,
                crate::agents::TurnPhase::Reasoning,
                Timestamp::from_second(8_500).unwrap(),
                Some(record.message_id.clone()),
            )),
            now,
        ),
        None,
        "holds when event-log quiet_since is earlier than heartbeat quiet_since"
    );

    let other_id = MessageId::new();
    for (case, row) in [
        ("no row", None),
        (
            "closed turn",
            Some(make_row(
                AgentStatus::Success,
                crate::agents::TurnPhase::Idle,
                quiet,
                Some(record.message_id.clone()),
            )),
        ),
        (
            "parked turn",
            Some(make_row(
                AgentStatus::Running,
                crate::agents::TurnPhase::Parked,
                quiet,
                Some(record.message_id.clone()),
            )),
        ),
        (
            "quiet_since moved forward",
            Some(make_row(
                AgentStatus::Running,
                crate::agents::TurnPhase::Reasoning,
                Timestamp::from_second(9_001).unwrap(),
                Some(record.message_id.clone()),
            )),
        ),
        (
            "mark absent",
            Some(make_row(
                AgentStatus::Running,
                crate::agents::TurnPhase::Reasoning,
                quiet,
                None,
            )),
        ),
        (
            "mark names different message",
            Some(make_row(
                AgentStatus::Running,
                crate::agents::TurnPhase::Reasoning,
                quiet,
                Some(other_id),
            )),
        ),
    ] {
        assert!(
            record.broken_row_premise(row.as_ref(), now).is_some(),
            "StillStalled must break on `{case}`, got None"
        );
    }

    let mut retired = record.clone();
    assert!(retired.retire_premises_at_key());
    assert_eq!(
        retired.premises,
        vec![Premise::Lifespan {
            until: Timestamp::from_second(10_030).unwrap(),
        }],
        "retire_premises_at_key drops StillStalled and keeps Lifespan"
    );
    assert_eq!(
        retired.broken_row_premise(
            Some(&make_row(
                AgentStatus::Success,
                crate::agents::TurnPhase::Idle,
                Timestamp::from_second(10_005).unwrap(),
                Some(record.message_id.clone()),
            )),
            now,
        ),
        None,
        "past RimZ's key the note still follows a confirmed stop"
    );
    assert!(!retired.retire_premises_at_key());
}

#[test]
fn human_answer_for_prompt_sections_matches_only_unattributed_human_section() {
    use crate::agents::LifecycleSignal;
    use crate::ids::AskId;
    use crate::transcript::{TranscriptEntry, TranscriptKind};

    let dir = tempfile::TempDir::new().unwrap();
    let paths =
        crate::disk::paths::StatePaths::for_project_root_under(dir.path(), dir.path()).unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let agent_id = AgentSessionId::from("sess-human-answer");
    let now = Timestamp::from_second(1_760_000_000).unwrap();
    let ask_id = AskId::new();
    let mut ask_entry = TranscriptEntry::new(
        now,
        kind.clone(),
        agent_id.clone(),
        TranscriptKind::Ask,
        String::new(),
    );
    ask_entry.id = Some(ask_id.clone());
    crate::transcript::append(&paths, &ask_entry).unwrap();

    let turn_started = LifecycleSignal::TurnStarted { turn_id: None };
    let plain = classify_submitted_prompt("Yes, ship it.", &[], &[]);
    assert_eq!(
        human_answer_for_prompt_sections(
            &paths,
            &kind,
            &agent_id,
            now,
            &turn_started,
            true,
            &plain,
            |idx| &plain[idx].origin,
            || None,
            |_| false,
        ),
        Some((0, ask_id.clone())),
        "unattributed human section on wait-clearing TurnStarted answers open ask"
    );

    assert_eq!(
        human_answer_for_prompt_sections(
            &paths,
            &kind,
            &agent_id,
            now,
            &turn_started,
            true,
            &plain,
            |idx| &plain[idx].origin,
            || None,
            |id| id == &ask_id,
        ),
        None
    );

    for framed in [
        "Type: NOTICE\nFrom: @rimz\nContent:\nBuild finished.",
        "Type: AGENT_MESSAGE\nFrom: @lead\nContent:\nProceed.",
    ] {
        let sections = classify_submitted_prompt(framed, &[], &[]);
        assert_eq!(
            human_answer_for_prompt_sections(
                &paths,
                &kind,
                &agent_id,
                now,
                &turn_started,
                true,
                &sections,
                |idx| &sections[idx].origin,
                || None,
                |_| false,
            ),
            None,
            "framed prompt `{framed}` must not answer open ask"
        );
    }

    let queued = delivery_message(
        1,
        &agent("sess-human-answer", None),
        DeliveryGate::Done,
        None,
    )
    .with_sender(MessageSender::Human);
    let queued_sections = classify_submitted_prompt(&queued.text, &[&queued], &[]);
    assert_eq!(
        human_answer_for_prompt_sections(
            &paths,
            &kind,
            &agent_id,
            now,
            &turn_started,
            true,
            &queued_sections,
            |idx| &queued_sections[idx].origin,
            || None,
            |_| false,
        ),
        None
    );

    let harness_origin = SectionOrigin::Harness;
    assert_eq!(
        human_answer_for_prompt_sections(
            &paths,
            &kind,
            &agent_id,
            now,
            &turn_started,
            true,
            &plain,
            |_| &harness_origin,
            || None,
            |_| false,
        ),
        None
    );

    let existing_id = AskId::new();
    assert_eq!(
        human_answer_for_prompt_sections(
            &paths,
            &kind,
            &agent_id,
            now,
            &turn_started,
            false,
            &plain,
            |idx| &plain[idx].origin,
            || None,
            |_| false,
        ),
        None
    );
    assert_eq!(
        human_answer_for_prompt_sections(
            &paths,
            &kind,
            &agent_id,
            now,
            &turn_started,
            false,
            &plain,
            |idx| &plain[idx].origin,
            || Some(existing_id.clone()),
            |_| false,
        ),
        Some((0, existing_id))
    );

    for signal in [
        LifecycleSignal::CompactionEnded {
            auto: Some(true),
            failed: true,
            echo: false,
        },
        LifecycleSignal::Registered,
    ] {
        assert_eq!(
            human_answer_for_prompt_sections(
                &paths,
                &kind,
                &agent_id,
                now,
                &signal,
                true,
                &plain,
                |idx| &plain[idx].origin,
                || None,
                |_| false,
            ),
            None
        );
    }
}

#[test]
fn two_identical_headerless_sections_bind_two_distinct_in_flight_records() {
    let system = |id: u64, text: &str| {
        let mut record = delivery_message(id, &agent("sess", None), DeliveryGate::Done, None)
            .with_sender(MessageSender::System);
        record.text = text.to_owned();
        record.status = MessageStatus::Sent;
        record
    };
    let first = system(1, "/compact");
    let second = system(2, "/compact");
    assert_ne!(first.message_id, second.message_id);
    let mut aligned = delivery_message(3, &agent("sess", None), DeliveryGate::Done, None)
        .with_sender(agent_sender("wire", None));
    aligned.text = "queued".to_owned();
    let sections = classify_submitted_prompt(
        "/compact\nType: AGENT_MESSAGE\nFrom: @wire\nContent:\nqueued/compact",
        &[&aligned],
        &[&first, &second],
    );
    assert_eq!(
        sections
            .iter()
            .map(|section| (section.text.as_str(), section.record.map(|r| &r.message_id)))
            .collect::<Vec<_>>(),
        vec![
            ("/compact", Some(&first.message_id)),
            ("queued", Some(&aligned.message_id)),
            ("/compact", Some(&second.message_id)),
        ]
    );
}

#[test]
fn agent_subagent_and_notice_headers_align_as_first_and_following_records() {
    let recipient = agent("sess", None);
    let mut human = delivery_message(1, &recipient, DeliveryGate::Done, None);
    human.text = "lead".to_owned();

    let mut agent_rec = delivery_message(2, &recipient, DeliveryGate::Done, None)
        .with_sender(agent_sender("coder", None));
    agent_rec.text = "from agent".to_owned();

    let mut subagent_rec = delivery_message(3, &recipient, DeliveryGate::Done, None).with_sender(
        MessageSender::Subagent {
            kind: AgentKind::new_unchecked("claude"),
            name: "worker".to_owned(),
        },
    );
    subagent_rec.text = "from child".to_owned();

    let mut notice_rec = delivery_message(4, &recipient, DeliveryGate::Done, None).with_sender(
        MessageSender::Harness {
            notice: HarnessNotice::Wait,
        },
    );
    notice_rec.text = "from rimz".to_owned();

    let cases = [
        (
            &agent_rec,
            "Type: AGENT_MESSAGE\nFrom: @coder\nContent:\nfrom agent",
            "Type: SUBAGENT_REPORT\nFrom: @coder\nContent:\nfrom agent",
        ),
        (
            &subagent_rec,
            "Type: SUBAGENT_REPORT\nFrom: @worker\nContent:\nfrom child",
            "Type: AGENT_MESSAGE\nFrom: @worker\nContent:\nfrom child",
        ),
        (
            &notice_rec,
            "Type: WAIT\nFrom: @rimz\nContent:\nfrom rimz",
            "Type: SIGNAL\nFrom: @rimz\nContent:\nfrom rimz",
        ),
    ];

    for (record, block, wrong) in cases {
        let embedded = format!("pre{block}post");
        assert_eq!(
            align_submitted_prompt(&embedded, &[record]),
            Some((Some("pre"), vec![block], Some("post"))),
            "{:?}",
            record.sender
        );
        assert_eq!(align_submitted_prompt(wrong, &[record]), None);

        let following = format!("lead\n\n{block}");
        assert_eq!(
            align_submitted_prompt(&following, &[&human, record]),
            Some((None, vec!["lead", block], None)),
            "{:?}",
            record.sender
        );
        let wrong_following = format!("lead\n\n{wrong}");
        assert_eq!(
            align_submitted_prompt(&wrong_following, &[&human, record]),
            None
        );
    }
}

#[test]
fn undeliverable_queued_blocker_does_not_hold_the_lane() {
    let now = Timestamp::from_second(1_700_000_100).unwrap();
    let receiver = agent("receiver", Some("coder"));
    let head = delivery_message(2, &receiver, DeliveryGate::Done, None);

    let mut future = delivery_message(1, &receiver, DeliveryGate::Done, None);
    future.not_before = Some(now + Duration::from_secs(60));

    let mut unmet_after = delivery_message(1, &receiver, DeliveryGate::Done, None);
    unmet_after.after.push(AfterCondition {
        kind: AgentKind::new_unchecked("codex"),
        agent_id: "upstream".into(),
        agent_name: None,
        launch_id: None,
        address: "@upstream".to_owned(),
        met_at: None,
    });

    for unready in [future, unmet_after] {
        assert_eq!(older_ready_blocker([&unready, &head], &head, now), None);
        assert_eq!(
            delivery_batch_indices(
                &[unready, head.clone()],
                &head.message_id,
                AgentStatus::Idle,
                now,
            ),
            Some(vec![1])
        );
    }

    let ready = delivery_message(1, &receiver, DeliveryGate::Done, None);
    assert_eq!(
        older_ready_blocker([&ready, &head], &head, now),
        Some(&ready)
    );
    assert_eq!(
        delivery_batch_indices(
            &[ready, head.clone()],
            &head.message_id,
            AgentStatus::Idle,
            now
        ),
        None
    );
}
