use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde_json::json;

use super::log::{
    PLAIN_LOG_FILENAME, RecordKind, TurnEndReason, ZSTD_LOG_FILENAME, read_session_header,
    read_session_log, resolve_log_path,
};
use super::session::{DiscoveryCacheHarness, fixture_observation, fold_log};
use super::{DEEPSEEK_SPEC, DeepSeekAdapter};
use crate::agents::capabilities::LaunchCapability;
use crate::agents::lifecycle::TurnPhase;
use crate::agents::{AgentStatus, CONTROL_TAG_PREFIXES, LocalSessionProjection};
use crate::harness::launch::{ExecAction, compile_provider_argv};

fn frame(lines: &[serde_json::Value]) -> Vec<u8> {
    let mut text = String::new();
    for line in lines {
        text.push_str(&line.to_string());
        text.push('\n');
    }
    compress_to_vec(text.as_bytes(), CompressionLevel::Fastest)
}

fn header_line(id: &str, created_ms: i64, cwd: &str) -> serde_json::Value {
    json!({
        "type": "session",
        "version": 4,
        "id": id,
        "createdAt": created_ms,
        "cwd": cwd,
        "isSeeded": false,
        "delegationDepth": 0
    })
}

fn event_line(kind: &str, seq: u64, time_ms: i64, data: serde_json::Value) -> serde_json::Value {
    json!({
        "type": kind,
        "seq": seq,
        "time": time_ms,
        "data": data
    })
}

fn user_message_line(seq: u64, time_ms: i64, source_kind: &str, text: &str) -> serde_json::Value {
    json!({
        "type": "user/message",
        "seq": seq,
        "time": time_ms,
        "surfaceOp": "append",
        "data": {
            "id": format!("msg-{seq}"),
            "role": "user",
            "content": [{ "type": "text", "text": text }],
            "source": { "kind": source_kind }
        }
    })
}

#[test]
fn reader_decodes_multiframe_zstd_log_with_ordered_seq_and_position_across_appends() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(ZSTD_LOG_FILENAME);

    let mut bytes = Vec::new();
    bytes.extend_from_slice(&frame(&[header_line(
        "sess-1",
        1_760_000_000_000,
        "/work/app",
    )]));
    bytes.extend_from_slice(&frame(&[
        event_line("turn/start", 0, 1_760_000_001_000, json!({ "turn": 1 })),
        user_message_line(1, 1_760_000_001_100, "user", "fix the parser"),
    ]));
    bytes.extend_from_slice(&frame(&[event_line(
        "turn/end",
        2,
        1_760_000_005_000,
        json!({ "turn": 1, "reason": { "kind": "completed" } }),
    )]));
    fs::write(&path, &bytes).unwrap();

    let log = read_session_log(&path).expect("valid multi-frame zstd log");
    assert_eq!(log.header.id, "sess-1");
    assert_eq!(log.header.cwd, Some(PathBuf::from("/work/app")));
    assert_eq!(
        log.header.created_at,
        Timestamp::from_millisecond(1_760_000_000_000).unwrap()
    );
    assert!(!log.header.is_child());
    assert_eq!(log.records.len(), 3);
    assert_eq!(log.records[0].seq, 0);
    assert_eq!(log.records[1].seq, 1);
    assert_eq!(log.records[2].seq, 2);
    assert_eq!(
        log.records[2].time,
        Timestamp::from_millisecond(1_760_000_005_000).unwrap()
    );
    let pos_before_append = log.next_position();
    assert_eq!(pos_before_append, 3);
    assert!(log.records_from(pos_before_append).is_empty());

    // Append a fourth frame and verify `records_from(pos_before_append)` yields only new records.
    bytes.extend_from_slice(&frame(&[
        event_line("turn/start", 3, 1_760_000_010_000, json!({ "turn": 2 })),
        event_line(
            "tool/call",
            4,
            1_760_000_011_000,
            json!({ "turn": 2, "step": 1, "callId": "c1", "name": "edit", "arguments": "{}" }),
        ),
    ]));
    fs::write(&path, &bytes).unwrap();

    let updated = read_session_log(&path).expect("updated multi-frame zstd log");
    assert_eq!(updated.next_position(), 5);
    let appended = updated.records_from(pos_before_append);
    assert_eq!(appended.len(), 2);
    assert_eq!(appended[0].seq, 3);
    assert_eq!(appended[1].seq, 4);
}

