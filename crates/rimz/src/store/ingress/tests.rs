use std::fs;

use super::*;
use crate::disk::paths::RuntimePaths;
use crate::ids::WorkspaceId;
use crate::store::Store;

fn paths(dir: &std::path::Path) -> StatePaths {
    let paths = StatePaths::under(WorkspaceId::from_project_root(dir), dir).unwrap();
    paths.ensure_dirs().unwrap();
    fs::create_dir_all(paths.hook_drain_cursor.parent().unwrap()).unwrap();
    paths
}

fn frame() -> HookIngress {
    HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: EventId::new(),
        ts: "2026-01-01T00:00:00Z".parse().unwrap(),
        source: AgentKind::new_unchecked("codex"),
        event: None,
        payload: "{\"hook_event_name\":\"Stop\",\"text\":\"line\\nλ\"}\n".into(),
        cwd: "/tmp/project".into(),
        hook_pid: 1234,
        env: BTreeMap::from([("RIMZ_RUN_ID".into(), "run-1".into())]),
    }
}

fn seed(paths: &StatePaths, frame: &HookIngress) -> u64 {
    let lock = SharedAppendLock::acquire(&paths.hook_ingress_lock).unwrap();
    append(paths, frame, &lock).unwrap()
}

#[test]
fn boot_identity_round_trips_and_absence_is_unstamped() {
    for boot in [None, Some("boot-a")] {
        let mut wire = serde_json::to_value(frame()).unwrap();
        if let Some(boot) = boot {
            wire["boot_id"] = serde_json::json!(boot);
        }
        let decoded: HookIngress = serde_json::from_value(wire.clone()).unwrap();
        let encoded = serde_json::to_value(decoded).unwrap();
        assert_eq!(
            encoded.get("boot_id"),
            wire.get("boot_id"),
            "boot identity must survive the frame codec"
        );
    }
}

#[test]
fn frames_round_trip_with_resumable_byte_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let lock = SharedAppendLock::acquire(&paths.hook_ingress_lock).unwrap();
    let first = frame();
    let second = frame();
    let first_end = append(&paths, &first, &lock).unwrap();
    let end = append(&paths, &second, &lock).unwrap();
    drop(lock);
    let (frames, read_end) = read_from_offset(&paths, 0).unwrap();
    assert_eq!(frames, vec![(first, first_end), (second.clone(), end)]);
    assert_eq!(read_end, end);
    assert_eq!(end, fs::metadata(&paths.hook_ingress_log).unwrap().len());
    assert_eq!(
        read_from_offset(&paths, first_end).unwrap(),
        (vec![(second, end)], end)
    );
}

#[test]
fn concurrent_appenders_keep_frames_complete_and_uninterleaved() {
    use std::collections::HashMap;
    use std::sync::Barrier;

    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let expected: Vec<_> = (0..24)
        .map(|slot| {
            let mut frame = frame();
            frame.payload = format!("{slot}:{}\nλ", "large payload\n".repeat(10_000));
            frame
        })
        .collect();
    let barrier = Barrier::new(expected.len());
    std::thread::scope(|scope| {
        let writers: Vec<_> = expected
            .iter()
            .map(|frame| {
                let paths = &paths;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    let lock = SharedAppendLock::acquire(&paths.hook_ingress_lock).unwrap();
                    append(paths, frame, &lock).unwrap();
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
    });
    let (frames, end) = read_from_offset(&paths, 0).unwrap();
    let actual: HashMap<_, _> = frames
        .into_iter()
        .map(|(frame, _)| (frame.event_id.clone(), frame))
        .collect();
    let expected: HashMap<_, _> = expected
        .into_iter()
        .map(|frame| (frame.event_id.clone(), frame))
        .collect();
    assert_eq!(actual, expected, "every complete frame must survive intact");
    assert_eq!(end, fs::metadata(&paths.hook_ingress_log).unwrap().len());
}

#[test]
fn torn_tail_keeps_the_last_complete_offset() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let _lock = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    let first = frame();
    let end = seed(&paths, &first);
    crate::disk::atomic::append_record_bytes(&paths.hook_ingress_log, b"20 deadbeef {\"partial\"")
        .unwrap();
    assert_eq!(
        read_from_offset(&paths, 0).unwrap(),
        (vec![(first, end)], end)
    );
}

#[test]
fn corruption_before_another_frame_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let _lock = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    crate::disk::atomic::append_record_bytes(&paths.hook_ingress_log, b"2 deadbeef {}\n").unwrap();
    seed(&paths, &frame());
    assert!(read_from_offset(&paths, 0).is_err());
}