#[test]
fn reader_tolerates_torn_trailing_zstd_frame_and_recovers_when_completed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(ZSTD_LOG_FILENAME);

    let frame1 = frame(&[header_line("sess-torn", 1_760_000_000_000, "/work/repo")]);
    let frame2 = frame(&[event_line(
        "turn/start",
        0,
        1_760_000_001_000,
        json!({ "turn": 1 }),
    )]);
    let frame3 = frame(&[event_line(
        "turn/end",
        1,
        1_760_000_003_000,
        json!({ "turn": 1, "reason": { "kind": "completed" } }),
    )]);
    assert!(frame3.len() > 8);

    // Truncate the third frame mid-payload to simulate a crash mid-flush.
    let mut torn = Vec::new();
    torn.extend_from_slice(&frame1);
    torn.extend_from_slice(&frame2);
    torn.extend_from_slice(&frame3[..frame3.len() / 2]);
    fs::write(&path, &torn).unwrap();

    let partial = read_session_log(&path).expect("complete prefix before torn frame survives");
    assert_eq!(partial.records.len(), 1);
    assert_eq!(partial.records[0].seq, 0);
    let pos = partial.next_position();
    assert_eq!(pos, 1);

    // Corrupting the 4-byte XXH64 content checksum of frame3 also discards only frame3.
    let mut bad_checksum = Vec::new();
    bad_checksum.extend_from_slice(&frame1);
    bad_checksum.extend_from_slice(&frame2);
    let mut corrupted = frame3.clone();
    let last = corrupted.len() - 1;
    corrupted[last] ^= 0xff;
    bad_checksum.extend_from_slice(&corrupted);
    fs::write(&path, &bad_checksum).unwrap();

    let checked = read_session_log(&path).expect("prefix before bad-checksum frame survives");
    assert_eq!(checked.records.len(), 1);
    assert_eq!(checked.next_position(), 1);

    // Completing frame3 resumes cleanly from the prior position.
    let mut complete = Vec::new();
    complete.extend_from_slice(&frame1);
    complete.extend_from_slice(&frame2);
    complete.extend_from_slice(&frame3);
    fs::write(&path, &complete).unwrap();

    let recovered = read_session_log(&path).expect("complete log");
    let delta = recovered.records_from(pos);
    assert_eq!(delta.len(), 1);
    assert_eq!(delta[0].seq, 1);
    assert_eq!(
        delta[0].kind,
        RecordKind::TurnEnd {
            reason: TurnEndReason::Completed
        }
    );
}

#[test]
fn reader_decodes_plain_jsonl_and_drops_partial_trailing_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(PLAIN_LOG_FILENAME);

    let content = format!(
        "{}\n{}\n{{\"type\":\"turn/end\",\"seq\":1,\"time\":1760000002000,\"data\":{{\"turn\":1",
        header_line("sess-plain", 1_760_000_000_000, "/work/plain"),
        event_line("turn/start", 0, 1_760_000_001_000, json!({ "turn": 1 })),
    );
    fs::write(&path, content).unwrap();

    let log = read_session_log(dir.path()).expect("plain session.v4.jsonl via directory");
    assert_eq!(log.header.id, "sess-plain");
    assert_eq!(log.records.len(), 1);
    assert_eq!(log.records[0].seq, 0);
    assert_eq!(log.next_position(), 1);
}

#[test]
fn reader_rejects_wrong_header_and_skips_unknown_records() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        (
            "v3",
            json!({ "type": "session", "version": 3, "id": "s1", "createdAt": 1000, "isSeeded": false, "delegationDepth": 0 }),
        ),
        (
            "v5",
            json!({ "type": "session", "version": 5, "id": "s2", "createdAt": 1000, "isSeeded": false, "delegationDepth": 0 }),
        ),
        (
            "wrong-type",
            json!({ "type": "other", "version": 4, "id": "s3", "createdAt": 1000, "isSeeded": false, "delegationDepth": 0 }),
        ),
        (
            "empty-id",
            json!({ "type": "session", "version": 4, "id": "", "createdAt": 1000, "isSeeded": false, "delegationDepth": 0 }),
        ),
    ];
    let bad_results: Vec<_> = cases
        .iter()
        .map(|(name, hdr)| {
            let p = dir.path().join(format!("{name}.jsonl"));
            fs::write(&p, format!("{hdr}\n")).unwrap();
            (*name, read_session_log(&p).is_some())
        })
        .collect();
    assert_eq!(
        bad_results,
        vec![
            ("v3", false),
            ("v5", false),
            ("wrong-type", false),
            ("empty-id", false),
        ]
    );

    // Unknown record types are skipped without error, while still advancing `next_position()`.
    let mixed = dir.path().join(ZSTD_LOG_FILENAME);
    let bytes = frame(&[
        header_line("sess-unknown", 1_760_000_000_000, "/work/repo"),
        event_line("turn/start", 0, 1_760_000_001_000, json!({ "turn": 1 })),
        event_line(
            "plugin:future/metric",
            1,
            1_760_000_001_500,
            json!({ "opaque": [1, 2, 3] }),
        ),
        event_line(
            "turn/end",
            2,
            1_760_000_002_000,
            json!({ "turn": 1, "reason": { "kind": "completed" } }),
        ),
        event_line("step/end", 3, 1_760_000_002_100, json!({ "step": 1 })),
    ]);
    fs::write(&mixed, bytes).unwrap();

    let log = read_session_log(&mixed).expect("unknown records skipped cleanly");
    assert_eq!(log.records.len(), 2);
    assert_eq!(log.records[0].seq, 0);
    assert_eq!(log.records[1].seq, 2);
    assert_eq!(log.next_position(), 4);

    // Headers omitting optional fields (`isSeeded`, `delegationDepth`) are still valid v4 logs.
    let minimal = dir.path().join("minimal.jsonl");
    fs::write(
        &minimal,
        format!(
            "{}\n",
            json!({
                "type": "session",
                "version": 4,
                "id": "sess-minimal",
                "createdAt": 1_760_000_000_000_i64
            })
        ),
    )
    .unwrap();
    let min_hdr = read_session_header(&minimal).expect("minimal header reads");
    assert_eq!(min_hdr.id, "sess-minimal");
    let min_log = read_session_log(&minimal).expect("minimal log reads");
    assert_eq!(min_log.header, min_hdr);
    assert_eq!(min_log.next_position(), 0);
}

#[test]
fn resolve_log_path_prefers_zstd_over_plain_in_session_dir() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(resolve_log_path(dir.path()), None);

    let plain = dir.path().join(PLAIN_LOG_FILENAME);
    fs::write(&plain, "").unwrap();
    assert_eq!(resolve_log_path(dir.path()), Some(plain));

    let zstd = dir.path().join(ZSTD_LOG_FILENAME);
    fs::write(&zstd, "").unwrap();
    assert_eq!(resolve_log_path(dir.path()), Some(zstd));
}

#[test]
fn fold_maps_every_turn_end_reason_kind_deliberately() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        ("completed", json!({ "kind": "completed" })),
        ("max-tokens", json!({ "kind": "max-tokens" })),
        (
            "aborted",
            json!({ "kind": "aborted", "reason": { "kind": "user" } }),
        ),
        ("interrupted", json!({ "kind": "interrupted" })),
        ("forked", json!({ "kind": "forked" })),
        ("blocked", json!({ "kind": "blocked" })),
        (
            "error",
            json!({ "kind": "error", "error": { "code": "RATE_LIMIT", "message": "rate limit exceeded" } }),
        ),
        (
            "error-code-only",
            json!({ "kind": "error", "error": { "code": "TOOL_ACTIVATION_FAILED", "message": "" } }),
        ),
        ("future-kind", json!({ "kind": "future-reason" })),
    ];

    let actual: Vec<_> = cases
        .iter()
        .map(|(label, reason)| {
            let path = dir.path().join(format!("{label}.jsonl"));
            let lines = [
                header_line(label, 1_760_000_000_000, "/work/repo"),
                event_line("turn/start", 0, 1_760_000_001_000, json!({ "turn": 1 })),
                event_line(
                    "turn/end",
                    1,
                    1_760_000_002_000,
                    json!({ "turn": 1, "reason": reason }),
                ),
            ];
            fs::write(
                &path,
                lines
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n",
            )
            .unwrap();
            let log = read_session_log(&path).expect("parse fold fixture");
            let folded = fold_log(&log);
            (
                *label,
                folded.state.status,
                folded.state.phase,
                folded.state.native_prompt_detail,
                folded.state.waiting_since,
            )
        })
        .collect();

    assert_eq!(
        actual,
        vec![
            (
                "completed",
                AgentStatus::Success,
                TurnPhase::Idle,
                None,
                None
            ),
            (
                "max-tokens",
                AgentStatus::Failed,
                TurnPhase::Idle,
                Some("max-tokens".to_owned()),
                None
            ),
            ("aborted", AgentStatus::Idle, TurnPhase::Idle, None, None),
            (
                "interrupted",
                AgentStatus::Idle,
                TurnPhase::Idle,
                None,
                None
            ),
            (
                "forked",
                AgentStatus::Failed,
                TurnPhase::Idle,
                Some("forked".to_owned()),
                None
            ),
            (
                "blocked",
                AgentStatus::Failed,
                TurnPhase::Idle,
                Some("blocked".to_owned()),
                None
            ),
            (
                "error",
                AgentStatus::Failed,
                TurnPhase::Idle,
                Some("rate limit exceeded".to_owned()),
                None,
            ),
            (
                "error-code-only",
                AgentStatus::Failed,
                TurnPhase::Idle,
                Some("TOOL_ACTIVATION_FAILED".to_owned()),
                None,
            ),
            (
                "future-kind",
                AgentStatus::Idle,
                TurnPhase::Idle,
                None,
                None
            ),
        ]
    );
}