#[test]
fn cursor_validation_matches_row_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let lock = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    let first = frame();
    let first_end = seed(&paths, &first);
    crate::disk::atomic::append_record_bytes(&paths.hook_ingress_log, b"torn").unwrap();
    let fused = frame();
    let fused_end = seed(&paths, &fused);
    crate::disk::atomic::append_record_bytes(&paths.hook_ingress_log, b"corrupt\n").unwrap();
    let corrupt_end = event_log::log_len(&paths.hook_ingress_log).unwrap();
    for (end, id, valid) in [
        (first_end, Some(first.event_id.clone()), true),
        (fused_end, Some(fused.event_id), true),
        (corrupt_end, None, true),
        (first_end - 1, Some(first.event_id.clone()), false),
        (first_end, Some(EventId::new()), false),
        (0, Some(first.event_id), false),
    ] {
        for claimed in [false, true] {
            let mut cursor = HookDrainCursor::default();
            if claimed {
                cursor.claimed = end;
                cursor.claimed_event_id = id.clone();
            } else {
                cursor.applied = end;
                cursor.applied_event_id = id.clone();
            }
            write_cursor(&paths, &cursor, &lock).unwrap();
            assert_eq!(
                read_cursor(&paths).unwrap(),
                if valid {
                    cursor
                } else {
                    HookDrainCursor::default()
                }
            );
        }
    }
    crate::disk::atomic::append_record_bytes(&paths.hook_ingress_log, b"unterminated").unwrap();
    let end = event_log::log_len(&paths.hook_ingress_log).unwrap();
    let cursor = HookDrainCursor {
        applied: end,
        claimed: end,
        ..HookDrainCursor::default()
    };
    write_cursor(&paths, &cursor, &lock).unwrap();
    assert_eq!(read_cursor(&paths).ok(), Some(HookDrainCursor::default()));
}

#[test]
fn cursor_preserves_claim_and_recovers_a_lost_truncation_reset() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    assert_eq!(read_cursor(&paths).unwrap(), HookDrainCursor::default());
    let lock = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    let frame = frame();
    let end = seed(&paths, &frame);
    let cursor = HookDrainCursor {
        applied: end,
        claimed: end,
        applied_event_id: Some(frame.event_id.clone()),
        claimed_event_id: Some(frame.event_id),
        log_extent_at_claim: LogExtent {
            generation: 3,
            offset: 42,
        },
        ..HookDrainCursor::default()
    };
    write_cursor(&paths, &cursor, &lock).unwrap();
    assert_eq!(read_cursor(&paths).unwrap(), cursor);
    crate::disk::atomic::truncate_file(&paths.hook_ingress_log, 0).unwrap();
    assert_eq!(read_cursor(&paths).unwrap(), HookDrainCursor::default());
}

#[test]
fn lost_truncation_reset_does_not_skip_frames_after_regrowth() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let lock = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    let old = frame();
    let old_end = seed(&paths, &old);
    let cursor: HookDrainCursor = serde_json::from_value(serde_json::json!({
        "version": 1, "applied": old_end, "claimed": old_end,
        "applied_event_id": old.event_id, "claimed_event_id": old.event_id,
        "log_extent_at_claim": { "generation": 0, "offset": 0 }
    }))
    .unwrap();
    write_cursor(&paths, &cursor, &lock).unwrap();
    crate::disk::atomic::truncate_file(&paths.hook_ingress_log, 0).unwrap();
    let first = frame();
    let second = frame();
    let first_end = seed(&paths, &first);
    let end = seed(&paths, &second);
    assert_eq!(first_end, old_end);
    assert!(end > old_end);
    let recovered = read_cursor(&paths).unwrap();
    assert_eq!(recovered, HookDrainCursor::default());
    assert_eq!(
        read_from_offset(&paths, recovered.applied).unwrap().0,
        vec![(first, first_end), (second, end)]
    );
}