#[test]
fn fold_tracks_approval_open_decided_and_ignores_decision_across_settle() {
    let dir = tempfile::tempdir().unwrap();
    let fold_lines = |name: &str, lines: &[serde_json::Value]| {
        let path = dir.path().join(format!("{name}.zstd"));
        fs::write(&path, frame(lines)).unwrap();
        let log = read_session_log(&path).expect("log parses");
        fold_log(&log)
    };

    let hdr = header_line("sess-ask", 1_760_000_000_000, "/work/repo");
    let t_start = event_line("turn/start", 0, 1_760_000_001_000, json!({ "turn": 1 }));
    let edit_call = event_line(
        "tool/call",
        1,
        1_760_000_001_500,
        json!({ "turn": 1, "step": 1, "callId": "c1", "name": "edit", "arguments": "{}" }),
    );
    let ask1 = event_line(
        "approval/asked",
        2,
        1_760_000_002_000,
        json!({ "id": "req-1", "toolName": "bash", "callId": "c2", "reason": "run cargo test" }),
    );
    let ask2 = event_line(
        "approval/asked",
        3,
        1_760_000_003_000,
        json!({ "id": "req-2", "toolName": "write" }),
    );
    let decide1 = event_line(
        "approval/decided",
        4,
        1_760_000_004_000,
        json!({ "id": "req-1", "outcome": "allowed-once" }),
    );
    let decide2 = event_line(
        "approval/decided",
        5,
        1_760_000_005_000,
        json!({ "id": "req-2", "outcome": "allowed-once" }),
    );

    // Open editing turn -> Running(Acting)
    let running = fold_lines(
        "running",
        &[hdr.clone(), t_start.clone(), edit_call.clone()],
    );
    assert_eq!(running.state.status, AgentStatus::Running);
    assert_eq!(running.state.phase, TurnPhase::Acting);

    // Open ask -> Waiting with detail and timestamp
    let waiting = fold_lines(
        "waiting",
        &[
            hdr.clone(),
            t_start.clone(),
            edit_call.clone(),
            ask1.clone(),
        ],
    );
    assert_eq!(waiting.state.status, AgentStatus::Waiting);
    assert_eq!(waiting.state.phase, TurnPhase::Idle);
    assert_eq!(
        waiting.state.native_prompt_detail.as_deref(),
        Some("bash: run cargo test")
    );
    assert_eq!(
        waiting.state.waiting_since,
        Some(Timestamp::from_millisecond(1_760_000_002_000).unwrap())
    );

    // Two concurrent asks, one decided -> still Waiting on the remaining ask
    let still_waiting = fold_lines(
        "still-waiting",
        &[
            hdr.clone(),
            t_start.clone(),
            edit_call.clone(),
            ask1.clone(),
            ask2.clone(),
            decide1.clone(),
        ],
    );
    assert_eq!(still_waiting.state.status, AgentStatus::Waiting);
    assert_eq!(
        still_waiting.state.native_prompt_detail.as_deref(),
        Some("write")
    );
    assert_eq!(
        still_waiting.state.waiting_since,
        Some(Timestamp::from_millisecond(1_760_000_003_000).unwrap())
    );

    // Both asks decided -> back to Running(Acting)
    let resumed = fold_lines(
        "resumed",
        &[
            hdr.clone(),
            t_start.clone(),
            edit_call.clone(),
            ask1.clone(),
            ask2,
            decide1,
            decide2,
        ],
    );
    assert_eq!(resumed.state.status, AgentStatus::Running);
    assert_eq!(resumed.state.phase, TurnPhase::Acting);
    assert_eq!(resumed.state.waiting_since, None);
    assert_eq!(resumed.state.native_prompt_detail, None);

    // Ask across a settle: turn/end clears pending ask and a later approval/decided must not reopen Running.
    let settled_then_decided = fold_lines(
        "across-settle",
        &[
            hdr,
            t_start,
            ask1,
            event_line(
                "turn/end",
                3,
                1_760_000_004_000,
                json!({ "turn": 1, "reason": { "kind": "aborted", "reason": { "kind": "user" } } }),
            ),
            event_line(
                "approval/decided",
                4,
                1_760_000_004_500,
                json!({ "id": "req-1", "outcome": "cancelled" }),
            ),
        ],
    );
    assert_eq!(settled_then_decided.state.status, AgentStatus::Idle);
    assert_eq!(settled_then_decided.state.phase, TurnPhase::Idle);
    assert_eq!(settled_then_decided.state.waiting_since, None);
    assert_eq!(settled_then_decided.state.native_prompt_detail, None);
}

#[test]
fn fold_ignores_non_user_user_messages_and_control_tags() {
    let dir = tempfile::tempdir().unwrap();
    let created_ms = 1_760_000_000_000;
    let non_user_path = dir.path().join("non-user.jsonl");
    let lines = [
        header_line("sess-injected", created_ms, "/work/repo"),
        event_line("session/end-seed", 0, created_ms + 100, json!({})),
        user_message_line(1, created_ms + 200, "agent-instructions", "system rules"),
        user_message_line(2, created_ms + 300, "runtime-context", "env snapshot"),
        user_message_line(3, created_ms + 400, "skill-catalog", "available skills"),
        user_message_line(4, created_ms + 500, "time-context", "2026-12-02"),
        user_message_line(5, created_ms + 600, "model-selection", "deepseek-chat"),
    ];
    fs::write(
        &non_user_path,
        lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();

    let folded = fold_log(&read_session_log(&non_user_path).expect("non-user log"));
    assert_eq!(folded.state.status, AgentStatus::Idle);
    assert_eq!(folded.state.latest_prompt, None);
    assert_eq!(folded.first_event_at, None);
    assert_eq!(
        folded.last_activity,
        Timestamp::from_millisecond(created_ms).unwrap()
    );

    // Control-tagged user prompts are stripped by `sanitize_user_prompt`.
    for (idx, tag) in CONTROL_TAG_PREFIXES.iter().enumerate() {
        let p = dir.path().join(format!("ctrl-{idx}.jsonl"));
        let content = format!(
            "{}\n{}\n",
            header_line("sess-ctrl", created_ms, "/work/repo"),
            user_message_line(0, created_ms + 1000, "user", &format!("{tag}control text")),
        );
        fs::write(&p, content).unwrap();
        let folded = fold_log(&read_session_log(&p).expect("ctrl log"));
        assert_eq!(folded.state.latest_prompt, None, "tag {tag}");
    }

    // Real user message sets both `latest_prompt` and `first_event_at`.
    let real_path = dir.path().join("real-user.jsonl");
    let content = format!(
        "{}\n{}\n{}\n",
        header_line("sess-real", created_ms, "/work/repo"),
        user_message_line(0, created_ms + 200, "runtime-context", "injected"),
        user_message_line(1, created_ms + 900, "user", "ship task 1"),
    );
    fs::write(&real_path, content).unwrap();
    let folded = fold_log(&read_session_log(&real_path).expect("real log"));
    assert_eq!(folded.state.latest_prompt.as_deref(), Some("ship task 1"));
    assert_eq!(
        folded.first_event_at,
        Some(Timestamp::from_millisecond(created_ms + 900).unwrap())
    );

    // Only append-origin (`surfaceOp == "append"`) records count as visible user turns;
    // replacements (such as compaction checkpoints) and omitted `surfaceOp` records stay hidden.
    let replace_path = dir.path().join("surface-op.jsonl");
    let appended_user = user_message_line(0, created_ms + 1_000, "user", "visible prompt");
    let compact_checkpoint = json!({
        "type": "user/message",
        "seq": 1,
        "time": created_ms + 2_000,
        "surfaceOp": { "op": "replace", "startSeq": 0, "endSeq": 0 },
        "data": {
            "id": "msg-1",
            "role": "user",
            "content": [{ "type": "text", "text": "compacted summary" }],
            "source": { "kind": "compact-checkpoint" }
        }
    });
    let replaced_user = json!({
        "type": "user/message",
        "seq": 2,
        "time": created_ms + 3_000,
        "surfaceOp": { "op": "replace", "startSeq": 0, "endSeq": 1 },
        "data": {
            "id": "msg-2",
            "role": "user",
            "content": [{ "type": "text", "text": "model-only rewrite" }],
            "source": { "kind": "user" }
        }
    });
    let omitted_surface_op = event_line(
        "user/message",
        3,
        created_ms + 4_000,
        json!({
            "id": "msg-3",
            "role": "user",
            "content": [{ "type": "text", "text": "missing surfaceOp" }],
            "source": { "kind": "user" }
        }),
    );
    fs::write(
        &replace_path,
        format!(
            "{}\n{}\n{}\n{}\n{}\n",
            header_line("sess-surface", created_ms, "/work/repo"),
            appended_user,
            compact_checkpoint,
            replaced_user,
            omitted_surface_op,
        ),
    )
    .unwrap();
    let surface_log = read_session_log(&replace_path).expect("surfaceOp log");
    assert_eq!(surface_log.records.len(), 4);
    assert!(surface_log.records[0].is_append_surface);
    assert!(!surface_log.records[1].is_append_surface);
    assert!(!surface_log.records[2].is_append_surface);
    assert!(!surface_log.records[3].is_append_surface);
    let surface_folded = fold_log(&surface_log);
    assert_eq!(
        surface_folded.state.latest_prompt.as_deref(),
        Some("visible prompt")
    );
    assert_eq!(
        surface_folded.last_activity,
        Timestamp::from_millisecond(created_ms + 1_000).unwrap()
    );
}

#[test]
fn discovery_resolves_lossy_project_keys_by_header_cwd_skips_children_and_isolates_bad_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let colliding_bucket = dsh_home.join("sessions/--work-a-b--");

    let write_session = |bucket: &Path, id: &str, lines: &[serde_json::Value]| {
        let session_dir = bucket.join(id);
        fs::create_dir_all(&session_dir).unwrap();
        fs::write(session_dir.join(ZSTD_LOG_FILENAME), frame(lines)).unwrap();
    };

    // Two distinct workspaces colliding into the same lossy projectKey bucket.
    write_session(
        &colliding_bucket,
        "sess-slash",
        &[
            header_line("sess-slash", 1_760_000_000_000, "/work/a/b"),
            event_line("turn/start", 0, 1_760_000_001_000, json!({ "turn": 1 })),
            user_message_line(1, 1_760_000_001_100, "user", "slash workspace"),
        ],
    );
    write_session(
        &colliding_bucket,
        "sess-dash",
        &[
            header_line("sess-dash", 1_760_000_000_500, "/work/a-b"),
            event_line("turn/start", 0, 1_760_000_001_500, json!({ "turn": 1 })),
        ],
    );
    // Child session with `parentSession` must never be returned.
    write_session(
        &colliding_bucket,
        "sess-child-parent",
        &[json!({
            "type": "session",
            "version": 4,
            "id": "sess-child-parent",
            "createdAt": 1_760_000_002_000_i64,
            "cwd": "/work/a/b",
            "isSeeded": false,
            "delegationDepth": 1,
            "parentSession": "sess-slash"
        })],
    );
    // Child session with `origin: "subagent"` must never be returned.
    write_session(
        &colliding_bucket,
        "sess-child-origin",
        &[json!({
            "type": "session",
            "version": 4,
            "id": "sess-child-origin",
            "createdAt": 1_760_000_002_500_i64,
            "cwd": "/work/a/b",
            "isSeeded": false,
            "delegationDepth": 1,
            "origin": "subagent"
        })],
    );
    // Corrupt session in the same bucket costs itself alone.
    let corrupt_dir = colliding_bucket.join("sess-corrupt");
    fs::create_dir_all(&corrupt_dir).unwrap();
    fs::write(corrupt_dir.join(ZSTD_LOG_FILENAME), b"not-zstd-bytes").unwrap();

    // Non-v4 session in another bucket costs itself alone.
    let old_dir = dsh_home.join("sessions/--other--/sess-v3");
    fs::create_dir_all(&old_dir).unwrap();
    fs::write(
        old_dir.join(PLAIN_LOG_FILENAME),
        "{\"type\":\"session\",\"version\":3,\"id\":\"sess-v3\",\"createdAt\":1000,\"cwd\":\"/work/a/b\",\"isSeeded\":false,\"delegationDepth\":0}\n",
    )
    .unwrap();

    let mut harness = DiscoveryCacheHarness::new();
    let found = harness.refresh(&dsh_home, &[Path::new("/work/a/b")], Instant::now());
    assert_eq!(found.len(), 1, "found: {found:?}");
    assert_eq!(found[0].session_id.as_str(), "sess-slash");
    assert_eq!(found[0].workspace, PathBuf::from("/work/a/b"));
    assert_eq!(
        found[0].transcript_path,
        colliding_bucket.join("sess-slash").join(ZSTD_LOG_FILENAME)
    );
    let LocalSessionProjection::Lifecycle(state) = &found[0].projection else {
        panic!("expected Lifecycle projection");
    };
    assert_eq!(state.status, AgentStatus::Running);
    assert_eq!(state.latest_prompt.as_deref(), Some("slash workspace"));
}