#[test]
fn stale_claim_is_rejected_even_when_the_applied_frame_still_matches() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let lock = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    let first = frame();
    let first_end = seed(&paths, &first);
    let end = seed(&paths, &frame());
    let cursor: HookDrainCursor = serde_json::from_value(serde_json::json!({
        "version": 1, "applied": first_end, "claimed": end,
        "applied_event_id": first.event_id, "claimed_event_id": EventId::new(),
        "log_extent_at_claim": { "generation": 0, "offset": 0 }
    }))
    .unwrap();
    write_cursor(&paths, &cursor, &lock).unwrap();
    assert_eq!(read_cursor(&paths).unwrap(), HookDrainCursor::default());
}

#[test]
fn missing_log_with_an_old_cursor_starts_at_zero() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let lock = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    let cursor = HookDrainCursor {
        applied: 50,
        claimed: 50,
        ..HookDrainCursor::default()
    };
    write_cursor(&paths, &cursor, &lock).unwrap();
    assert!(paths.hook_drain_cursor.exists());
    assert_eq!(read_cursor(&paths).unwrap(), HookDrainCursor::default());
    assert_eq!(read_from_offset(&paths, 0).unwrap(), (vec![], 0));
}

#[test]
fn invalid_cursor_is_not_silently_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    fs::write(&paths.hook_drain_cursor, b"not json").unwrap();
    assert!(read_cursor(&paths).is_err());
    fs::write(&paths.hook_drain_cursor, br#"{"version":2,"applied":0,"claimed":0,"log_extent_at_claim":{"generation":0,"offset":0}}"#).unwrap();
    assert!(read_cursor(&paths).is_err());
}

#[test]
fn truncate_requires_applied_and_claimed_to_equal_the_log_length() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let lock = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    let first = frame();
    let second = frame();
    let first_end = seed(&paths, &first);
    let end = seed(&paths, &second);
    let event_id = |offset| match offset {
        0 => None,
        offset if offset == first_end => Some(first.event_id.clone()),
        _ => Some(second.event_id.clone()),
    };
    for (applied, claimed) in [
        (0, first_end),
        (first_end, first_end),
        (first_end, end),
        (end, first_end),
    ] {
        let cursor = HookDrainCursor {
            applied,
            claimed,
            applied_event_id: event_id(applied),
            claimed_event_id: event_id(claimed),
            ..HookDrainCursor::default()
        };
        write_cursor(&paths, &cursor, &lock).unwrap();
        assert!(!truncate_drained(&paths, &lock).unwrap());
        assert_eq!(read_cursor(&paths).unwrap(), cursor);
        assert_eq!(fs::metadata(&paths.hook_ingress_log).unwrap().len(), end);
    }
    write_cursor(
        &paths,
        &HookDrainCursor {
            applied: end,
            claimed: end,
            applied_event_id: event_id(end),
            claimed_event_id: event_id(end),
            ..HookDrainCursor::default()
        },
        &lock,
    )
    .unwrap();
    let inode =
        std::os::unix::fs::MetadataExt::ino(&fs::metadata(&paths.hook_ingress_log).unwrap());
    assert!(truncate_drained(&paths, &lock).unwrap());
    assert_eq!(fs::metadata(&paths.hook_ingress_log).unwrap().len(), 0);
    assert_eq!(
        std::os::unix::fs::MetadataExt::ino(&fs::metadata(&paths.hook_ingress_log).unwrap()),
        inode
    );
    assert_eq!(
        read_cursor(&paths).unwrap(),
        HookDrainCursor {
            applied_frames: Some(0),
            ..HookDrainCursor::default()
        }
    );
}