#[test]
fn discovery_cache_does_not_redecode_unchanged_logs() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let session_dir = dsh_home.join("sessions/--work-cache--/sess-cache");
    fs::create_dir_all(&session_dir).unwrap();
    let log_path = session_dir.join(ZSTD_LOG_FILENAME);

    let mut bytes = frame(&[
        header_line("sess-cache", 1_760_000_000_000, "/work/cache"),
        event_line("turn/start", 0, 1_760_000_001_000, json!({ "turn": 1 })),
    ]);
    fs::write(&log_path, &bytes).unwrap();

    let mut harness = DiscoveryCacheHarness::new();
    let t0 = Instant::now();
    let first = harness.refresh(&dsh_home, &[Path::new("/work/cache")], t0);
    assert_eq!(first.len(), 1);
    let (scans_after_first, parses_after_first) = harness.work();
    assert_eq!(scans_after_first, 1);
    assert_eq!(parses_after_first, 1);

    // Unchanged log on subsequent refresh does zero re-scans and zero re-decodes.
    let second = harness.refresh(
        &dsh_home,
        &[Path::new("/work/cache")],
        t0 + Duration::from_secs(10),
    );
    assert_eq!(second.len(), 1);
    assert_eq!(harness.work(), (scans_after_first, parses_after_first));

    // Appending a frame invalidates the file stamp and re-decodes the updated turn state.
    bytes.extend_from_slice(&frame(&[event_line(
        "turn/end",
        1,
        1_760_000_005_000,
        json!({ "turn": 1, "reason": { "kind": "completed" } }),
    )]));
    fs::write(&log_path, &bytes).unwrap();

    let third = harness.refresh(
        &dsh_home,
        &[Path::new("/work/cache")],
        t0 + Duration::from_secs(20),
    );
    assert_eq!(third.len(), 1);
    assert!(harness.work().1 > parses_after_first);
    let LocalSessionProjection::Lifecycle(state) = &third[0].projection else {
        panic!("expected Lifecycle projection");
    };
    assert_eq!(state.status, AgentStatus::Success);
}

#[test]
fn interactive_process_claims_dsh_tui_and_refuses_non_interactive_and_foreign_backends() {
    let cases = [
        ("dsh-tui", true),
        ("dst", true),
        ("node /home/u/.local/bin/dsh-tui", true),
        ("node /home/u/.local/bin/dst --resume sess-1", true),
        ("dsh-tui --backend dsh", true),
        ("dsh-tui --backend=dsh", true),
        ("dsh-tui --profile custom --backend dsh", true),
        ("dsh-tui --backend claude --backend dsh", true),
        ("dsh-tui -- --backend claude", true),
        ("dsh-tui -- doctor", true),
        ("dsh-tui -- --version", true),
        (
            "/usr/bin/rimz agents exec deepseek --request-file /runtime/exec.json",
            true,
        ),
        ("dsh-tui run -p hi", false),
        ("dsh-tui -p hi", false),
        ("dsh-tui --print hi", false),
        ("dsh-tui cli status", false),
        ("dsh-tui dsh --version", false),
        ("dsh-tui session list", false),
        ("dsh-tui models", false),
        ("dsh-tui skills", false),
        ("dsh-tui mcp", false),
        ("dsh-tui auth", false),
        ("dsh-tui capabilities", false),
        ("dsh-tui update", false),
        ("dsh-tui migrate", false),
        ("dsh-tui doctor", false),
        ("dsh-tui safe", false),
        ("dsh-tui version", false),
        ("dsh-tui --version", false),
        ("dsh-tui -v", false),
        ("dsh-tui help", false),
        ("dsh-tui --help", false),
        ("dsh-tui -h", false),
        ("dsh-tui --dump-config", false),
        ("dsh-tui --profile dev --dump-default-config", false),
        ("dsh-tui --dump-config-schema", false),
        ("dsh-tui -V", false),
        ("dsh-tui --backend claude", false),
        ("dsh-tui --backend=claude", false),
        ("dsh-tui --backend codex", false),
        ("dsh-tui --backend=codex", false),
        ("dsh-tui --profile dev --backend claude", false),
        ("dsh-tui --backend", false),
        ("dsh-tui --backend=", false),
        ("node /home/u/.local/bin/dsh-tui --backend claude", false),
        ("node /home/u/.local/bin/dst doctor", false),
    ];

    let actual: Vec<_> = cases
        .iter()
        .map(|(cmd, _)| (*cmd, DeepSeekAdapter.is_interactive_process(cmd)))
        .collect();
    assert_eq!(actual, cases.to_vec());
}

#[test]
fn config_home_reads_only_passed_login_env() {
    let cases = [
        (
            BTreeMap::from([("HOME".into(), "/fixture/home".into())]),
            Some(PathBuf::from("/fixture/home/.dsh")),
        ),
        (
            BTreeMap::from([("DSH_HOME".into(), "/selected/dsh".into())]),
            Some(PathBuf::from("/selected/dsh")),
        ),
        (
            BTreeMap::from([
                ("HOME".into(), "/fixture/home".into()),
                ("DSH_HOME".into(), "/selected/dsh".into()),
            ]),
            Some(PathBuf::from("/selected/dsh")),
        ),
        (
            BTreeMap::from([
                ("HOME".into(), "/fixture/home".into()),
                ("DSH_HOME".into(), String::new()),
            ]),
            Some(PathBuf::from("/fixture/home/.dsh")),
        ),
        (
            BTreeMap::from([
                ("HOME".into(), "/fixture/home".into()),
                ("DSH_HOME".into(), "relative/dsh".into()),
            ]),
            Some(PathBuf::from("/fixture/home/.dsh")),
        ),
        (BTreeMap::new(), None),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(env, _)| DeepSeekAdapter.config_home(env))
        .collect();
    let expected: Vec<_> = cases.into_iter().map(|(_, expected)| expected).collect();
    assert_eq!(actual, expected);
}

#[test]
fn launch_argv_renders_stock_and_double_dash_prompt() {
    let def = crate::agents::registry::find_definition("deepseek").expect("deepseek builtin");
    assert_eq!(def.spec().kind, DEEPSEEK_SPEC.kind);

    let stock = compile_provider_argv(
        def,
        "deepseek",
        &ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
        Path::new("/repo"),
    )
    .expect("stock launch compiles");
    assert_eq!(stock, vec!["dsh-tui"]);

    let prompted = compile_provider_argv(
        def,
        "deepseek",
        &ExecAction::Launch {
            prompt: Some("-v fix parser".to_owned()),
            extra_args: Vec::new(),
        },
        Path::new("/repo"),
    )
    .expect("prompted launch compiles");
    assert_eq!(prompted, vec!["dsh-tui", "--", "-v fix parser"]);
}

#[test]
fn conformance_fixture_observation_exercises_reader_and_fold() {
    let obs = fixture_observation();
    assert_eq!(obs.kind.as_str(), "deepseek");
    assert!(obs.workspace.is_absolute());
    assert!(obs.transcript_path.is_absolute());
    assert!(obs.last_activity >= obs.created_at);
    assert!(obs.first_event_at.is_some());
    let LocalSessionProjection::Lifecycle(state) = obs.projection else {
        panic!("expected Lifecycle projection");
    };
    assert_eq!(state.status, AgentStatus::Success);
    assert_eq!(state.latest_prompt.as_deref(), Some("hello deepseek"));
}

fn surface_event_line(
    kind: &str,
    seq: u64,
    time_ms: i64,
    surface_op: serde_json::Value,
    data: serde_json::Value,
) -> serde_json::Value {
    json!({
        "type": kind,
        "seq": seq,
        "time": time_ms,
        "surfaceOp": surface_op,
        "data": data
    })
}