#[test]
fn truncation_waits_for_an_ingress_append_and_keeps_its_frame() {
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let first = frame();
    let end = seed(&paths, &first);
    let workspace = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    let cursor = HookDrainCursor {
        applied: end,
        claimed: end,
        applied_event_id: Some(first.event_id.clone()),
        claimed_event_id: Some(first.event_id.clone()),
        ..HookDrainCursor::default()
    };
    write_cursor(&paths, &cursor, &workspace).unwrap();
    drop(workspace);
    let ingress = SharedAppendLock::acquire(&paths.hook_ingress_lock).unwrap();
    let second = frame();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let other = paths.clone();
    let truncater = std::thread::spawn(move || {
        let workspace = WorkspaceLock::acquire(&other.workspace_lock).unwrap();
        entered_tx.send(()).unwrap();
        finished_tx
            .send(truncate_drained(&other, &workspace).unwrap())
            .unwrap();
    });
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let early = finished_rx.recv_timeout(Duration::from_millis(100));
    let second_end = append(&paths, &second, &ingress).unwrap();
    drop(ingress);
    let truncated = early
        .as_ref()
        .copied()
        .unwrap_or_else(|_| finished_rx.recv_timeout(Duration::from_secs(5)).unwrap());
    truncater.join().unwrap();
    assert!(
        early.is_err(),
        "truncation must wait for an ingress appender"
    );
    assert!(!truncated, "the newly appended frame is not applied");
    assert_eq!(
        read_from_offset(&paths, 0).unwrap(),
        (vec![(first, end), (second, second_end)], second_end)
    );
    assert_eq!(read_cursor(&paths).unwrap(), cursor);
}

#[test]
fn reset_removes_ingress_and_cursor_in_both_modes() {
    for hard in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        let runtime = RuntimePaths::under(paths.workspace_id.clone(), dir.path()).unwrap();
        let store = Store::open(paths.clone(), runtime).unwrap();
        {
            let _lock = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
            seed(&paths, &frame());
            crate::disk::atomic::write_temp_then_rename(
                &paths.hook_drain_cursor,
                &HookDrainCursor::default(),
            )
            .unwrap();
        }
        assert!(paths.hook_ingress_log.exists() && paths.hook_drain_cursor.exists());
        store.reset_records(hard).unwrap();
        assert!(!paths.hook_ingress_log.exists());
        assert!(!paths.hook_drain_cursor.exists());
    }
}

fn fed_at(at: &str) -> HookIngress {
    HookIngress {
        soft_compact_claim: None,
        ts: at.parse().unwrap(),
        ..frame()
    }
}

fn cursor_at(end: u64, frame: &HookIngress, applied_frames: Option<u64>) -> HookDrainCursor {
    HookDrainCursor {
        applied: end,
        claimed: end,
        applied_event_id: Some(frame.event_id.clone()),
        claimed_event_id: Some(frame.event_id.clone()),
        applied_frames,
        ..HookDrainCursor::default()
    }
}

#[test]
fn drain_lag_dates_the_oldest_unapplied_frame_and_carries_the_count() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    assert_eq!(drain_lag(&paths).unwrap(), None, "an empty tail has no lag");
    let applied = fed_at("2026-01-01T00:00:00Z");
    let oldest = fed_at("2026-01-01T00:01:00Z");
    let newest = fed_at("2026-01-01T00:02:00Z");
    let applied_end = seed(&paths, &applied);
    seed(&paths, &oldest);
    let end = seed(&paths, &newest);
    let lag = |since: &HookIngress, applied_frames| {
        Some(HookDrainLag {
            since: since.ts,
            applied_frames,
        })
    };
    assert_eq!(
        drain_lag(&paths).unwrap(),
        lag(&applied, None),
        "an absent cursor starts at the first frame"
    );
    let lock = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    for count in [Some(7), None] {
        write_cursor(&paths, &cursor_at(applied_end, &applied, count), &lock).unwrap();
        assert_eq!(drain_lag(&paths).unwrap(), lag(&oldest, count));
    }
    write_cursor(&paths, &cursor_at(end, &newest, Some(9)), &lock).unwrap();
    assert_eq!(
        drain_lag(&paths).unwrap(),
        None,
        "a drained tail has no lag"
    );
}

#[test]
fn drain_lag_reads_undatable_heads_as_no_lag() {
    for raw in [&b"40 0000"[..], b"3 deadbeef abc\n"] {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        fs::create_dir_all(paths.hook_ingress_log.parent().unwrap()).unwrap();
        fs::write(&paths.hook_ingress_log, raw).unwrap();
        assert_eq!(drain_lag(&paths).unwrap(), None, "{raw:?}");
    }
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let end = seed(&paths, &frame());
    let lock = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    seed(&paths, &frame());
    write_cursor(&paths, &cursor_at(end, &frame(), Some(1)), &lock).unwrap();
    assert_eq!(
        drain_lag(&paths).unwrap(),
        None,
        "a cursor that read_cursor resets cannot date the backlog"
    );
}

#[test]
fn drain_lag_reads_one_frame_whatever_the_backlog() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let head = fed_at("2026-01-01T00:03:00Z");
    let head_end = seed(&paths, &head);
    for _ in 0..16 {
        let mut frame = frame();
        frame.payload = "backlog ".repeat(8_192);
        seed(&paths, &frame);
    }
    let log_dir = paths.hook_ingress_log.parent().unwrap();
    let before = crate::store::event_log::testkit::bytes_read_under(log_dir);
    assert_eq!(
        drain_lag(&paths).unwrap().map(|lag| lag.since),
        Some(head.ts)
    );
    let read = crate::store::event_log::testkit::bytes_read_under(log_dir) - before;
    assert!(
        read <= head_end,
        "read {read} bytes for a {head_end}-byte head"
    );
}

#[test]
fn cursor_frame_count_is_optional_on_the_wire() {
    let legacy = serde_json::to_value(HookDrainCursor::default()).unwrap();
    assert!(legacy.get("applied_frames").is_none(), "{legacy}");
    let decoded: HookDrainCursor = serde_json::from_value(legacy).unwrap();
    assert_eq!(decoded.applied_frames, None);
    let counted = HookDrainCursor {
        applied_frames: Some(3),
        ..HookDrainCursor::default()
    };
    let wire = serde_json::to_value(&counted).unwrap();
    assert_eq!(wire["applied_frames"], 3);
    assert_eq!(
        serde_json::from_value::<HookDrainCursor>(wire).unwrap(),
        counted
    );
}

#[test]
fn sampler_enforces_window_per_class_and_clears_session() {
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace_id, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let session = "../hostile/session:id";
    let window = Duration::from_secs(1);
    let t0: Timestamp = "2026-06-01T00:00:10Z".parse().unwrap();

    assert!(admit_sampled(
        &runtime,
        &kind,
        session,
        "root:post",
        t0,
        window
    ));
    assert!(!admit_sampled(
        &runtime,
        &kind,
        session,
        "root:post",
        t0 + Duration::from_millis(999),
        window,
    ));

    assert!(admit_sampled(
        &runtime,
        &kind,
        session,
        "root:pre",
        t0 + Duration::from_millis(200),
        window,
    ));
    assert!(!admit_sampled(
        &runtime,
        &kind,
        session,
        "root:pre",
        t0 + Duration::from_millis(500),
        window,
    ));

    let t1 = t0 + Duration::from_secs(1);
    assert!(admit_sampled(
        &runtime,
        &kind,
        session,
        "root:post",
        t1,
        window
    ));
    assert!(!admit_sampled(
        &runtime,
        &kind,
        session,
        "root:post",
        t1 + Duration::from_millis(100),
        window,
    ));

    clear_sampled(&runtime, &kind, session);
    assert!(admit_sampled(
        &runtime,
        &kind,
        session,
        "root:post",
        t1 + Duration::from_millis(200),
        window,
    ));
    assert!(admit_sampled(
        &runtime,
        &kind,
        session,
        "root:pre",
        t1 + Duration::from_millis(250),
        window,
    ));

    let future = t1 + Duration::from_secs(30);
    record_sampled(&runtime, &kind, session, "root:post-edit", future);
    assert!(admit_sampled(
        &runtime,
        &kind,
        session,
        "root:post-edit",
        t1 + Duration::from_secs(2),
        window,
    ));

    let sample_dir = runtime.live_path("hook-sample");
    let mut corrupted = 0;
    for entry in fs::read_dir(&sample_dir).unwrap() {
        let sess_dir = entry.unwrap().path();
        if sess_dir.is_dir() {
            for file in fs::read_dir(&sess_dir).unwrap() {
                fs::write(file.unwrap().path(), b"not json").unwrap();
                corrupted += 1;
            }
        }
    }
    assert!(corrupted > 0, "expected sample entry files on disk");
    assert!(admit_sampled(
        &runtime,
        &kind,
        session,
        "root:post",
        t1 + Duration::from_millis(300),
        window,
    ));
}