#[test]
fn fold_tracks_ask_user_question_open_result_across_settle_and_timed_mode() {
    let dir = tempfile::tempdir().unwrap();
    let fold_lines = |name: &str, lines: &[serde_json::Value]| {
        let path = dir.path().join(format!("{name}.zstd"));
        fs::write(&path, frame(lines)).unwrap();
        let log = read_session_log(&path).expect("log parses");
        fold_log(&log)
    };

    let t0 = 1_760_000_000_000_i64;
    let hdr = header_line("sess-q", t0, "/work/repo");
    let t_start = event_line("turn/start", 0, t0 + 1_000, json!({ "turn": 1 }));
    let ask_q = event_line(
        "tool/call",
        1,
        t0 + 2_000,
        json!({
            "turn": 1,
            "step": 1,
            "callId": "call-q1",
            "name": "ask_user_question",
            "arguments": serde_json::to_string(&json!({
                "questions": [{
                    "id": "deploy",
                    "header": "Target",
                    "question": "Deploy to staging or production?",
                    "options": [
                        { "label": "Staging" },
                        { "label": "Production" }
                    ]
                }]
            }))
            .unwrap()
        }),
    );
    let ask_result = surface_event_line(
        "tool/result",
        2,
        t0 + 4_000,
        json!("append"),
        json!({
            "turn": 1,
            "step": 1,
            "message": {
                "id": "tr-q1",
                "role": "tool",
                "toolCallId": "call-q1",
                "content": [{ "type": "text", "text": "{\"answers\":{\"deploy\":\"Staging\"}}" }],
                "isError": false
            }
        }),
    );

    // Unresolved ask_user_question tool/call raises Waiting with question text.
    let waiting = fold_lines(
        "open-question",
        &[hdr.clone(), t_start.clone(), ask_q.clone()],
    );
    assert_eq!(waiting.state.status, AgentStatus::Waiting);
    assert_eq!(waiting.state.phase, TurnPhase::Idle);
    assert_eq!(
        waiting.state.native_prompt_detail.as_deref(),
        Some("Deploy to staging or production?")
    );
    assert_eq!(
        waiting.state.waiting_since,
        Some(Timestamp::from_millisecond(t0 + 2_000).unwrap())
    );

    // Matching tool/result clears Waiting and returns to Running.
    let answered = fold_lines(
        "answered-question",
        &[hdr.clone(), t_start.clone(), ask_q.clone(), ask_result],
    );
    assert_eq!(answered.state.status, AgentStatus::Running);
    assert_eq!(answered.state.phase, TurnPhase::Reasoning);
    assert_eq!(answered.state.waiting_since, None);
    assert_eq!(answered.state.native_prompt_detail, None);

    // Keyed wait tested across a settle: turn/end clears pending question and a late tool/result
    // must not reopen Running.
    let settled_then_late_result = fold_lines(
        "question-across-settle",
        &[
            hdr.clone(),
            t_start.clone(),
            ask_q,
            event_line(
                "turn/end",
                2,
                t0 + 3_000,
                json!({ "turn": 1, "reason": { "kind": "aborted", "reason": { "kind": "user" } } }),
            ),
            surface_event_line(
                "tool/result",
                3,
                t0 + 3_500,
                json!("append"),
                json!({
                    "turn": 1,
                    "step": 1,
                    "message": {
                        "id": "tr-late",
                        "role": "tool",
                        "toolCallId": "call-q1",
                        "content": [{ "type": "text", "text": "cancelled" }],
                        "isError": true
                    }
                }),
            ),
        ],
    );
    assert_eq!(settled_then_late_result.state.status, AgentStatus::Idle);
    assert_eq!(settled_then_late_result.state.phase, TurnPhase::Idle);
    assert_eq!(settled_then_late_result.state.waiting_since, None);
    assert_eq!(settled_then_late_result.state.native_prompt_detail, None);

    // Timed mode returns an immediate `{pending: true}` tool/result; that result clears the wait
    // and returns the fold to Running.
    let timed_call = event_line(
        "tool/call",
        1,
        t0 + 2_000,
        json!({
            "turn": 1,
            "step": 1,
            "callId": "call-timed",
            "name": "ask_user_question",
            "arguments": "{\"questions\":[{\"id\":\"q1\",\"question\":\"Continue?\"}]}"
        }),
    );
    let timed_pending_result = surface_event_line(
        "tool/result",
        2,
        t0 + 2_500,
        json!("append"),
        json!({
            "turn": 1,
            "step": 1,
            "message": {
                "id": "tr-timed",
                "role": "tool",
                "toolCallId": "call-timed",
                "content": [{ "type": "text", "text": "{\"pending\":true,\"callId\":\"call-timed\"}" }],
                "isError": false
            }
        }),
    );
    let timed = fold_lines(
        "timed-mode",
        &[hdr, t_start, timed_call, timed_pending_result],
    );
    assert_eq!(timed.state.status, AgentStatus::Running);
    assert_eq!(timed.state.waiting_since, None);
    assert_eq!(timed.state.native_prompt_detail, None);
}

#[test]
fn discovery_rejects_foreign_cwd_and_child_sessions_without_full_log_decode() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let bucket = dsh_home.join("sessions/--shared--");

    let write_session = |id: &str, lines: &[serde_json::Value]| {
        let session_dir = bucket.join(id);
        fs::create_dir_all(&session_dir).unwrap();
        fs::write(session_dir.join(ZSTD_LOG_FILENAME), frame(lines)).unwrap();
    };

    write_session(
        "sess-match",
        &[
            header_line("sess-match", 1_760_000_000_000, "/work/room"),
            event_line("turn/start", 0, 1_760_000_001_000, json!({ "turn": 1 })),
        ],
    );
    write_session(
        "sess-foreign",
        &[
            header_line("sess-foreign", 1_760_000_000_100, "/work/other"),
            event_line("turn/start", 0, 1_760_000_001_100, json!({ "turn": 1 })),
        ],
    );
    write_session(
        "sess-child",
        &[
            json!({
                "type": "session",
                "version": 4,
                "id": "sess-child",
                "createdAt": 1_760_000_000_200_i64,
                "cwd": "/work/room",
                "isSeeded": false,
                "delegationDepth": 1,
                "parentSession": "sess-match"
            }),
            event_line("turn/start", 0, 1_760_000_001_200, json!({ "turn": 1 })),
        ],
    );

    let mut harness = DiscoveryCacheHarness::new();
    let (_, _, reads_before) = crate::agents::local_session_cache::testkit::read_counts();
    let found = harness.refresh(&dsh_home, &[Path::new("/work/room")], Instant::now());
    let (_, _, reads_after) = crate::agents::local_session_cache::testkit::read_counts();

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].session_id.as_str(), "sess-match");
    assert_eq!(
        reads_after - reads_before,
        1,
        "only the matching root session should trigger a full log decode"
    );
}