#[test]
fn ingress_reads_do_not_charge_event_log_fold_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let first = frame();
    let first_end = seed(&paths, &first);
    let second = frame();
    seed(&paths, &second);
    let lock = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    write_cursor(&paths, &cursor_at(first_end, &first, Some(1)), &lock).unwrap();

    let lane = crate::lane::WorkLane::Other;
    crate::lane::set(lane);
    let log_dir = paths.hook_ingress_log.parent().unwrap();
    let lane_before = crate::lane::event_log_bytes_read(lane);
    let global_before = event_log::testkit::bytes_read();
    let dir_before = event_log::testkit::bytes_read_under(log_dir);

    assert_eq!(read_cursor(&paths).unwrap().applied, first_end);
    assert!(drain_lag(&paths).unwrap().is_some());
    assert_eq!(peek_pending(&paths).unwrap(), vec![second]);
    assert_eq!(read_from_offset(&paths, 0).unwrap().0.len(), 2);
    let diag = crate::diag::DiagSink::disabled();
    assert_eq!(
        repair_and_read(&paths, 0, &lock, std::time::Duration::from_secs(1), &diag)
            .unwrap()
            .len(),
        2
    );

    assert_eq!(
        crate::lane::event_log_bytes_read(lane) - lane_before,
        0,
        "hook ingress reads must not charge sidebar fold_bytes"
    );
    assert_eq!(
        event_log::testkit::bytes_read() - global_before,
        0,
        "hook ingress reads must not charge event_log_bytes_read"
    );
    assert!(
        event_log::testkit::bytes_read_under(log_dir) > dir_before,
        "path-scoped byte counter still tracks ingress reads"
    );

    let event = crate::store::event::EventEnvelope::agent_lifecycle(
        paths.workspace_id.clone(),
        "room",
        "claude",
        "SessionStart",
        &crate::agents::AgentLifecycleObservation::new(
            Some(crate::ids::AgentSessionId::from("s1")),
            crate::agents::LifecycleSignal::Registered,
        ),
    );
    event_log::append(&paths.events_log, &event).unwrap();
    assert_eq!(event_log::read_all(&paths.events_log).unwrap().len(), 1);
    assert!(crate::lane::event_log_bytes_read(lane) > lane_before);
    assert!(event_log::testkit::bytes_read() > global_before);
}

#[test]
fn peek_pending_waits_for_truncation_and_sees_post_reset_frame() {
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let mut first = frame();
    first.payload = "long-payload-".repeat(32);
    let first_end = seed(&paths, &first);
    let workspace = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    write_cursor(&paths, &cursor_at(first_end, &first, Some(1)), &workspace).unwrap();

    let ingress = WorkspaceLock::acquire(&paths.hook_ingress_lock).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let reader_paths = paths.clone();
    let reader = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        result_tx.send(peek_pending(&reader_paths)).unwrap();
    });

    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let early = result_rx.recv_timeout(Duration::from_millis(100));

    let mut second = frame();
    second.payload = "short".into();
    crate::disk::atomic::truncate_file(&paths.hook_ingress_log, 0).unwrap();
    write_cursor_cache(
        &paths,
        &HookDrainCursor {
            applied_frames: Some(0),
            ..HookDrainCursor::default()
        },
        &workspace,
    )
    .unwrap();
    event_log::append(&paths.hook_ingress_log, &second).unwrap();
    assert!(event_log::log_len(&paths.hook_ingress_log).unwrap() < first_end);
    drop(ingress);
    drop(workspace);

    let frames = match early {
        Ok(result) => result.unwrap(),
        Err(_) => result_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap(),
    };
    reader.join().unwrap();
    assert_eq!(frames, vec![second]);
}
