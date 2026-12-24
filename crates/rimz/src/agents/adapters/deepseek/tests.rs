use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde_json::json;

use super::log::{
    PLAIN_LOG_FILENAME, RecordKind, TurnEndOutcome, ZSTD_LOG_FILENAME, read_session_header,
    read_session_log, resolve_log_path,
};
use super::session::{
    DiscoveryCacheHarness, SessionLogLookup, fixture_observation, fold_log, locate_session_log,
};
use super::{DEEPSEEK_SPEC, DeepSeekAdapter};
use crate::agents::capabilities::{
    ContextCapability, LaunchCapability, SessionCapability, SpendingCapability,
    TranscriptCapability,
};
use crate::agents::context::reading::ContextFill;
use crate::agents::context::record::AgentContextRecord;
use crate::agents::lifecycle::TurnPhase;
use crate::agents::transcript::TranscriptCursor;
use crate::agents::{
    AgentContext, AgentState, AgentStatus, CONTROL_TAG_PREFIXES, LocalContextRefreshCtx,
    LocalSessionProjection, RefreshTrigger, TranscriptMessage, TranscriptPosition, TranscriptRole,
    TranscriptStat,
};
use crate::harness::launch::{AgentProcessCompileErr, ExecAction, compile_provider_argv};
use crate::ids::AgentSessionId;
use crate::store::snapshot::AgentCard;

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
    let records = log.records_from(0);
    assert_eq!(records.len(), 3);
    assert_eq!(records[0].seq, 0);
    assert_eq!(records[1].seq, 1);
    assert_eq!(records[2].seq, 2);
    assert_eq!(
        records[2].time,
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
    assert_eq!(partial.records_from(0).len(), 1);
    assert_eq!(partial.records_from(0)[0].seq, 0);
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
    assert_eq!(checked.records_from(0).len(), 1);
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
            outcome: TurnEndOutcome::Completed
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
    assert_eq!(log.records_from(0).len(), 1);
    assert_eq!(log.records_from(0)[0].seq, 0);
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
    assert_eq!(log.records_from(0).len(), 2);
    assert_eq!(log.records_from(0)[0].seq, 0);
    assert_eq!(log.records_from(0)[1].seq, 2);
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

    // Ask across a settle: turn/end clears pending ask and a later approval/decided must not reopen
    // Running.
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
    let surface_records = surface_log.records_from(0);
    assert_eq!(surface_records.len(), 4);
    assert!(surface_records[0].is_append_surface);
    assert!(!surface_records[1].is_append_surface);
    assert!(!surface_records[2].is_append_surface);
    assert!(!surface_records[3].is_append_surface);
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
    // Ordinary `/fork` or rewind carries `parentSession` without `origin: "subagent"`:
    // it is a root session and must be discovered.
    write_session(
        &colliding_bucket,
        "sess-fork",
        &[
            json!({
                "type": "session",
                "version": 4,
                "id": "sess-fork",
                "createdAt": 1_760_000_002_000_i64,
                "cwd": "/work/a/b",
                "isSeeded": true,
                "delegationDepth": 0,
                "parentSession": "sess-slash"
            }),
            event_line(
                "session/end-seed",
                0,
                1_760_000_002_100,
                json!({ "inherited": true }),
            ),
        ],
    );
    // Delegated subagent child (`origin: "subagent"`, with or without `parentSession`)
    // must never be returned.
    write_session(
        &colliding_bucket,
        "sess-child-subagent",
        &[json!({
            "type": "session",
            "version": 4,
            "id": "sess-child-subagent",
            "createdAt": 1_760_000_002_300_i64,
            "cwd": "/work/a/b",
            "isSeeded": false,
            "delegationDepth": 1,
            "parentSession": "sess-slash",
            "origin": "subagent"
        })],
    );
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
    assert_eq!(found.len(), 2, "found: {found:?}");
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
    assert_eq!(found[1].session_id.as_str(), "sess-fork");
    assert_eq!(found[1].workspace, PathBuf::from("/work/a/b"));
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
    assert!(obs.fresh_binding_at.is_some());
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

fn append_assistant_line(
    seq: u64,
    time_ms: i64,
    model: &str,
    content: serde_json::Value,
    usage: Option<serde_json::Value>,
) -> serde_json::Value {
    let mut data = json!({
        "turn": 1,
        "step": 1,
        "message": {
            "id": format!("a-{seq}"),
            "role": "assistant",
            "content": content,
            "source": { "kind": "model", "provider": "deepseek-official", "model": model }
        },
        "stream": []
    });
    if let Some(usage) = usage {
        data["usage"] = usage;
    }
    surface_event_line("assistant/message", seq, time_ms, json!("append"), data)
}

fn request_header_line(
    seq: u64,
    time_ms: i64,
    model: &str,
    effort: Option<&str>,
) -> serde_json::Value {
    let mut config = json!({
        "provider": "deepseek-official",
        "model": model
    });
    if let Some(effort) = effort {
        config["reasoningEffort"] = json!(effort);
    }
    event_line(
        "request/header",
        seq,
        time_ms,
        json!({
            "header": { "config": config },
            "reason": "initial"
        }),
    )
}

fn request_context_line(
    seq: u64,
    time_ms: i64,
    model: &str,
    context_window: Option<u64>,
) -> serde_json::Value {
    let mut data = json!({
        "provider": "deepseek-official",
        "model": model
    });
    if let Some(window) = context_window {
        data["contextWindow"] = json!(window);
    }
    event_line("request/context", seq, time_ms, data)
}

fn refresh_ctx<'a>(
    login_env: &'a BTreeMap<String, String>,
    agent_id: &'a str,
    prior_path: Option<&'a str>,
    prior_stat: Option<&'a TranscriptStat>,
    pricing_path: &'a Path,
) -> LocalContextRefreshCtx<'a> {
    LocalContextRefreshCtx {
        login_env,
        agent_id,
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: prior_path,
        prior_transcript_stat: prior_stat,
        prior_model_context_limits_key: None,
        prior_spend_fold: None,
        open_permission_since: None,
        prior_permission_settle: None,
        shared_pricing_cache_path: pricing_path,
    }
}

fn card_from_context(
    context: AgentContext,
    folded_usage: Option<crate::agents::AgentUsageSummary>,
) -> AgentCard {
    let mut agent = AgentState::stub("deepseek", "sess-ctx", AgentStatus::Success);
    if let Some(usage) = folded_usage {
        agent.usage = usage;
    }
    agent.attach_context(Some(context));
    AgentCard::from_agent(
        &agent,
        Timestamp::from_millisecond(1_760_000_050_000).unwrap(),
    )
}

#[test]
fn resume_argv_renders_dsh_tui_resume_and_fork_stays_unsupported() {
    let def = crate::agents::registry::find_definition("deepseek").expect("deepseek builtin");
    let resumed = compile_provider_argv(
        def,
        "deepseek",
        &ExecAction::Resume {
            session_id: "sess-42".to_owned(),
            extra_args: Vec::new(),
        },
        Path::new("/repo"),
    )
    .expect("resume argv compiles");
    assert_eq!(resumed, vec!["dsh-tui", "--resume", "sess-42"]);
    assert!(def.spec().launch.fork.is_none());
    assert_eq!(def.spec().launch.fork_command("sess-42"), None);
}

#[test]
fn resumed_session_id_from_cmdline_parses_real_forms_and_rejects_bare_and_foreign() {
    let cases = [
        ("dsh-tui --resume sess-1", Some("sess-1")),
        ("dsh-tui --resume=sess-1", Some("sess-1")),
        ("dst --resume sess-2", Some("sess-2")),
        ("dst --resume=sess-2", Some("sess-2")),
        (
            "node /home/u/.local/bin/dsh-tui --resume sess-3",
            Some("sess-3"),
        ),
        (
            "node /home/u/.dsh/profiles/dsh-tui/node_modules/@deepseek-harness-tui/dsh-tui/bin/dsh-tui.js --resume=sess-4",
            None,
        ),
        (
            "dsh-tui --profile dev --resume sess-5 --backend dsh",
            Some("sess-5"),
        ),
        ("dsh-tui --resume sess-1 --resume sess-2", Some("sess-2")),
        ("dsh-tui -c --resume sess-6", Some("sess-6")),
        (
            "dsh-tui --resume sess-7 -- --resume ignored",
            Some("sess-7"),
        ),
        ("dsh-tui --resume", None),
        ("dsh-tui --resume=", None),
        ("dsh-tui --resume --backend dsh", None),
        ("dsh-tui -c", None),
        ("dsh-tui -c sess-8", None),
        ("dsh-tui --continue", None),
        ("dsh-tui --continue sess-9", None),
        ("dsh-tui --resume sess-1 -c", None),
        ("dsh-tui --resume sess-1 --continue", None),
        ("dsh-tui --resume sess-1 --resume", None),
        ("dsh-tui --profile --resume sess-1", None),
        ("dsh-tui -- --resume sess-1", None),
        ("dsh-tui --resume sess-1 --backend claude", None),
        ("dsh-tui --backend=codex --resume sess-1", None),
        ("dsh-tui --resume sess-1 --dump-config", None),
        ("dsh-tui run -p hi --resume sess-1", None),
        ("claude --resume sess-1", None),
        ("dsh-tui.js --resume sess-1", None),
        (
            "/usr/bin/rimz agents exec deepseek --request-file /runtime/exec.json",
            None,
        ),
    ];

    let actual: Vec<_> = cases
        .iter()
        .map(|(cmd, _)| {
            let parsed = DeepSeekAdapter.resumed_session_id_from_cmdline(cmd);
            (*cmd, parsed.map(|id| id.to_string()))
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(cmd, id)| (*cmd, id.map(str::to_owned)))
        .collect();
    assert_eq!(actual, expected);

    assert_eq!(
        crate::agents::registry::resumed_session_id_from_cmdline("dsh-tui --resume sess-reg")
            .as_deref(),
        Some("sess-reg")
    );
}

#[test]
fn local_conversation_present_and_session_transcript_resolve_across_buckets() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let login_env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let cwd = Path::new("/work/current");

    // Non-existent DSH_HOME cannot prove absence -> None.
    assert_eq!(
        DeepSeekAdapter.local_conversation_present(
            &AgentSessionId::from("sess-missing"),
            cwd,
            &login_env
        ),
        None
    );
    assert_eq!(
        DeepSeekAdapter.local_conversation_present(
            &AgentSessionId::from("sess-missing"),
            cwd,
            &BTreeMap::new()
        ),
        None
    );

    // Existing DSH_HOME without sessions/ proves absence -> Some(false).
    fs::create_dir_all(&dsh_home).unwrap();
    assert_eq!(
        DeepSeekAdapter.local_conversation_present(
            &AgentSessionId::from("sess-missing"),
            cwd,
            &login_env
        ),
        Some(false)
    );

    // Zstd v4 log in the matching cwd bucket -> Some(true).
    let zstd_dir = dsh_home.join("sessions/--work-current--/sess-zstd");
    fs::create_dir_all(&zstd_dir).unwrap();
    let zstd_path = zstd_dir.join(ZSTD_LOG_FILENAME);
    fs::write(
        &zstd_path,
        frame(&[header_line("sess-zstd", 1_760_000_000_000, "/work/current")]),
    )
    .unwrap();

    // Plain v4 log in ANOTHER cwd bucket -> still Some(true) because dsh scans all project dirs.
    let other_dir = dsh_home.join("sessions/--work-other--/sess-other-cwd");
    fs::create_dir_all(&other_dir).unwrap();
    let other_path = other_dir.join(PLAIN_LOG_FILENAME);
    fs::write(
        &other_path,
        format!(
            "{}\n",
            header_line("sess-other-cwd", 1_760_000_000_000, "/work/other")
        ),
    )
    .unwrap();

    // Encoded segment id (`:` `/` `~` -> `~003A` `~002F` `~007E`).
    let encoded_id = "sess:a/b~1";
    let encoded_dir = dsh_home.join("sessions/--work-other--/sess~003Aa~002Fb~007E1");
    fs::create_dir_all(&encoded_dir).unwrap();
    let encoded_path = encoded_dir.join(ZSTD_LOG_FILENAME);
    fs::write(
        &encoded_path,
        frame(&[header_line(encoded_id, 1_760_000_000_000, "/work/other")]),
    )
    .unwrap();

    // v3-only directory (old filename and v3 header in v4 filename) -> Some(false).
    let v3_dir = dsh_home.join("sessions/--work-current--/sess-v3-only");
    fs::create_dir_all(&v3_dir).unwrap();
    fs::write(
        v3_dir.join("session.v3.jsonl"),
        "{\"type\":\"session\",\"version\":3,\"id\":\"sess-v3-only\",\"createdAt\":1000}\n",
    )
    .unwrap();
    let v3_in_v4 = dsh_home.join("sessions/--work-current--/sess-v3-hdr");
    fs::create_dir_all(&v3_in_v4).unwrap();
    fs::write(
        v3_in_v4.join(PLAIN_LOG_FILENAME),
        "{\"type\":\"session\",\"version\":3,\"id\":\"sess-v3-hdr\",\"createdAt\":1000,\"isSeeded\":false,\"delegationDepth\":0}\n",
    )
    .unwrap();

    // Wrong header id in expected dir -> Some(false).
    let wrong_id_dir = dsh_home.join("sessions/--work-current--/sess-wrong");
    fs::create_dir_all(&wrong_id_dir).unwrap();
    fs::write(
        wrong_id_dir.join(PLAIN_LOG_FILENAME),
        format!(
            "{}\n",
            header_line("sess-different", 1_760_000_000_000, "/work/current")
        ),
    )
    .unwrap();

    assert_eq!(
        DeepSeekAdapter.local_conversation_present(
            &AgentSessionId::from("sess-zstd"),
            cwd,
            &login_env
        ),
        Some(true)
    );
    assert_eq!(
        DeepSeekAdapter.local_conversation_present(
            &AgentSessionId::from("sess-other-cwd"),
            cwd,
            &login_env
        ),
        Some(true)
    );
    assert_eq!(
        DeepSeekAdapter.local_conversation_present(
            &AgentSessionId::from(encoded_id),
            cwd,
            &login_env
        ),
        Some(true)
    );
    assert_eq!(
        DeepSeekAdapter.local_conversation_present(
            &AgentSessionId::from("sess-absent"),
            cwd,
            &login_env
        ),
        Some(false)
    );
    assert_eq!(
        DeepSeekAdapter.local_conversation_present(
            &AgentSessionId::from("sess-v3-only"),
            cwd,
            &login_env
        ),
        Some(false)
    );
    assert_eq!(
        DeepSeekAdapter.local_conversation_present(
            &AgentSessionId::from("sess-v3-hdr"),
            cwd,
            &login_env
        ),
        Some(false)
    );
    assert_eq!(
        DeepSeekAdapter.local_conversation_present(
            &AgentSessionId::from("sess-wrong"),
            cwd,
            &login_env
        ),
        Some(false)
    );

    assert_eq!(
        DeepSeekAdapter.session_transcript("sess-zstd", None, &login_env),
        Some(zstd_path.clone())
    );
    assert_eq!(
        DeepSeekAdapter.session_transcript("sess-other-cwd", None, &login_env),
        Some(other_path.clone())
    );
    assert_eq!(
        DeepSeekAdapter.session_transcript(encoded_id, None, &login_env),
        Some(encoded_path)
    );
    assert_eq!(
        DeepSeekAdapter.session_transcript("sess-absent", None, &login_env),
        None
    );
    // A prior_path belonging to another session must not be reused.
    assert_eq!(
        DeepSeekAdapter.session_transcript("sess-other-cwd", Some(&zstd_path), &login_env),
        Some(other_path)
    );
}

#[test]
fn history_golden_filters_all_non_user_sources_and_replace_records_and_keeps_visible_assistant_text()
 {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(ZSTD_LOG_FILENAME);
    let t0 = 1_760_000_000_000_i64;
    let mut seq = 0_u64;
    let mut next_seq = || {
        let cur = seq;
        seq += 1;
        cur
    };

    let mut lines = vec![
        header_line("sess-hist", t0, "/work/repo"),
        surface_event_line(
            "system/message",
            next_seq(),
            t0 + 100,
            json!("append"),
            json!({ "id": "sys-0", "role": "system", "content": [{ "type": "text", "text": "system prompt" }], "source": { "kind": "system-prompt" } }),
        ),
        surface_event_line(
            "developer/message",
            next_seq(),
            t0 + 200,
            json!("append"),
            json!({ "turn": 1, "step": 1, "message": { "id": "dev-0", "role": "developer", "content": [{ "type": "text", "text": "dev notice" }], "source": { "kind": "runtime-context" } } }),
        ),
    ];

    // Every non-user MessageSourceMap kind declared across dsh packages must never render as the
    // user.
    let non_user_kinds = [
        "agent-instructions",
        "runtime-context",
        "skill-catalog",
        "time-context",
        "model-selection",
        "compact-checkpoint",
        "user-question-reply",
        "goal",
        "tool-goal",
        "action-cards",
        "user-approval",
        "plan-mode",
        "tool-jobs",
        "schedule",
        "working-directory",
        "agent-message",
        "subagent-settled",
        "skill-invocation",
        "session-reference",
        "tool-registry",
        "repeat-tool-reminder",
        "ptc-mode",
        "tmux-context",
        "dsh-session-title-llm",
        "cordis-host-runner",
        "team-message",
        "hooks-claude-code",
        "hooks-codex",
    ];
    for (idx, kind) in non_user_kinds.iter().enumerate() {
        lines.push(user_message_line(
            next_seq(),
            t0 + 1_000 + idx as i64,
            kind,
            &format!("injected from {kind}"),
        ));
    }

    // Real user turn 1
    let user1_at = t0 + 10_000;
    lines.push(user_message_line(
        next_seq(),
        user1_at,
        "user",
        "audit the parser",
    ));
    // Assistant attempt (failed/retried, non-surface) must not appear.
    lines.push(event_line(
        "assistant/attempt",
        next_seq(),
        t0 + 11_000,
        json!({ "turn": 1, "step": 1, "stream": [] }),
    ));
    // Tool-only assistant step (reasoning + tool-call, no visible text) must not appear.
    lines.push(append_assistant_line(
        next_seq(),
        t0 + 12_000,
        "deepseek-flash",
        json!([
            { "type": "reasoning", "text": "checking files" },
            { "type": "tool-call", "callId": "c1", "name": "read", "arguments": "{\"path\":\"a.rs\"}" }
        ]),
        None,
    ));
    lines.push(event_line(
        "tool/call",
        next_seq(),
        t0 + 12_100,
        json!({ "turn": 1, "step": 1, "callId": "c1", "name": "read", "arguments": "{}" }),
    ));
    lines.push(surface_event_line(
        "tool/result",
        next_seq(),
        t0 + 12_200,
        json!("append"),
        json!({ "turn": 1, "step": 1, "message": { "id": "tr-1", "role": "tool", "toolCallId": "c1", "content": [{ "type": "text", "text": "file body" }], "isError": false, "source": { "kind": "tool", "callId": "c1" } } }),
    ));
    // Visible assistant reply with reasoning + text + tool-call blocks keeps only text blocks.
    let asst1_at = t0 + 13_000;
    lines.push(append_assistant_line(
        next_seq(),
        asst1_at,
        "deepseek-flash",
        json!([
            { "type": "reasoning", "text": "private chain of thought" },
            { "type": "text", "text": "Found two issues." },
            { "type": "tool-call", "callId": "c2", "name": "edit", "arguments": "{}" },
            { "type": "text", "text": "Both are fixed." }
        ]),
        None,
    ));
    // Replacement records (compaction checkpoint, replaced user, replaced assistant) must never
    // render.
    lines.push(surface_event_line(
        "user/message",
        next_seq(),
        t0 + 14_000,
        json!({ "op": "replace", "startSeq": 0, "endSeq": 5 }),
        json!({ "id": "u-rep", "role": "user", "content": [{ "type": "text", "text": "rewritten user" }], "source": { "kind": "user" } }),
    ));
    lines.push(surface_event_line(
        "assistant/message",
        next_seq(),
        t0 + 14_500,
        json!({ "op": "replace", "startSeq": 0, "endSeq": 5 }),
        json!({ "turn": 1, "step": 2, "message": { "id": "a-rep", "role": "assistant", "content": [{ "type": "text", "text": "rewritten assistant" }], "source": { "kind": "model", "provider": "deepseek-official", "model": "deepseek-flash" } }, "stream": [] }),
    ));
    // Missing surfaceOp and control-tagged user prompts must never render.
    lines.push(event_line(
        "user/message",
        next_seq(),
        t0 + 15_000,
        json!({
            "id": "u-missing-op",
            "role": "user",
            "content": [{ "type": "text", "text": "missing surface op" }],
            "source": { "kind": "user" }
        }),
    ));
    lines.push(user_message_line(
        next_seq(),
        t0 + 15_500,
        "user",
        &format!("{}synthetic wake", CONTROL_TAG_PREFIXES[0]),
    ));
    // Second real turn
    let user2_at = t0 + 20_000;
    let asst2_at = t0 + 21_000;
    lines.push(user_message_line(next_seq(), user2_at, "user", "ship it"));
    lines.push(append_assistant_line(
        next_seq(),
        asst2_at,
        "deepseek-flash",
        json!([{ "type": "text", "text": "Shipped." }]),
        None,
    ));

    fs::write(&path, frame(&lines)).unwrap();

    let sid = AgentSessionId::from("sess-hist");
    let messages = DeepSeekAdapter
        .read_transcript_messages(&path, Some(&sid))
        .expect("read compressed transcript");
    assert_eq!(
        messages,
        vec![
            TranscriptMessage {
                role: TranscriptRole::User,
                at: Some(Timestamp::from_millisecond(user1_at).unwrap()),
                text: "audit the parser".to_owned(),
            },
            TranscriptMessage {
                role: TranscriptRole::Assistant,
                at: Some(Timestamp::from_millisecond(asst1_at).unwrap()),
                text: "Found two issues.\nBoth are fixed.".to_owned(),
            },
            TranscriptMessage {
                role: TranscriptRole::User,
                at: Some(Timestamp::from_millisecond(user2_at).unwrap()),
                text: "ship it".to_owned(),
            },
            TranscriptMessage {
                role: TranscriptRole::Assistant,
                at: Some(Timestamp::from_millisecond(asst2_at).unwrap()),
                text: "Shipped.".to_owned(),
            },
        ]
    );

    // Mismatched session id yields no messages from another session's log.
    let other_sid = AgentSessionId::from("sess-other");
    assert!(
        DeepSeekAdapter
            .read_transcript_messages(&path, Some(&other_sid))
            .unwrap()
            .is_empty()
    );

    // Unreadable or corrupt files return Err rather than silent empty history.
    assert!(
        DeepSeekAdapter
            .read_transcript_messages(&dir.path().join("missing.zstd"), None)
            .is_err()
    );
    let corrupt = dir.path().join("corrupt.zstd");
    fs::write(&corrupt, b"not-zstd").unwrap();
    assert!(
        DeepSeekAdapter
            .read_transcript_messages(&corrupt, None)
            .is_err()
    );
}

#[test]
fn transcript_position_and_assistant_pages_stay_stable_across_appends_and_torn_tail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(ZSTD_LOG_FILENAME);
    let path_str = path.to_string_lossy().into_owned();
    let sid = AgentSessionId::from("sess-stream");
    let def = crate::agents::registry::find_definition("deepseek").expect("deepseek builtin");
    let t0 = 1_760_000_000_000_i64;

    let frame1 = frame(&[
        header_line("sess-stream", t0, "/work/repo"),
        user_message_line(0, t0 + 1_000, "user", "first"),
        append_assistant_line(
            1,
            t0 + 2_000,
            "deepseek-flash",
            json!([{ "type": "text", "text": "reply one" }]),
            None,
        ),
    ]);
    let frame2 = frame(&[
        user_message_line(2, t0 + 3_000, "user", "second"),
        append_assistant_line(
            3,
            t0 + 4_000,
            "deepseek-flash",
            json!([
                { "type": "reasoning", "text": "thinking" },
                { "type": "text", "text": "reply two" }
            ]),
            None,
        ),
        append_assistant_line(
            4,
            t0 + 5_000,
            "deepseek-flash",
            json!([{ "type": "text", "text": "reply three" }]),
            None,
        ),
    ]);
    let frame3 = frame(&[append_assistant_line(
        5,
        t0 + 6_000,
        "deepseek-flash",
        json!([{ "type": "text", "text": "reply four after torn write" }]),
        None,
    )]);
    assert!(frame3.len() > 8);

    // Frame 1 only.
    fs::write(&path, &frame1).unwrap();
    let pos1 = DeepSeekAdapter
        .transcript_position(&path, Some(&sid))
        .expect("position after frame 1");
    assert_eq!(pos1, TranscriptPosition::new(2));
    let empty_page = DeepSeekAdapter
        .read_assistant_transcript_page(&path, Some(&sid), pos1)
        .expect("empty page at head");
    assert_eq!(empty_page.next, pos1);
    assert!(empty_page.messages.is_empty());

    // Attach cursor at frame 1 so existing assistant text is skipped.
    let mut cursor = TranscriptCursor::new(false);
    let opens = super::log::test_file_opens();
    assert!(cursor.messages(Some(&path_str), Some(&sid), def).is_empty());
    let attach_opens = super::log::test_file_opens() - opens;
    assert!(cursor.messages(Some(&path_str), Some(&sid), def).is_empty());
    assert_eq!(
        [
            attach_opens,
            super::log::test_file_opens() - opens - attach_opens
        ],
        [1, 1],
        "an attach or an idle poll decodes the log once"
    );

    // Append frame 2: exact assistant replies after pos1 appear once.
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&frame1);
    bytes.extend_from_slice(&frame2);
    fs::write(&path, &bytes).unwrap();

    let page2 = DeepSeekAdapter
        .read_assistant_transcript_page(&path, Some(&sid), pos1)
        .expect("page after frame 2");
    assert_eq!(page2.messages, vec!["reply two", "reply three"]);
    assert_eq!(page2.next, TranscriptPosition::new(5));
    assert_eq!(
        cursor.messages(Some(&path_str), Some(&sid), def),
        vec!["reply two", "reply three"]
    );

    // Append a torn trailing frame 3: position stays at 5, zero messages emitted, no cursor reset.
    let mut torn = bytes.clone();
    torn.extend_from_slice(&frame3[..frame3.len() / 2]);
    fs::write(&path, &torn).unwrap();

    assert_eq!(
        DeepSeekAdapter.transcript_position(&path, Some(&sid)),
        Some(page2.next)
    );
    let torn_page = DeepSeekAdapter
        .read_assistant_transcript_page(&path, Some(&sid), page2.next)
        .expect("torn page holds position");
    assert_eq!(torn_page.next, page2.next);
    assert!(torn_page.messages.is_empty());
    assert!(cursor.messages(Some(&path_str), Some(&sid), def).is_empty());

    // Complete frame 3: reply four emits exactly once and advances position.
    bytes.extend_from_slice(&frame3);
    fs::write(&path, &bytes).unwrap();

    let page3 = DeepSeekAdapter
        .read_assistant_transcript_page(&path, Some(&sid), page2.next)
        .expect("completed frame 3 page");
    assert_eq!(page3.messages, vec!["reply four after torn write"]);
    assert_eq!(page3.next, TranscriptPosition::new(6));
    assert_eq!(
        cursor.messages(Some(&path_str), Some(&sid), def),
        vec!["reply four after torn write"]
    );
    assert!(cursor.messages(Some(&path_str), Some(&sid), def).is_empty());

    // Corrupt/non-v4 files abstain.
    let corrupt = dir.path().join("bad.zstd");
    fs::write(&corrupt, b"corrupt").unwrap();
    assert_eq!(DeepSeekAdapter.transcript_position(&corrupt, None), None);
    assert_eq!(
        DeepSeekAdapter.read_assistant_transcript_page(&corrupt, None, TranscriptPosition::START),
        None
    );
}

#[test]
fn local_context_refresh_maps_model_display_effort_usage_window_and_fills_card_gauge() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let session_dir = dsh_home.join("sessions/--work-repo--/sess-ctx");
    fs::create_dir_all(&session_dir).unwrap();
    let log_path = session_dir.join(ZSTD_LOG_FILENAME);
    let pricing_path = dir.path().join("pricing.sqlite");
    let login_env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let t0 = 1_760_000_000_000_i64;

    let mut bytes = frame(&[
        header_line("sess-ctx", t0, "/work/repo"),
        request_header_line(0, t0 + 1_000, "deepseek-flash", Some("high")),
        request_context_line(1, t0 + 1_100, "deepseek-flash", Some(1_048_576)),
        append_assistant_line(
            2,
            t0 + 2_000,
            "deepseek-flash",
            json!([{ "type": "text", "text": "done" }]),
            Some(json!({
                "inputTokens": 120_000,
                "outputTokens": 8_000,
                "cacheReadTokens": 200_000,
                "cacheWriteTokens": 100_000
            })),
        ),
    ]);
    fs::write(&log_path, &bytes).unwrap();

    let first_at = Timestamp::from_millisecond(t0 + 5_000).unwrap();
    let refresh = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&login_env, "sess-ctx", None, None, &pricing_path),
        )
        .expect("context refresh succeeds");
    let mut record = AgentContextRecord::new(
        "deepseek",
        "sess-ctx",
        AgentContext::new("deepseek", first_at),
    );
    record.apply_local_refresh(&DEEPSEEK_SPEC, refresh, first_at);

    assert_eq!(record.context.model_id.as_deref(), Some("deepseek-flash"));
    assert_eq!(
        record.context.model_display_name.as_deref(),
        Some("DeepSeek Flash")
    );
    assert_eq!(record.context.effort.as_deref(), Some("high"));
    let tokens = record.context.tokens.as_ref().expect("tokens populated");
    assert_eq!(tokens.context_window_size, Some(1_048_576));
    assert_eq!(
        tokens.reading().and_then(|r| r.occupancy_tokens()),
        Some(420_000)
    );
    let current = tokens.reading_call().expect("current usage");
    assert_eq!(current.raw_fresh_input(), Some(120_000));
    assert_eq!(current.raw_output(), Some(8_000));
    assert_eq!(current.raw_cache_read(), Some(200_000));
    assert_eq!(current.raw_cache_write(), Some(100_000));

    let card = card_from_context(record.context.clone(), None);
    assert_eq!(
        card.context_fill().and_then(ContextFill::display_percent),
        Some(40)
    );

    // Unchanged stat gate returns None and leaves observed_at untouched once a fold exists.
    let mut second_ctx = refresh_ctx(
        &login_env,
        "sess-ctx",
        record.transcript_path.as_deref(),
        record.transcript_stat.as_ref(),
        &pricing_path,
    );
    second_ctx.prior_spend_fold = record.spend_fold.as_ref();
    let second = DeepSeekAdapter.local_context_refresh(RefreshTrigger::Tick, &second_ctx);
    assert!(second.is_none());
    assert_eq!(record.context.observed_at, first_at);

    // Model switch via model/selection updates model id, display name, and effort.
    bytes.extend_from_slice(&frame(&[event_line(
        "model/selection",
        3,
        t0 + 6_000,
        json!({
            "provider": "deepseek-official",
            "model": "deepseek-v4-pro",
            "reasoningEffort": "max"
        }),
    )]));
    fs::write(&log_path, &bytes).unwrap();
    let third_at = Timestamp::from_millisecond(t0 + 10_000).unwrap();
    let switched = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(
                &login_env,
                "sess-ctx",
                record.transcript_path.as_deref(),
                record.transcript_stat.as_ref(),
                &pricing_path,
            ),
        )
        .expect("refresh after model switch");
    record.apply_local_refresh(&DEEPSEEK_SPEC, switched, third_at);
    assert_eq!(record.context.model_id.as_deref(), Some("deepseek-v4-pro"));
    assert_eq!(
        record.context.model_display_name.as_deref(),
        Some("DeepSeek V4 Pro")
    );
    assert_eq!(record.context.effort.as_deref(), Some("max"));
}

#[test]
fn local_context_refresh_clears_occupancy_after_compaction_and_recovers_on_next_step() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let session_dir = dsh_home.join("sessions/--work-repo--/sess-compact");
    fs::create_dir_all(&session_dir).unwrap();
    let log_path = session_dir.join(ZSTD_LOG_FILENAME);
    let pricing_path = dir.path().join("pricing.sqlite");
    let login_env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let t0 = 1_760_000_000_000_i64;

    let mut bytes = frame(&[
        header_line("sess-compact", t0, "/work/repo"),
        request_header_line(0, t0 + 1_000, "deepseek-flash", Some("high")),
        request_context_line(1, t0 + 1_100, "deepseek-flash", Some(1_048_576)),
        append_assistant_line(
            2,
            t0 + 2_000,
            "deepseek-flash",
            json!([{ "type": "text", "text": "before compact" }]),
            Some(json!({
                "inputTokens": 200_000,
                "outputTokens": 5_000,
                "cacheReadTokens": 220_000
            })),
        ),
    ]);
    fs::write(&log_path, &bytes).unwrap();

    let mut record = AgentContextRecord::new(
        "deepseek",
        "sess-compact",
        AgentContext::new("deepseek", Timestamp::from_millisecond(t0 + 3_000).unwrap()),
    );
    let r1 = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&login_env, "sess-compact", None, None, &pricing_path),
        )
        .expect("pre-compaction refresh");
    record.apply_local_refresh(
        &DEEPSEEK_SPEC,
        r1,
        Timestamp::from_millisecond(t0 + 3_000).unwrap(),
    );
    let log1 = read_session_log(&log_path).unwrap();
    let card1 = card_from_context(record.context.clone(), fold_log(&log1).state.usage);
    assert_eq!(
        card1.context_fill().and_then(ContextFill::display_percent),
        Some(40)
    );

    // Failed compaction (start + end with error, no summary/checkpoint) preserves prior fill.
    bytes.extend_from_slice(&frame(&[
        event_line(
            "compaction/start",
            3,
            t0 + 4_000,
            json!({ "compactionId": "cmp-fail", "turn": null }),
        ),
        event_line(
            "compaction/end",
            4,
            t0 + 4_500,
            json!({ "compactionId": "cmp-fail", "turn": null, "error": "cancelled" }),
        ),
    ]));
    fs::write(&log_path, &bytes).unwrap();
    let r_fail = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(
                &login_env,
                "sess-compact",
                record.transcript_path.as_deref(),
                record.transcript_stat.as_ref(),
                &pricing_path,
            ),
        )
        .expect("refresh after failed compaction");
    record.apply_local_refresh(
        &DEEPSEEK_SPEC,
        r_fail,
        Timestamp::from_millisecond(t0 + 5_000).unwrap(),
    );
    let log_fail = read_session_log(&log_path).unwrap();
    assert_eq!(
        card_from_context(record.context.clone(), fold_log(&log_fail).state.usage)
            .context_fill()
            .and_then(ContextFill::display_percent),
        Some(40)
    );

    // Committed compaction invalidates pre-compaction fill and ignores compaction/summary.usage.
    bytes.extend_from_slice(&frame(&[
        event_line(
            "compaction/start",
            5,
            t0 + 6_000,
            json!({ "compactionId": "cmp-ok", "turn": null }),
        ),
        event_line(
            "compaction/summary",
            6,
            t0 + 6_500,
            json!({
                "compactionId": "cmp-ok",
                "summary": [{ "type": "text", "text": "summary" }],
                "shadowedRange": { "start": 0, "end": 2 },
                "shadowedSeqs": [2],
                "shadowedTokenCount": 400_000,
                "provider": "deepseek-official",
                "model": "deepseek-flash",
                "usage": {
                    "inputTokens": 900_000,
                    "outputTokens": 4_000,
                    "cacheReadTokens": 0
                }
            }),
        ),
        surface_event_line(
            "user/message",
            7,
            t0 + 6_600,
            json!({ "op": "replace", "startSeq": 2, "endSeq": 2 }),
            json!({
                "id": "u-cmp",
                "role": "user",
                "content": [{ "type": "text", "text": "<compacted-summary>summary</compacted-summary>" }],
                "source": { "kind": "compact-checkpoint", "compactionId": "cmp-ok" }
            }),
        ),
        event_line(
            "compaction/end",
            8,
            t0 + 6_700,
            json!({ "compactionId": "cmp-ok", "turn": null }),
        ),
    ]));
    fs::write(&log_path, &bytes).unwrap();
    let r_cmp = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(
                &login_env,
                "sess-compact",
                record.transcript_path.as_deref(),
                record.transcript_stat.as_ref(),
                &pricing_path,
            ),
        )
        .expect("refresh after committed compaction");
    record.apply_local_refresh(
        &DEEPSEEK_SPEC,
        r_cmp,
        Timestamp::from_millisecond(t0 + 7_000).unwrap(),
    );
    let log_cmp = read_session_log(&log_path).unwrap();
    let folded_cmp = fold_log(&log_cmp);
    let usage_cmp = folded_cmp
        .state
        .usage
        .as_ref()
        .expect("compacted local fold publishes explicit clear");
    assert!(usage_cmp.is_reading_cleared());
    assert_eq!(usage_cmp.reading(), None);
    let tokens_cmp = record
        .context
        .tokens
        .as_ref()
        .expect("window survives compaction");
    assert_eq!(tokens_cmp.context_window_size, Some(1_048_576));
    assert_eq!(tokens_cmp.reading(), None);
    assert_eq!(record.context.model_id.as_deref(), Some("deepseek-flash"));
    assert_eq!(record.context.effort.as_deref(), Some("high"));
    assert_eq!(
        card_from_context(record.context.clone(), folded_cmp.state.usage)
            .context_fill()
            .and_then(ContextFill::display_percent),
        None
    );

    // Next post-compaction assistant/message usage restores the live gauge.
    bytes.extend_from_slice(&frame(&[append_assistant_line(
        9,
        t0 + 10_000,
        "deepseek-flash",
        json!([{ "type": "text", "text": "after compact" }]),
        Some(json!({
            "inputTokens": 52_429,
            "outputTokens": 1_200,
            "cacheReadTokens": 52_429
        })),
    )]));
    fs::write(&log_path, &bytes).unwrap();
    let r_next = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(
                &login_env,
                "sess-compact",
                record.transcript_path.as_deref(),
                record.transcript_stat.as_ref(),
                &pricing_path,
            ),
        )
        .expect("refresh after post-compaction reply");
    record.apply_local_refresh(
        &DEEPSEEK_SPEC,
        r_next,
        Timestamp::from_millisecond(t0 + 11_000).unwrap(),
    );
    let log_next = read_session_log(&log_path).unwrap();
    let folded_next = fold_log(&log_next);
    assert_eq!(
        folded_next
            .state
            .usage
            .as_ref()
            .and_then(|usage| usage.reading())
            .and_then(|reading| reading.occupancy_tokens()),
        Some(104_858)
    );
    assert_eq!(
        card_from_context(record.context.clone(), folded_next.state.usage)
            .context_fill()
            .and_then(ContextFill::display_percent),
        Some(10)
    );
}

#[test]
fn local_context_refresh_distinguishes_fresh_zero_torn_tail_and_unreadable_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let pricing_path = dir.path().join("pricing.sqlite");
    let login_env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let t0 = 1_760_000_000_000_i64;

    // 1. Fresh complete session with window and no assistant usage yet -> 0%, preserving any
    //    established fill.
    let fresh_dir = dsh_home.join("sessions/--work-repo--/sess-fresh");
    fs::create_dir_all(&fresh_dir).unwrap();
    let fresh_path = fresh_dir.join(ZSTD_LOG_FILENAME);
    let fresh_frame = frame(&[
        header_line("sess-fresh", t0, "/work/repo"),
        request_header_line(0, t0 + 1_000, "deepseek-flash", Some("low")),
        request_context_line(1, t0 + 1_100, "deepseek-flash", Some(1_048_576)),
    ]);
    fs::write(&fresh_path, &fresh_frame).unwrap();

    let fresh_refresh = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&login_env, "sess-fresh", None, None, &pricing_path),
        )
        .expect("fresh session refreshes");
    let mut fresh_record = AgentContextRecord::new(
        "deepseek",
        "sess-fresh",
        AgentContext::new("deepseek", Timestamp::from_millisecond(t0 + 2_000).unwrap()),
    );
    fresh_record.apply_local_refresh(
        &DEEPSEEK_SPEC,
        fresh_refresh.clone(),
        Timestamp::from_millisecond(t0 + 2_000).unwrap(),
    );
    assert_eq!(
        fresh_record
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.context_window_size),
        Some(1_048_576)
    );
    assert_eq!(
        fresh_record
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.reading())
            .and_then(|reading| reading.occupancy_tokens()),
        None
    );
    assert_eq!(
        card_from_context(fresh_record.context.clone(), None)
            .context_fill()
            .and_then(ContextFill::display_percent),
        None
    );

    // Applying the fresh-zero patch onto an established 40% record preserves 40%.
    let mut established = AgentContextRecord::new(
        "deepseek",
        "sess-fresh",
        AgentContext::new("deepseek", Timestamp::from_millisecond(t0 + 1_500).unwrap()),
    );
    established.context.tokens = Some(
        crate::agents::AgentTokenUsage::from_reading(
            crate::agents::context::reading::ContextReading::from_call(
                crate::agents::context::reading::CallSplit::new(Some(420_000), None, None, None)
                    .unwrap(),
                Timestamp::from_millisecond(t0 + 1_500).unwrap(),
            ),
        )
        .with_context_window(Some(1_048_576)),
    );
    established.apply_local_refresh(
        &DEEPSEEK_SPEC,
        fresh_refresh,
        Timestamp::from_millisecond(t0 + 2_000).unwrap(),
    );
    assert_eq!(
        card_from_context(established.context.clone(), None)
            .context_fill()
            .and_then(ContextFill::display_percent),
        Some(40)
    );

    // 2. Torn trailing zstd frame with no usage seen yet -> unknown (None), NOT fresh zero.
    let tail_frame = frame(&[append_assistant_line(
        2,
        t0 + 2_500,
        "deepseek-flash",
        json!([{ "type": "text", "text": "in flight" }]),
        Some(json!({ "inputTokens": 300_000, "outputTokens": 500 })),
    )]);
    let mut torn = fresh_frame.clone();
    torn.extend_from_slice(&tail_frame[..tail_frame.len() / 2]);
    let torn_dir = dsh_home.join("sessions/--work-repo--/sess-torn-ctx");
    fs::create_dir_all(&torn_dir).unwrap();
    let torn_path = torn_dir.join(ZSTD_LOG_FILENAME);
    let torn_hdr = frame(&[
        header_line("sess-torn-ctx", t0, "/work/repo"),
        request_context_line(0, t0 + 1_100, "deepseek-flash", Some(1_048_576)),
    ]);
    let mut torn_bytes = torn_hdr;
    torn_bytes.extend_from_slice(&tail_frame[..tail_frame.len() / 2]);
    fs::write(&torn_path, &torn_bytes).unwrap();

    let torn_refresh = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&login_env, "sess-torn-ctx", None, None, &pricing_path),
        )
        .expect("torn session still reports window without fresh-zero");
    let mut torn_record = AgentContextRecord::new(
        "deepseek",
        "sess-torn-ctx",
        AgentContext::new("deepseek", Timestamp::from_millisecond(t0 + 3_000).unwrap()),
    );
    torn_record.apply_local_refresh(
        &DEEPSEEK_SPEC,
        torn_refresh,
        Timestamp::from_millisecond(t0 + 3_000).unwrap(),
    );
    assert_eq!(
        torn_record
            .context
            .tokens
            .as_ref()
            .and_then(|t| t.context_window_size),
        Some(1_048_576)
    );
    assert_eq!(
        torn_record
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.reading())
            .and_then(|reading| reading.occupancy_tokens()),
        None
    );
    assert_eq!(
        card_from_context(torn_record.context.clone(), None)
            .context_fill()
            .and_then(ContextFill::display_percent),
        None
    );

    // 3. Corrupt / missing file -> returns None (unknown).
    let corrupt_dir = dsh_home.join("sessions/--work-repo--/sess-corrupt-ctx");
    fs::create_dir_all(&corrupt_dir).unwrap();
    fs::write(corrupt_dir.join(ZSTD_LOG_FILENAME), b"not-zstd").unwrap();
    assert!(
        DeepSeekAdapter
            .local_context_refresh(
                RefreshTrigger::Tick,
                &refresh_ctx(&login_env, "sess-corrupt-ctx", None, None, &pricing_path),
            )
            .is_none()
    );
    assert!(
        DeepSeekAdapter
            .local_context_refresh(
                RefreshTrigger::Tick,
                &refresh_ctx(&login_env, "sess-nonexistent", None, None, &pricing_path),
            )
            .is_none()
    );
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
                "parentSession": "sess-match",
                "origin": "subagent"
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

#[test]
fn local_context_refresh_stat_gates_before_opening_unchanged_log_and_falls_back_on_wrong_session() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let pricing_path = dir.path().join("pricing.sqlite");
    let login_env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let t0 = 1_760_000_000_000_i64;

    let session_dir = dsh_home.join("sessions/--work-repo--/sess-gate");
    fs::create_dir_all(&session_dir).unwrap();
    let log_path = session_dir.join(ZSTD_LOG_FILENAME);
    let mut bytes = frame(&[
        header_line("sess-gate", t0, "/work/repo"),
        request_header_line(0, t0 + 1_000, "deepseek-flash", Some("medium")),
        request_context_line(1, t0 + 1_100, "deepseek-flash", Some(1_048_576)),
    ]);
    fs::write(&log_path, &bytes).unwrap();

    let other_dir = dsh_home.join("sessions/--work-repo--/sess-other");
    fs::create_dir_all(&other_dir).unwrap();
    let other_path = other_dir.join(ZSTD_LOG_FILENAME);
    fs::write(
        &other_path,
        frame(&[
            header_line("sess-other", t0, "/work/repo"),
            request_header_line(0, t0 + 1_000, "deepseek-v4-pro", Some("max")),
        ]),
    )
    .unwrap();

    let first = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&login_env, "sess-gate", None, None, &pricing_path),
        )
        .expect("initial refresh");
    let path_str = first.transcript_path.as_deref().expect("transcript path");
    let stat = first.transcript_stat.as_ref().expect("transcript stat");
    let fold = first.spend_fold.as_set().expect("initial spend fold");

    // Unchanged tick with prior path + stat + fold must stat-gate without opening the file.
    let opens_before_unchanged = super::log::test_file_opens();
    let mut unchanged_ctx = refresh_ctx(
        &login_env,
        "sess-gate",
        Some(path_str),
        Some(stat),
        &pricing_path,
    );
    unchanged_ctx.prior_spend_fold = Some(fold);
    assert!(
        DeepSeekAdapter
            .local_context_refresh(RefreshTrigger::Tick, &unchanged_ctx)
            .is_none()
    );
    assert_eq!(
        super::log::test_file_opens() - opens_before_unchanged,
        0,
        "unchanged prior_transcript_path must cost zero file opens"
    );

    // Unchanged tick with current_transcript_path also costs zero opens.
    let opens_before_current = super::log::test_file_opens();
    let mut current_ctx = refresh_ctx(
        &login_env,
        "sess-gate",
        Some(path_str),
        Some(stat),
        &pricing_path,
    );
    current_ctx.current_transcript_path = Some(path_str);
    current_ctx.prior_spend_fold = Some(fold);
    assert!(
        DeepSeekAdapter
            .local_context_refresh(RefreshTrigger::Tick, &current_ctx)
            .is_none()
    );
    assert_eq!(
        super::log::test_file_opens() - opens_before_current,
        0,
        "unchanged current_transcript_path must cost zero file opens"
    );

    // Appended log triggers exactly one full open (not a header open plus a full open).
    bytes.extend_from_slice(&frame(&[append_assistant_line(
        2,
        t0 + 2_000,
        "deepseek-flash",
        json!([{ "type": "text", "text": "ok" }]),
        Some(json!({ "inputTokens": 1000, "outputTokens": 100 })),
    )]));
    fs::write(&log_path, &bytes).unwrap();
    let opens_before_changed = super::log::test_file_opens();
    let refreshed = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(
                &login_env,
                "sess-gate",
                Some(path_str),
                Some(stat),
                &pricing_path,
            ),
        )
        .expect("changed log refreshes");
    assert_eq!(
        super::log::test_file_opens() - opens_before_changed,
        1,
        "changed prior_transcript_path should read the log once"
    );
    assert_eq!(refreshed.transcript_path.as_deref(), Some(path_str));

    // A wrong-session prior path falls back to locating the real session log instead of
    // returning the other session's context.
    let other_str = other_path.to_string_lossy().into_owned();
    let fallback = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(
                &login_env,
                "sess-gate",
                Some(&other_str),
                None,
                &pricing_path,
            ),
        )
        .expect("falls back to real session log");
    assert_eq!(fallback.transcript_path.as_deref(), Some(path_str));

    // Wrong-session path with no matching session in DSH_HOME returns None.
    assert!(
        DeepSeekAdapter
            .local_context_refresh(
                RefreshTrigger::Tick,
                &refresh_ctx(
                    &login_env,
                    "sess-unknown",
                    Some(&other_str),
                    None,
                    &pricing_path,
                ),
            )
            .is_none()
    );
}

#[test]
fn locate_session_resolves_root_sessions_and_rejects_children_and_missing() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let bucket = dsh_home.join("sessions/--work-repo--");
    let login_env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let t0 = 1_760_000_000_000_i64;

    let root_dir = bucket.join("sess-adopt");
    fs::create_dir_all(&root_dir).unwrap();
    let root_path = root_dir.join(ZSTD_LOG_FILENAME);
    fs::write(
        &root_path,
        frame(&[
            header_line("sess-adopt", t0, "/work/repo"),
            event_line("turn/start", 0, t0 + 1_000, json!({ "turn": 1 })),
            user_message_line(1, t0 + 1_100, "user", "adopt me"),
            event_line(
                "turn/end",
                2,
                t0 + 2_000,
                json!({ "turn": 1, "reason": { "kind": "completed" } }),
            ),
        ]),
    )
    .unwrap();

    let fork_dir = bucket.join("sess-fork");
    fs::create_dir_all(&fork_dir).unwrap();
    let fork_path = fork_dir.join(ZSTD_LOG_FILENAME);
    fs::write(
        &fork_path,
        frame(&[json!({
            "type": "session",
            "version": 4,
            "id": "sess-fork",
            "createdAt": t0 + 500,
            "cwd": "/work/repo",
            "isSeeded": true,
            "delegationDepth": 0,
            "parentSession": "sess-adopt"
        })]),
    )
    .unwrap();

    let child_origin_dir = bucket.join("sess-child-origin");
    fs::create_dir_all(&child_origin_dir).unwrap();
    fs::write(
        child_origin_dir.join(ZSTD_LOG_FILENAME),
        frame(&[json!({
            "type": "session",
            "version": 4,
            "id": "sess-child-origin",
            "createdAt": t0 + 600,
            "cwd": "/work/repo",
            "parentSession": "sess-adopt",
            "origin": "subagent"
        })]),
    )
    .unwrap();

    let crate::agents::session::LocalSessionLookup::Found(obs) =
        DeepSeekAdapter.locate_session(&AgentSessionId::from("sess-adopt"), &login_env)
    else {
        panic!("expected LocalSessionLookup::Found for root session");
    };
    assert_eq!(obs.kind.as_str(), "deepseek");
    assert_eq!(obs.session_id.as_str(), "sess-adopt");
    assert_eq!(obs.workspace, PathBuf::from("/work/repo"));
    assert_eq!(obs.transcript_path, root_path);
    let LocalSessionProjection::Lifecycle(state) = obs.projection else {
        panic!("expected Lifecycle projection");
    };
    assert_eq!(state.status, AgentStatus::Success);
    assert_eq!(state.latest_prompt.as_deref(), Some("adopt me"));

    // A `/fork` or rewind carries `parentSession` without `origin: "subagent"` and must locate.
    let crate::agents::session::LocalSessionLookup::Found(fork_obs) =
        DeepSeekAdapter.locate_session(&AgentSessionId::from("sess-fork"), &login_env)
    else {
        panic!("expected LocalSessionLookup::Found for root fork session");
    };
    assert_eq!(fork_obs.session_id.as_str(), "sess-fork");
    assert_eq!(fork_obs.transcript_path, fork_path);

    for rejected in ["sess-child-origin", "sess-absent"] {
        assert!(
            matches!(
                DeepSeekAdapter.locate_session(&AgentSessionId::from(rejected), &login_env),
                crate::agents::session::LocalSessionLookup::NotFound
            ),
            "{rejected}"
        );
    }
    assert!(matches!(
        DeepSeekAdapter.locate_session(&AgentSessionId::from("sess-adopt"), &BTreeMap::new()),
        crate::agents::session::LocalSessionLookup::NotFound
    ));
}

fn live_deepseek_pane(pane_id: &str, cwd: &str, started_ms: i64) -> crate::pane::PaneRef {
    let mut pane = crate::pane::PaneRef::from_id(crate::ids::PaneId::from_parts(
        crate::ids::MuxName::Tmux,
        pane_id,
    ));
    pane.title = Some("dsh-tui".to_owned());
    pane.command = Some("dsh-tui".to_owned());
    pane.spawn_command = Some("dsh-tui".to_owned());
    pane.pane_process_start = Some(Timestamp::from_millisecond(started_ms).unwrap());
    pane.cwd = Some(cwd.to_owned());
    pane
}

#[test]
fn discovery_keeps_pane_on_source_for_detached_fork_until_own_turn_or_resume() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let bucket = dsh_home.join("sessions/--work-repo--");
    let login_env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let t0 = 1_760_000_000_000_i64;
    let source_id = "11111111-1111-4111-8111-111111111111";
    let fork_id = "22222222-2222-4222-8222-222222222222";
    let resumed_fork_id = "55555555-5555-4555-8555-555555555555";
    let nested_fork_id = "66666666-6666-4666-8666-666666666666";
    let non_uuid_fork_id = "session-77777777-7777-4777-8777-777777777777";

    let src_dir = bucket.join(source_id);
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(
        src_dir.join(ZSTD_LOG_FILENAME),
        frame(&[
            header_line(source_id, t0 + 1_000, "/work/repo"),
            event_line("turn/start", 0, t0 + 2_000, json!({ "turn": 1 })),
            user_message_line(1, t0 + 2_100, "user", "original work"),
            event_line(
                "turn/end",
                2,
                t0 + 3_000,
                json!({ "turn": 1, "reason": { "kind": "completed" } }),
            ),
            event_line("session/end-seed", 3, t0 + 5_000, json!({})),
        ]),
    )
    .unwrap();

    // Detached `/fork` shaped like dsh-tui 0.20.2's real output: copied records
    // including the source's own plain `session/end-seed`, then `{ inherited: true }`,
    // then `session/title`, with a newer `createdAt` while the TUI stays on `source_id`.
    let fork_dir = bucket.join(fork_id);
    fs::create_dir_all(&fork_dir).unwrap();
    let fork_log_path = fork_dir.join(ZSTD_LOG_FILENAME);
    let mut fork_bytes = frame(&[
        json!({
            "type": "session",
            "version": 4,
            "id": fork_id,
            "createdAt": t0 + 10_000,
            "cwd": "/work/repo",
            "isSeeded": true,
            "delegationDepth": 0,
            "parentSession": source_id
        }),
        event_line("turn/start", 0, t0 + 2_000, json!({ "turn": 1 })),
        user_message_line(1, t0 + 2_100, "user", "original work"),
        event_line(
            "turn/end",
            2,
            t0 + 3_000,
            json!({ "turn": 1, "reason": { "kind": "completed" } }),
        ),
        event_line("session/end-seed", 3, t0 + 5_000, json!({})),
        event_line(
            "session/end-seed",
            4,
            t0 + 10_005,
            json!({ "inherited": true }),
        ),
        event_line(
            "session/title",
            5,
            t0 + 10_074,
            json!({ "title": "Fork: original work", "source": { "kind": "fallback" } }),
        ),
    ]);
    fs::write(&fork_log_path, &fork_bytes).unwrap();

    let pane = live_deepseek_pane("%1", "/work/repo", t0);
    let mut harness = DiscoveryCacheHarness::new();
    let t_scan = Instant::now();
    let observations = harness.refresh(&dsh_home, &[Path::new("/work/repo")], t_scan);
    let fork_obs = observations
        .iter()
        .find(|obs| obs.session_id.as_str() == fork_id)
        .expect("detached fork is still discovered");
    assert_eq!(fork_obs.fresh_binding_at, None);

    // Fresh pane stays bound to the source session, not the detached fork.
    let snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        crate::ids::WorkspaceId::from_project_root(Path::new("/work/repo")),
        Vec::new(),
        Timestamp::from_millisecond(t0 + 12_000).unwrap(),
    )
    .with_local_sessions(std::slice::from_ref(&pane), observations.clone());
    assert_eq!(snapshot.agents.len(), 1);
    assert_eq!(snapshot.agents[0].agent_id.as_str(), source_id);

    // `locate_session` and an explicit `--resume <fork_id>` pane still find and bind the fork.
    let crate::agents::session::LocalSessionLookup::Found(located) =
        DeepSeekAdapter.locate_session(&AgentSessionId::from(fork_id), &login_env)
    else {
        panic!("expected locate_session to find detached fork by id");
    };
    assert_eq!(located.session_id.as_str(), fork_id);
    assert_eq!(located.fresh_binding_at, None);

    let mut explicit_resume_pane = live_deepseek_pane("%2", "/work/repo", t0 + 11_000);
    explicit_resume_pane.command = Some(format!("dsh-tui --resume {fork_id}"));
    explicit_resume_pane.spawn_command = explicit_resume_pane.command.clone();
    explicit_resume_pane.resumed_session_id = Some(AgentSessionId::from(fork_id));
    let resumed_snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        crate::ids::WorkspaceId::from_project_root(Path::new("/work/repo")),
        Vec::new(),
        Timestamp::from_millisecond(t0 + 12_000).unwrap(),
    )
    .with_local_sessions(&[explicit_resume_pane], observations);
    assert_eq!(resumed_snapshot.agents.len(), 1);
    assert_eq!(resumed_snapshot.agents[0].agent_id.as_str(), fork_id);

    // Once the fork starts its own first turn (e.g. a rewound session receiving a prompt),
    // `fresh_binding_at` becomes that `turn/start` timestamp and the fresh pane rebinds to it.
    fork_bytes.extend_from_slice(&frame(&[
        event_line("turn/start", 6, t0 + 15_000, json!({ "turn": 2 })),
        user_message_line(7, t0 + 15_100, "user", "continue on fork"),
        event_line(
            "turn/end",
            8,
            t0 + 16_000,
            json!({ "turn": 2, "reason": { "kind": "completed" } }),
        ),
    ]));
    fs::write(&fork_log_path, &fork_bytes).unwrap();

    let observations = harness.refresh(
        &dsh_home,
        &[Path::new("/work/repo")],
        t_scan + Duration::from_secs(2),
    );
    let fork_obs = observations
        .iter()
        .find(|obs| obs.session_id.as_str() == fork_id)
        .expect("active fork discovered");
    assert_eq!(
        fork_obs.fresh_binding_at,
        Some(Timestamp::from_millisecond(t0 + 15_000).unwrap())
    );
    let rebound_snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        crate::ids::WorkspaceId::from_project_root(Path::new("/work/repo")),
        Vec::new(),
        Timestamp::from_millisecond(t0 + 17_000).unwrap(),
    )
    .with_local_sessions(&[pane], observations);
    assert_eq!(rebound_snapshot.agents.len(), 1);
    assert_eq!(rebound_snapshot.agents[0].agent_id.as_str(), fork_id);

    // A second own turn does not advance `fresh_binding_at` past the first own `turn/start`.
    fork_bytes.extend_from_slice(&frame(&[
        event_line("turn/start", 9, t0 + 25_000, json!({ "turn": 3 })),
        user_message_line(10, t0 + 25_100, "user", "second turn on fork"),
    ]));
    fs::write(&fork_log_path, &fork_bytes).unwrap();
    let observations = harness.refresh(
        &dsh_home,
        &[Path::new("/work/repo")],
        t_scan + Duration::from_secs(4),
    );
    let fork_obs = observations
        .iter()
        .find(|obs| obs.session_id.as_str() == fork_id)
        .expect("second-turn fork discovered");
    assert_eq!(
        fork_obs.fresh_binding_at,
        Some(Timestamp::from_millisecond(t0 + 15_000).unwrap())
    );

    // A detached fork resumed later (plain `session/end-seed` after `{ inherited: true }` and
    // `session/title`) binds on the restore timestamp with `last_activity` lifted to match.
    let resumed_fork_dir = bucket.join(resumed_fork_id);
    fs::create_dir_all(&resumed_fork_dir).unwrap();
    fs::write(
        resumed_fork_dir.join(ZSTD_LOG_FILENAME),
        frame(&[
            json!({
                "type": "session",
                "version": 4,
                "id": resumed_fork_id,
                "createdAt": t0 + 10_000,
                "cwd": "/work/repo",
                "isSeeded": true,
                "delegationDepth": 0,
                "parentSession": source_id
            }),
            event_line("session/end-seed", 0, t0 + 5_000, json!({})),
            event_line(
                "session/end-seed",
                1,
                t0 + 10_005,
                json!({ "inherited": true }),
            ),
            event_line(
                "session/title",
                2,
                t0 + 10_074,
                json!({ "title": "Fork: resumed", "source": { "kind": "fallback" } }),
            ),
            event_line("session/end-seed", 3, t0 + 30_000, json!({})),
        ]),
    )
    .unwrap();

    // A fork of an active fork clears the ancestor's own turn/resume evidence too.
    let nested_fork_dir = bucket.join(nested_fork_id);
    fs::create_dir_all(&nested_fork_dir).unwrap();
    fs::write(
        nested_fork_dir.join(ZSTD_LOG_FILENAME),
        frame(&[
            json!({
                "type": "session",
                "version": 4,
                "id": nested_fork_id,
                "createdAt": t0 + 35_000,
                "cwd": "/work/repo",
                "isSeeded": true,
                "delegationDepth": 0,
                "parentSession": fork_id
            }),
            event_line(
                "session/end-seed",
                0,
                t0 + 10_005,
                json!({ "inherited": true }),
            ),
            event_line("turn/start", 1, t0 + 15_000, json!({ "turn": 2 })),
            event_line("session/end-seed", 2, t0 + 20_000, json!({})),
            event_line(
                "session/end-seed",
                3,
                t0 + 35_005,
                json!({ "inherited": true }),
            ),
        ]),
    )
    .unwrap();

    // A non-UUID seeded session still gets `fresh_binding_at: None` even after its own turn.
    let non_uuid_dir = bucket.join(non_uuid_fork_id);
    fs::create_dir_all(&non_uuid_dir).unwrap();
    fs::write(
        non_uuid_dir.join(ZSTD_LOG_FILENAME),
        frame(&[
            json!({
                "type": "session",
                "version": 4,
                "id": non_uuid_fork_id,
                "createdAt": t0 + 10_000,
                "cwd": "/work/repo",
                "isSeeded": true,
                "delegationDepth": 0,
                "parentSession": source_id
            }),
            event_line(
                "session/end-seed",
                0,
                t0 + 10_005,
                json!({ "inherited": true }),
            ),
            event_line("turn/start", 1, t0 + 40_000, json!({ "turn": 2 })),
        ]),
    )
    .unwrap();

    let observations = harness.refresh(
        &dsh_home,
        &[Path::new("/work/repo")],
        t_scan + Duration::from_secs(6),
    );
    let resumed_fork_obs = observations
        .iter()
        .find(|obs| obs.session_id.as_str() == resumed_fork_id)
        .expect("resumed fork discovered");
    assert_eq!(
        resumed_fork_obs.fresh_binding_at,
        Some(Timestamp::from_millisecond(t0 + 30_000).unwrap())
    );
    assert_eq!(
        resumed_fork_obs.last_activity,
        Timestamp::from_millisecond(t0 + 30_000).unwrap()
    );
    let nested_fork_obs = observations
        .iter()
        .find(|obs| obs.session_id.as_str() == nested_fork_id)
        .expect("nested fork discovered");
    assert_eq!(nested_fork_obs.fresh_binding_at, None);
    let non_uuid_obs = observations
        .iter()
        .find(|obs| obs.session_id.as_str() == non_uuid_fork_id)
        .expect("non-uuid seeded session discovered");
    assert_eq!(non_uuid_obs.fresh_binding_at, None);

    let later_pane = live_deepseek_pane("%3", "/work/repo", t0 + 29_000);
    let resumed_fork_snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        crate::ids::WorkspaceId::from_project_root(Path::new("/work/repo")),
        Vec::new(),
        Timestamp::from_millisecond(t0 + 45_000).unwrap(),
    )
    .with_local_sessions(&[later_pane], observations);
    assert_eq!(resumed_fork_snapshot.agents.len(), 1);
    assert_eq!(
        resumed_fork_snapshot.agents[0].agent_id.as_str(),
        resumed_fork_id
    );
}

#[test]
fn resumed_session_with_plain_end_seed_binds_pane_while_inherited_seed_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let bucket = dsh_home.join("sessions/--work-repo--");
    let t0 = 1_760_000_000_000_i64;
    let pane_started = t0 + 100_000;
    let resumed_id = "33333333-3333-4333-8333-333333333333";
    let inherited_id = "44444444-4444-4444-8444-444444444444";

    // Session created before pane start, resumed after pane start -> plain `session/end-seed`.
    let resumed_dir = bucket.join(resumed_id);
    fs::create_dir_all(&resumed_dir).unwrap();
    fs::write(
        resumed_dir.join(ZSTD_LOG_FILENAME),
        frame(&[
            header_line(resumed_id, t0, "/work/repo"),
            event_line("turn/start", 0, t0 + 1_000, json!({ "turn": 1 })),
            user_message_line(1, t0 + 1_100, "user", "earlier prompt"),
            event_line(
                "turn/end",
                2,
                t0 + 2_000,
                json!({ "turn": 1, "reason": { "kind": "completed" } }),
            ),
            event_line("session/end-seed", 3, pane_started + 2_000, json!({})),
        ]),
    )
    .unwrap();

    // Session with an `{ inherited: true }` marker and no subsequent own turn or plain end-seed
    // has no fresh-binding evidence at all (`None`), even if the marker has a later timestamp.
    let inherited_dir = bucket.join(inherited_id);
    fs::create_dir_all(&inherited_dir).unwrap();
    fs::write(
        inherited_dir.join(ZSTD_LOG_FILENAME),
        frame(&[
            json!({
                "type": "session",
                "version": 4,
                "id": inherited_id,
                "createdAt": t0,
                "cwd": "/work/repo",
                "isSeeded": true,
                "delegationDepth": 0,
                "parentSession": resumed_id
            }),
            event_line(
                "session/end-seed",
                0,
                pane_started + 5_000,
                json!({ "inherited": true }),
            ),
        ]),
    )
    .unwrap();

    let mut harness = DiscoveryCacheHarness::new();
    let observations = harness.refresh(&dsh_home, &[Path::new("/work/repo")], Instant::now());
    let resumed_obs = observations
        .iter()
        .find(|obs| obs.session_id.as_str() == resumed_id)
        .expect("resumed session discovered");
    assert_eq!(
        resumed_obs.fresh_binding_at,
        Some(Timestamp::from_millisecond(pane_started + 2_000).unwrap())
    );
    let inherited_obs = observations
        .iter()
        .find(|obs| obs.session_id.as_str() == inherited_id)
        .expect("inherited-only fork discovered");
    assert_eq!(inherited_obs.fresh_binding_at, None);

    let pane = live_deepseek_pane("%2", "/work/repo", pane_started);
    let snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        crate::ids::WorkspaceId::from_project_root(Path::new("/work/repo")),
        Vec::new(),
        Timestamp::from_millisecond(pane_started + 10_000).unwrap(),
    )
    .with_local_sessions(&[pane], observations);
    assert_eq!(snapshot.agents.len(), 1);
    assert_eq!(snapshot.agents[0].agent_id.as_str(), resumed_id);
    assert_eq!(snapshot.agents[0].status, AgentStatus::Success);
}

#[test]
fn reader_decodes_single_frame_beyond_old_cap_and_header_reads_first_line() {
    let dir = tempfile::tempdir().unwrap();
    let t0 = 1_760_000_000_000_i64;

    // 1. Single zstd frame > 16 MiB decompressed (modeling a `/fork` or rewind seed frame of
    // a long session): header + turn/start + 200 x 90 KiB lines (~18 MiB) + prompt + turn/end.
    let big_path = dir.path().join(ZSTD_LOG_FILENAME);
    let mut big_lines = Vec::with_capacity(204);
    big_lines.push(header_line("sess-fork-seed", t0, "/work/repo"));
    big_lines.push(event_line(
        "turn/start",
        0,
        t0 + 1_000,
        json!({ "turn": 1 }),
    ));
    let pad = "a".repeat(90 * 1024);
    for seq in 1..=200_u64 {
        big_lines.push(user_message_line(
            seq,
            t0 + 1_000 + seq as i64 * 10,
            "runtime-context",
            &pad,
        ));
    }
    big_lines.push(user_message_line(
        201,
        t0 + 5_000,
        "user",
        "after large fork seed",
    ));
    big_lines.push(event_line(
        "turn/end",
        202,
        t0 + 6_000,
        json!({ "turn": 1, "reason": { "kind": "completed" } }),
    ));
    fs::write(&big_path, frame(&big_lines)).unwrap();

    // Header-only reader must stream line 1 through FirstLineSink without failing on frame size.
    let header = read_session_header(&big_path).expect("header reads from >16 MiB first frame");
    assert_eq!(header.id, "sess-fork-seed");

    // Full reader must stream the entire >16 MiB frame and fold every record.
    let log = read_session_log(&big_path).expect(">16 MiB single-frame log decodes");
    assert!(!log.has_torn_tail());
    assert_eq!(log.records_from(0).len(), 203);
    assert_eq!(log.next_position(), 203);
    let folded = fold_log(&log);
    assert_eq!(folded.state.status, AgentStatus::Success);
    assert_eq!(
        folded.state.latest_prompt.as_deref(),
        Some("after large fork seed")
    );

    // 2. Under a lowered per-line bound, a single frame holding many small lines whose total
    // exceeds the line bound by >5x still decodes completely (only individual lines are bounded).
    let bound = 2048;
    let many_path = dir.path().join("many.v4.jsonl.zstd");
    let mut many_lines = vec![
        header_line("sess-many-lines", t0, "/work/repo"),
        event_line("turn/start", 0, t0 + 1_000, json!({ "turn": 1 })),
    ];
    let small_pad = "x".repeat(500);
    for seq in 1..=20_u64 {
        many_lines.push(user_message_line(
            seq,
            t0 + 1_000 + seq as i64 * 100,
            "runtime-context",
            &small_pad,
        ));
    }
    many_lines.push(user_message_line(
        21,
        t0 + 4_000,
        "user",
        "all lines in one frame",
    ));
    many_lines.push(event_line(
        "turn/end",
        22,
        t0 + 5_000,
        json!({ "turn": 1, "reason": { "kind": "completed" } }),
    ));
    fs::write(&many_path, frame(&many_lines)).unwrap();

    let many_log = super::log::read_session_log_with_line_bound(&many_path, bound)
        .expect("single frame larger than line bound decodes");
    assert!(!many_log.has_torn_tail());
    assert_eq!(many_log.records_from(0).len(), 23);
    assert_eq!(many_log.next_position(), 23);
    let many_folded = fold_log(&many_log);
    assert_eq!(many_folded.state.status, AgentStatus::Success);
    assert_eq!(
        many_folded.state.latest_prompt.as_deref(),
        Some("all lines in one frame")
    );
    // 3. Header-only reader caps line 1 at MAX_HEADER_LINE_BYTES (256 KiB) while returning
    //    Ok(None).
    let oversized_hdr_path = dir.path().join("oversized-hdr.v4.jsonl.zstd");
    let mut oversized_hdr = header_line("sess-oversized-hdr", t0, "/work/repo");
    oversized_hdr["extra"] = json!("h".repeat(300 * 1024));
    fs::write(&oversized_hdr_path, frame(&[oversized_hdr])).unwrap();
    assert!(
        super::log::read_session_header_result(&oversized_hdr_path)
            .expect("oversized header line is Ok(None), not Err")
            .is_none()
    );
}

#[test]
fn reader_skips_oversized_line_inside_frame_and_rolls_back_corrupt_final_frame() {
    let dir = tempfile::tempdir().unwrap();
    let t0 = 1_760_000_000_000_i64;
    let bound = 2048;

    // 1. An over-long line INSIDE a zstd frame is skipped while records before and after it in
    // the SAME frame are kept, and a valid line split across two frames still reassembles.
    let zstd_path = dir.path().join(ZSTD_LOG_FILENAME);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&frame(&[header_line("sess-overlong", t0, "/work/repo")]));
    bytes.extend_from_slice(&frame(&[
        event_line("turn/start", 0, t0 + 1_000, json!({ "turn": 1 })),
        user_message_line(1, t0 + 2_000, "runtime-context", &"y".repeat(bound * 2)),
        user_message_line(2, t0 + 3_000, "user", "kept after oversized line"),
        event_line(
            "turn/end",
            3,
            t0 + 4_000,
            json!({ "turn": 1, "reason": { "kind": "completed" } }),
        ),
    ]));
    let split_line = format!(
        "{}\n",
        user_message_line(4, t0 + 4_500, "user", "split across frames")
    );
    let mid = split_line.len() / 2;
    bytes.extend_from_slice(&compress_to_vec(
        &split_line.as_bytes()[..mid],
        CompressionLevel::Fastest,
    ));
    bytes.extend_from_slice(&compress_to_vec(
        &split_line.as_bytes()[mid..],
        CompressionLevel::Fastest,
    ));
    fs::write(&zstd_path, &bytes).unwrap();

    let log = super::log::read_session_log_with_line_bound(&zstd_path, bound)
        .expect("zstd log skips only over-long interior line");
    assert!(!log.has_torn_tail());
    let seqs: Vec<u64> = log
        .records_from(0)
        .iter()
        .map(|record| record.seq)
        .collect();
    assert_eq!(seqs, vec![0, 2, 3, 4]);
    assert_eq!(log.next_position(), 5);
    let folded = fold_log(&log);
    assert_eq!(folded.state.status, AgentStatus::Success);
    assert_eq!(
        folded.state.latest_prompt.as_deref(),
        Some("split across frames")
    );

    // 2. Over-long header line rejects the log (zstd and plain), and plain `.jsonl` skips an
    // over-long interior line while keeping records around it.
    let bad_hdr_zstd = dir.path().join("bad-hdr.v4.jsonl.zstd");
    let mut big_hdr = header_line("sess-bad-hdr", t0, "/work/repo");
    big_hdr["extra"] = json!("h".repeat(bound * 2));
    fs::write(&bad_hdr_zstd, frame(&[big_hdr.clone()])).unwrap();
    assert!(super::log::read_session_log_with_line_bound(&bad_hdr_zstd, bound).is_none());

    let plain_path = dir.path().join(PLAIN_LOG_FILENAME);
    let plain_content = format!(
        "{}\n{}\n{}\n{}\n",
        header_line("sess-plain-long", t0, "/work/repo"),
        event_line("turn/start", 0, t0 + 1_000, json!({ "turn": 1 })),
        user_message_line(1, t0 + 2_000, "runtime-context", &"z".repeat(bound * 2)),
        event_line(
            "turn/end",
            2,
            t0 + 3_000,
            json!({ "turn": 1, "reason": { "kind": "completed" } }),
        ),
    );
    fs::write(&plain_path, plain_content).unwrap();

    let plain_log = super::log::read_session_log_with_line_bound(&plain_path, bound)
        .expect("plain log skips oversized line");
    assert!(!plain_log.has_torn_tail());
    assert_eq!(plain_log.records_from(0).len(), 2);
    assert_eq!(fold_log(&plain_log).state.status, AgentStatus::Success);

    // 3. A corrupt final frame (bad XXH64 checksum) rolls back every record and `next_seq`
    // advance it produced while streaming, even when it also completes a partial prior line.
    let corrupt_path = dir.path().join("corrupt-tail.v4.jsonl.zstd");
    let split_tail = format!(
        "{}\n",
        user_message_line(1, t0 + 2_000, "user", "completed only in corrupt frame")
    );
    let split_at = split_tail.len() / 2;
    let mut frame1_raw = format!(
        "{}\n{}\n",
        header_line("sess-corrupt-tail", t0, "/work/repo"),
        event_line("turn/start", 0, t0 + 1_000, json!({ "turn": 1 })),
    )
    .into_bytes();
    frame1_raw.extend_from_slice(&split_tail.as_bytes()[..split_at]);
    let frame1 = compress_to_vec(frame1_raw.as_slice(), CompressionLevel::Fastest);

    let mut frame2_raw = split_tail.as_bytes()[split_at..].to_vec();
    frame2_raw.extend_from_slice(
        format!(
            "{}\n{}\n",
            user_message_line(2, t0 + 3_000, "user", "never committed"),
            event_line(
                "turn/end",
                3,
                t0 + 4_000,
                json!({ "turn": 1, "reason": { "kind": "completed" } }),
            ),
        )
        .as_bytes(),
    );
    let mut frame2_bad = compress_to_vec(frame2_raw.as_slice(), CompressionLevel::Fastest);
    let last = frame2_bad.len() - 1;
    frame2_bad[last] ^= 0xff;

    let mut corrupt_bytes = Vec::new();
    corrupt_bytes.extend_from_slice(&frame1);
    corrupt_bytes.extend_from_slice(&frame2_bad);
    fs::write(&corrupt_path, &corrupt_bytes).unwrap();

    let rolled_back =
        read_session_log(&corrupt_path).expect("prefix before corrupt frame survives");
    assert!(rolled_back.has_torn_tail());
    let rolled_seqs: Vec<u64> = rolled_back
        .records_from(0)
        .iter()
        .map(|record| record.seq)
        .collect();
    assert_eq!(rolled_seqs, vec![0]);
    assert_eq!(rolled_back.next_position(), 1);
    let rolled_folded = fold_log(&rolled_back);
    assert_eq!(rolled_folded.state.status, AgentStatus::Running);
    assert_eq!(rolled_folded.state.latest_prompt, None);

    // 4. A corrupt first frame rolls back the header too (both full and header readers return
    //    None).
    let bad_first_path = dir.path().join("corrupt-first.v4.jsonl.zstd");
    let mut bad_first = frame(&[
        header_line("sess-bad-first", t0, "/work/repo"),
        event_line("turn/start", 0, t0 + 1_000, json!({ "turn": 1 })),
    ]);
    let last_first = bad_first.len() - 1;
    bad_first[last_first] ^= 0xff;
    fs::write(&bad_first_path, &bad_first).unwrap();

    assert!(read_session_log(&bad_first_path).is_none());
    assert!(
        super::log::read_session_header_result(&bad_first_path)
            .expect("corrupt first frame is Ok(None), not Err")
            .is_none()
    );
}

#[test]
fn fold_tracks_exit_plan_mode_open_result_and_across_settle() {
    let dir = tempfile::tempdir().unwrap();
    let fold_lines = |name: &str, lines: &[serde_json::Value]| {
        let path = dir.path().join(format!("{name}.zstd"));
        fs::write(&path, frame(lines)).unwrap();
        let log = read_session_log(&path).expect("log parses");
        fold_log(&log)
    };

    let t0 = 1_760_000_000_000_i64;
    let hdr = header_line("sess-plan", t0, "/work/repo");
    let t_start = event_line("turn/start", 0, t0 + 1_000, json!({ "turn": 1 }));
    let exit_plan = event_line(
        "tool/call",
        1,
        t0 + 2_000,
        json!({
            "turn": 1,
            "step": 1,
            "callId": "call-plan-1",
            "name": "exit_plan_mode",
            "arguments": serde_json::to_string(&json!({
                "plan": "# Migrate v4 reader\n\n1. Stream frames\n2. Fold turns"
            }))
            .unwrap()
        }),
    );
    let plan_result = surface_event_line(
        "tool/result",
        2,
        t0 + 4_000,
        json!("append"),
        json!({
            "turn": 1,
            "step": 1,
            "message": {
                "id": "tr-plan-1",
                "role": "tool",
                "toolCallId": "call-plan-1",
                "content": [{ "type": "text", "text": "Plan approved" }],
                "isError": false
            }
        }),
    );

    // Unresolved exit_plan_mode tool/call raises Waiting with the plan heading.
    let waiting = fold_lines(
        "open-plan",
        &[hdr.clone(), t_start.clone(), exit_plan.clone()],
    );
    assert_eq!(waiting.state.status, AgentStatus::Waiting);
    assert_eq!(waiting.state.phase, TurnPhase::Idle);
    assert_eq!(
        waiting.state.native_prompt_detail.as_deref(),
        Some("Plan review: Migrate v4 reader")
    );
    assert_eq!(
        waiting.state.waiting_since,
        Some(Timestamp::from_millisecond(t0 + 2_000).unwrap())
    );

    // Matching tool/result clears Waiting and returns to Running.
    let approved = fold_lines(
        "approved-plan",
        &[hdr.clone(), t_start.clone(), exit_plan.clone(), plan_result],
    );
    assert_eq!(approved.state.status, AgentStatus::Running);
    assert_eq!(approved.state.phase, TurnPhase::Reasoning);
    assert_eq!(approved.state.waiting_since, None);
    assert_eq!(approved.state.native_prompt_detail, None);

    // Keyed wait across a settle: turn/end clears pending plan review and a late result does not
    // reopen Running.
    let settled = fold_lines(
        "plan-across-settle",
        &[
            hdr.clone(),
            t_start.clone(),
            exit_plan,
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
                        "id": "tr-plan-late",
                        "role": "tool",
                        "toolCallId": "call-plan-1",
                        "content": [{ "type": "text", "text": "cancelled" }],
                        "isError": true
                    }
                }),
            ),
        ],
    );
    assert_eq!(settled.state.status, AgentStatus::Idle);
    assert_eq!(settled.state.phase, TurnPhase::Idle);
    assert_eq!(settled.state.waiting_since, None);
    assert_eq!(settled.state.native_prompt_detail, None);

    // Plan without a markdown heading falls back to a clean label.
    let untitled = fold_lines(
        "untitled-plan",
        &[
            hdr,
            t_start,
            event_line(
                "tool/call",
                1,
                t0 + 2_000,
                json!({
                    "turn": 1,
                    "step": 1,
                    "callId": "call-plan-2",
                    "name": "exit_plan_mode",
                    "arguments": "{\"plan\":\"plain steps without heading\"}"
                }),
            ),
        ],
    );
    assert_eq!(untitled.state.status, AgentStatus::Waiting);
    assert_eq!(
        untitled.state.native_prompt_detail.as_deref(),
        Some("Plan review")
    );
}

#[test]
fn discovery_retries_half_written_or_empty_log_without_waiting_for_backstop() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let bucket = dsh_home.join("sessions/--work-half--");
    let empty_dir = bucket.join("sess-empty");
    let torn_dir = bucket.join("sess-half-frame");
    fs::create_dir_all(&empty_dir).unwrap();
    fs::create_dir_all(&torn_dir).unwrap();

    let empty_path = empty_dir.join(ZSTD_LOG_FILENAME);
    let torn_path = torn_dir.join(ZSTD_LOG_FILENAME);
    let empty_complete = frame(&[
        header_line("sess-empty", 1_760_000_000_000, "/work/half"),
        event_line("turn/start", 0, 1_760_000_001_000, json!({ "turn": 1 })),
    ]);
    let torn_complete = frame(&[
        header_line("sess-half-frame", 1_760_000_000_500, "/work/half"),
        event_line("turn/start", 0, 1_760_000_001_500, json!({ "turn": 1 })),
    ]);
    assert!(torn_complete.len() > 8);

    // First scan sees one empty log and one truncated mid-first-frame log.
    fs::write(&empty_path, b"").unwrap();
    fs::write(&torn_path, &torn_complete[..torn_complete.len() / 2]).unwrap();

    let mut harness = DiscoveryCacheHarness::new();
    let t0 = Instant::now();
    assert!(
        harness
            .refresh(&dsh_home, &[Path::new("/work/half")], t0)
            .is_empty()
    );

    // Completing both files (without touching the bucket dir) makes both visible immediately,
    // well inside the 30s backstop interval.
    fs::write(&empty_path, &empty_complete).unwrap();
    fs::write(&torn_path, &torn_complete).unwrap();

    let found = harness.refresh(
        &dsh_home,
        &[Path::new("/work/half")],
        t0 + Duration::from_secs(2),
    );
    let ids: Vec<_> = found.iter().map(|obs| obs.session_id.as_str()).collect();
    assert_eq!(ids, vec!["sess-empty", "sess-half-frame"]);
}

#[test]
fn fold_clears_error_detail_after_model_selection_and_completed_turn() {
    let dir = tempfile::tempdir().unwrap();
    let t0 = 1_760_000_000_000_i64;
    let turn1 = vec![
        header_line("sess-recover", t0, "/work/repo"),
        event_line("turn/start", 0, t0 + 1_000, json!({ "turn": 1 })),
        user_message_line(1, t0 + 1_100, "user", "ping"),
        event_line(
            "turn/end",
            2,
            t0 + 2_000,
            json!({
                "turn": 1,
                "reason": {
                    "kind": "error",
                    "error": {
                        "code": "MISSING_CREDENTIAL",
                        "message": "no API key for provider route deepseek-official"
                    }
                }
            }),
        ),
    ];
    let failed_path = dir.path().join("failed.zstd");
    fs::write(&failed_path, frame(&turn1)).unwrap();
    let failed = fold_log(&read_session_log(&failed_path).expect("failed prefix parses"));
    assert_eq!(failed.state.status, AgentStatus::Failed);
    assert_eq!(
        failed.state.native_prompt_detail.as_deref(),
        Some("no API key for provider route deepseek-official")
    );

    let mut full = turn1;
    full.extend([
        event_line(
            "model/selection",
            3,
            t0 + 5_000,
            json!({
                "provider": "deepseek-account",
                "model": "deepseek-flash",
                "reasoningEffort": "max"
            }),
        ),
        event_line("turn/start", 4, t0 + 6_000, json!({ "turn": 2 })),
        user_message_line(5, t0 + 6_100, "user", "ping again"),
        append_assistant_line(
            6,
            t0 + 7_000,
            "deepseek-flash",
            json!([{ "type": "text", "text": "pong" }]),
            Some(json!({ "inputTokens": 1200, "outputTokens": 12 })),
        ),
        event_line(
            "turn/end",
            7,
            t0 + 8_000,
            json!({ "turn": 2, "reason": { "kind": "completed" } }),
        ),
    ]);
    let full_path = dir.path().join("recovered.zstd");
    fs::write(&full_path, frame(&full)).unwrap();
    let recovered = fold_log(&read_session_log(&full_path).expect("recovered log parses"));
    assert_eq!(recovered.state.status, AgentStatus::Success);
    assert_eq!(recovered.state.phase, TurnPhase::Idle);
    assert_eq!(recovered.state.native_prompt_detail, None);
    assert_eq!(recovered.state.waiting_since, None);
    assert_eq!(recovered.state.latest_prompt.as_deref(), Some("ping again"));
}

#[test]
fn headless_and_custom_id_sessions_do_not_fresh_bind_tui_pane() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let bucket = dsh_home.join("sessions/--work-repo--");
    let login_env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let t0 = 1_760_000_000_000_i64;

    let tui_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let headless_id = "session-bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    let custom_id = "custom-batch-run";

    let write_session = |id: &str, lines: &[serde_json::Value]| {
        let session_dir = bucket.join(id);
        fs::create_dir_all(&session_dir).unwrap();
        fs::write(session_dir.join(ZSTD_LOG_FILENAME), frame(lines)).unwrap();
    };

    write_session(
        tui_id,
        &[
            header_line(tui_id, t0 + 1_000, "/work/repo"),
            event_line("turn/start", 0, t0 + 2_000, json!({ "turn": 1 })),
            user_message_line(1, t0 + 2_100, "user", "tui prompt"),
            event_line(
                "turn/end",
                2,
                t0 + 3_000,
                json!({ "turn": 1, "reason": { "kind": "completed" } }),
            ),
        ],
    );
    // Newer headless session (`session-<uuid>`) with a plain `session/end-seed` must still get
    // `fresh_binding_at: None` so it never steals a fresh TUI pane.
    write_session(
        headless_id,
        &[
            header_line(headless_id, t0 + 5_000, "/work/repo"),
            event_line("turn/start", 0, t0 + 5_100, json!({ "turn": 1 })),
            user_message_line(1, t0 + 5_200, "user", "headless batch"),
            event_line(
                "turn/end",
                2,
                t0 + 5_500,
                json!({ "turn": 1, "reason": { "kind": "completed" } }),
            ),
            event_line("session/end-seed", 3, t0 + 6_000, json!({})),
        ],
    );
    // Custom `--session <id>` also gets no fresh binding.
    write_session(
        custom_id,
        &[
            header_line(custom_id, t0 + 7_000, "/work/repo"),
            event_line("turn/start", 0, t0 + 7_100, json!({ "turn": 1 })),
            user_message_line(1, t0 + 7_200, "user", "custom run"),
        ],
    );

    let mut harness = DiscoveryCacheHarness::new();
    let observations = harness.refresh(&dsh_home, &[Path::new("/work/repo")], Instant::now());
    let find_obs = |id: &str| {
        observations
            .iter()
            .find(|obs| obs.session_id.as_str() == id)
            .unwrap_or_else(|| panic!("expected observation for {id}"))
    };
    assert_eq!(
        find_obs(tui_id).fresh_binding_at,
        Some(Timestamp::from_millisecond(t0 + 1_000).unwrap())
    );
    assert_eq!(find_obs(headless_id).fresh_binding_at, None);
    assert_eq!(find_obs(custom_id).fresh_binding_at, None);

    // A fresh hand-started TUI pane stays on the bare-UUID TUI session.
    let fresh_pane = live_deepseek_pane("%1", "/work/repo", t0);
    let snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        crate::ids::WorkspaceId::from_project_root(Path::new("/work/repo")),
        Vec::new(),
        Timestamp::from_millisecond(t0 + 10_000).unwrap(),
    )
    .with_local_sessions(&[fresh_pane], observations.clone());
    assert_eq!(snapshot.agents.len(), 1);
    assert_eq!(snapshot.agents[0].agent_id.as_str(), tui_id);

    // An explicit `--resume <headless-id>` pane still binds the headless session by exact id.
    let mut resumed_pane = live_deepseek_pane("%2", "/work/repo", t0 + 9_000);
    resumed_pane.command = Some(format!("dsh-tui --resume {headless_id}"));
    resumed_pane.spawn_command = resumed_pane.command.clone();
    resumed_pane.resumed_session_id = Some(AgentSessionId::from(headless_id));
    let resumed_snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        crate::ids::WorkspaceId::from_project_root(Path::new("/work/repo")),
        Vec::new(),
        Timestamp::from_millisecond(t0 + 10_000).unwrap(),
    )
    .with_local_sessions(&[resumed_pane], observations);
    assert_eq!(resumed_snapshot.agents.len(), 1);
    assert_eq!(resumed_snapshot.agents[0].agent_id.as_str(), headless_id);

    // Exact-id adoption still locates the headless session.
    let crate::agents::session::LocalSessionLookup::Found(located) =
        DeepSeekAdapter.locate_session(&AgentSessionId::from(headless_id), &login_env)
    else {
        panic!("expected locate_session to find headless session by exact id");
    };
    assert_eq!(located.session_id.as_str(), headless_id);
    assert_eq!(located.fresh_binding_at, None);
}

#[test]
fn project_skills_reads_checkout_agents_skills_in_host_mode() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join(".agents/skills/repo-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(skill_dir.join("SKILL.md"), "# repo-skill\n").unwrap();

    let def = crate::agents::registry::find_definition("deepseek").expect("deepseek builtin");
    assert_eq!(def.project_skills(), crate::agents::ProjectSkills::Native);

    let tier = crate::agents::skills::ProjectTier::new(dir.path().to_path_buf(), def);
    assert_eq!(
        tier.native_folder(),
        Some(dir.path().join(".agents/skills"))
    );
    let skill: crate::config::SkillName = "repo-skill".parse().unwrap();
    assert!(
        tier.only_unread_copy(&skill).is_none(),
        "host-mode listed skill in <checkout>/.agents/skills must not be refused"
    );
}

#[test]
fn launch_and_resume_reject_foreign_backend_extra_args_and_allow_dsh() {
    let def = crate::agents::registry::find_definition("deepseek").expect("deepseek builtin");
    let rejected_cases: &[&[&str]] = &[
        &["--backend", "codex"],
        &["--backend=codex"],
        &["--backend", "claude"],
        &["--backend=claude"],
        &["--profile", "dev", "--backend", "codex"],
        &["--backend"],
        &["--backend="],
        &["--backend", "--"],
        &["--backend", "dsh", "--backend", "codex"],
    ];
    for raw in rejected_cases {
        let extra_args: Vec<String> = raw.iter().map(|arg| (*arg).to_owned()).collect();
        for action in [
            ExecAction::Launch {
                prompt: None,
                extra_args: extra_args.clone(),
            },
            ExecAction::Resume {
                session_id: "11111111-1111-4111-8111-111111111111".to_owned(),
                extra_args,
            },
        ] {
            assert!(
                matches!(
                    compile_provider_argv(def, "deepseek", &action, Path::new("/repo")),
                    Err(AgentProcessCompileErr::RejectedArg {
                        flag: "--backend",
                        ..
                    })
                ),
                "expected RejectedArg(--backend) for {raw:?} on {action:?}"
            );
        }
    }

    let allowed_cases: &[&[&str]] = &[
        &["--backend", "dsh"],
        &["--backend=dsh"],
        &["--backend", "claude", "--backend", "dsh"],
        &["--", "--backend", "codex"],
        &["--profile", "dev"],
    ];
    for raw in allowed_cases {
        let extra_args: Vec<String> = raw.iter().map(|arg| (*arg).to_owned()).collect();
        for action in [
            ExecAction::Launch {
                prompt: None,
                extra_args: extra_args.clone(),
            },
            ExecAction::Resume {
                session_id: "11111111-1111-4111-8111-111111111111".to_owned(),
                extra_args,
            },
        ] {
            assert!(
                compile_provider_argv(def, "deepseek", &action, Path::new("/repo")).is_ok(),
                "expected allowed launch for {raw:?} on {action:?}"
            );
        }
    }
}

#[test]
fn locate_session_log_returns_unknown_on_cross_bucket_duplicate_and_unreadable_header() {
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let login_env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let cwd = Path::new("/work/a");
    let t0 = 1_760_000_000_000_i64;

    // 1. Same session id present in two project buckets -> Unknown (dsh `findLog` throws).
    for (bucket, work) in [("--work-a--", "/work/a"), ("--work-b--", "/work/b")] {
        let session_dir = dsh_home.join("sessions").join(bucket).join("sess-dup");
        fs::create_dir_all(&session_dir).unwrap();
        fs::write(
            session_dir.join(ZSTD_LOG_FILENAME),
            frame(&[header_line("sess-dup", t0, work)]),
        )
        .unwrap();
    }
    assert_eq!(
        locate_session_log("sess-dup", &login_env),
        SessionLogLookup::Unknown
    );
    assert_eq!(
        DeepSeekAdapter.local_conversation_present(
            &AgentSessionId::from("sess-dup"),
            cwd,
            &login_env
        ),
        None
    );
    assert!(matches!(
        DeepSeekAdapter.locate_session(&AgentSessionId::from("sess-dup"), &login_env),
        crate::agents::session::LocalSessionLookup::NotFound
    ));

    // 2. Single bucket containing both `.zstd` and plain `.jsonl` is NOT a cross-bucket duplicate.
    let dual_dir = dsh_home.join("sessions/--work-a--/sess-dual");
    fs::create_dir_all(&dual_dir).unwrap();
    let dual_zstd = dual_dir.join(ZSTD_LOG_FILENAME);
    fs::write(
        &dual_zstd,
        frame(&[header_line("sess-dual", t0, "/work/a")]),
    )
    .unwrap();
    fs::write(
        dual_dir.join(PLAIN_LOG_FILENAME),
        format!("{}\n", header_line("sess-dual", t0, "/work/a")),
    )
    .unwrap();
    assert_eq!(
        locate_session_log("sess-dual", &login_env),
        SessionLogLookup::Found(dual_zstd)
    );

    // 3. Matching log file whose header cannot be read due to an I/O error -> Unknown, not Absent.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o644));
            }
        }

        for (id, filename, payload) in [
            (
                "sess-unreadable-zstd",
                ZSTD_LOG_FILENAME,
                frame(&[header_line("sess-unreadable-zstd", t0, "/work/a")]),
            ),
            (
                "sess-unreadable-plain",
                PLAIN_LOG_FILENAME,
                format!("{}\n", header_line("sess-unreadable-plain", t0, "/work/a")).into_bytes(),
            ),
        ] {
            let session_dir = dsh_home.join("sessions/--work-a--").join(id);
            fs::create_dir_all(&session_dir).unwrap();
            let log_path = session_dir.join(filename);
            fs::write(&log_path, payload).unwrap();
            fs::set_permissions(&log_path, fs::Permissions::from_mode(0o000)).unwrap();
            let _guard = RestoreMode(log_path.clone());
            // Skip permission assertion only if running with root/CAP_DAC_OVERRIDE.
            if fs::File::open(&log_path).is_err() {
                assert_eq!(
                    locate_session_log(id, &login_env),
                    SessionLogLookup::Unknown,
                    "{id}"
                );
                assert_eq!(
                    DeepSeekAdapter.local_conversation_present(
                        &AgentSessionId::from(id),
                        cwd,
                        &login_env
                    ),
                    None,
                    "{id}"
                );
            }
        }
    }
}

#[test]
fn hook_lifecycle_sequences_turn_tools_compaction_and_session_end() {
    use crate::agents::capabilities::HookCapability;
    use crate::agents::lifecycle::{
        LifecycleSignal, LifecycleState, PriorTurnIds, ToolEffect, step,
    };
    use crate::agents::{AgentHookClass, HookReply};

    let empty = BTreeMap::new();
    let decode = |event: &str, payload: serde_json::Value| {
        DeepSeekAdapter
            .decode_hook(event, &payload, &empty)
            .expect("decode_hook")
    };

    // 1. session_start -> Registered
    let mut start = decode(
        "session_start",
        json!({
            "hook_event_name": "session_start",
            "session_id": "sess-1",
            "cwd": "/work/repo",
            "source": "create",
            "agent_version": "0.2.2-rc.5"
        }),
    );
    assert_eq!(start.class(), AgentHookClass::Lifecycle);
    assert_eq!(start.reply(), &HookReply::Silent);
    let obs = start.take_lifecycle().expect("session_start lifecycle");
    assert_eq!(obs.agent_id, Some(AgentSessionId::from("sess-1")));
    assert_eq!(obs.signal, LifecycleSignal::Registered);
    assert_eq!(obs.worktree_path.as_deref(), Some("/work/repo"));

    // 2. turn_start with prompt + turn id -> Running/Reasoning
    let mut turn_start = decode(
        "turn_start",
        json!({
            "session_id": "sess-1",
            "cwd": "/work/repo",
            "turn": 1,
            "prompt": "fix the parser"
        }),
    );
    let obs = turn_start.take_lifecycle().expect("turn_start lifecycle");
    assert_eq!(
        obs.signal,
        LifecycleSignal::TurnStarted {
            turn_id: Some("1".to_owned())
        }
    );
    assert_eq!(obs.task.as_deref(), Some("fix the parser"));
    let t1 = step(None, None, PriorTurnIds::default(), &obs.signal);
    assert_eq!(t1.next.status, AgentStatus::Running);
    assert_eq!(t1.next.phase, TurnPhase::Reasoning);

    // 3. tool_start (edit) moves phase to Acting; tool_end (ok) records name + Editing; tool_end
    //    (error) records Observed
    let mut tool_start = decode(
        "tool_start",
        json!({
            "session_id": "sess-1",
            "tool_name": "edit",
            "call_id": "call-1"
        }),
    );
    let obs = tool_start.take_lifecycle().expect("tool_start lifecycle");
    assert_eq!(
        obs.signal,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Editing,
            name: None,
            native_key: Some("call-1".to_owned()),
            turn_id: None,
        }
    );
    let t2 = step(Some(&t1.next), None, PriorTurnIds::default(), &obs.signal);
    assert_eq!(t2.next.phase, TurnPhase::Acting);

    let mut tool_end_ok = decode(
        "tool_end",
        json!({
            "session_id": "sess-1",
            "tool_name": "bash",
            "call_id": "call-2",
            "is_error": false
        }),
    );
    assert_eq!(
        tool_end_ok.take_lifecycle().expect("tool_end").signal,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Mutating,
            name: Some("bash".to_owned()),
            native_key: Some("call-2".to_owned()),
            turn_id: None,
        }
    );

    let mut tool_end_err = decode(
        "tool_end",
        json!({
            "session_id": "sess-1",
            "tool_name": "edit",
            "call_id": "call-3",
            "is_error": true
        }),
    );
    assert_eq!(
        tool_end_err.take_lifecycle().expect("tool_end err").signal,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: Some("edit".to_owned()),
            native_key: Some("call-3".to_owned()),
            turn_id: None,
        }
    );

    // 4. compaction_start / compaction_end (auto & manual & failed)
    let mut c_start = decode(
        "compaction_start",
        json!({"session_id": "sess-1", "compaction_id": "cmp-1", "auto": true}),
    );
    assert_eq!(
        c_start.take_lifecycle().expect("compaction_start").signal,
        LifecycleSignal::Compacting
    );
    let mut c_end = decode(
        "compaction_end",
        json!({"session_id": "sess-1", "compaction_id": "cmp-1", "auto": false, "failed": true, "error": "oom"}),
    );
    assert_eq!(
        c_end.take_lifecycle().expect("compaction_end").signal,
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: true,
            echo: false,
        }
    );

    // 5. turn_end variants share log::parse_turn_end_reason and session::format_error_detail
    let mut completed = decode(
        "turn_end",
        json!({
            "session_id": "sess-1",
            "turn": 1,
            "reason": { "kind": "completed" },
            "last_assistant_message": "All fixed."
        }),
    );
    assert_eq!(completed.final_message(), Some("All fixed."));
    assert!(completed.turn_error().is_none());
    assert_eq!(
        completed.take_lifecycle().expect("completed").signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: Some("1".to_owned()),
        }
    );

    for (label, reason) in [
        ("aborted", json!({ "kind": "aborted" })),
        ("interrupted", json!({ "kind": "interrupted" })),
        ("unknown kind", json!({ "kind": "future_reason" })),
        ("missing reason", serde_json::Value::Null),
    ] {
        let mut payload = json!({
            "session_id": "sess-1",
            "turn": 2
        });
        if !reason.is_null() {
            payload["reason"] = reason;
        }
        let mut interrupted = decode("turn_end", payload);
        assert!(interrupted.turn_error().is_none(), "{label}");
        assert_eq!(
            interrupted.take_lifecycle().expect(label).signal,
            LifecycleSignal::TurnInterrupted {
                turn_id: Some("2".to_owned()),
            },
            "{label}"
        );
    }

    for fail_kind in ["blocked", "max-tokens", "forked"] {
        let mut failed = decode(
            "turn_end",
            json!({
                "session_id": "sess-1",
                "turn": 3,
                "reason": { "kind": fail_kind }
            }),
        );
        assert_eq!(
            failed.turn_error().and_then(|err| err.label.as_deref()),
            Some(fail_kind)
        );
        assert_eq!(
            failed.take_lifecycle().expect(fail_kind).signal,
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: Some("3".to_owned()),
            }
        );
    }

    // Real dsh nests `{ code, message }` inside `reason.error`; detail collapses whitespace,
    // falls back to `code`, and stays `None` when both are absent.
    for (label, error_obj, expected_detail) in [
        (
            "message preferred and collapsed",
            json!({
                "code": "no_api_key",
                "message": "  llm-deepseek:\n  no API key for provider  "
            }),
            Some("llm-deepseek: no API key for provider"),
        ),
        (
            "code fallback",
            json!({ "code": "rate_limit" }),
            Some("rate_limit"),
        ),
        ("empty error object", json!({}), None),
    ] {
        let mut errored = decode(
            "turn_end",
            json!({
                "session_id": "sess-1",
                "turn": 4,
                "reason": {
                    "kind": "error",
                    "error": error_obj
                }
            }),
        );
        assert_eq!(
            errored.turn_error().and_then(|err| err.label.as_deref()),
            expected_detail,
            "{label}"
        );
        assert_eq!(
            errored.take_lifecycle().expect(label).signal,
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: Some("4".to_owned()),
            },
            "{label}"
        );
    }

    // 6. session_end ends the session cleanly
    let mut end = decode("session_end", json!({"session_id": "sess-1"}));
    assert!(end.ends_session());
    assert_eq!(
        end.take_lifecycle().expect("session_end").signal,
        LifecycleSignal::Ended
    );
    let final_step = step(
        Some(&LifecycleState {
            status: AgentStatus::Idle,
            phase: TurnPhase::Idle,
            compacting: false,
        }),
        None,
        PriorTurnIds::default(),
        &LifecycleSignal::Ended,
    );
    assert_eq!(final_step.next.status, AgentStatus::Idle);

    // 7. Unknown events (including removed agent_status) stay silent with no lifecycle
    assert!(
        !super::DEEPSEEK_HOOKS
            .iter()
            .any(|hook| hook.event == "agent_status")
    );
    for event in ["agent_status", "future_event"] {
        let unknown = decode(event, json!({"session_id": "sess-1", "status": "idle"}));
        assert_eq!(unknown.class(), AgentHookClass::Unknown, "{event}");
        assert_eq!(unknown.reply(), &HookReply::Silent, "{event}");
        assert!(unknown.lifecycle().is_none(), "{event}");
    }
}

#[test]
fn hook_asks_decode_permission_plan_approval_question_and_survive_sibling_tools() {
    use crate::agents::capabilities::HookCapability;
    use crate::agents::lifecycle::{
        LifecycleSignal, LifecycleState, PriorTurnIds, TransitionKind, step,
    };
    use crate::agents::{AgentHookClass, AskKind, HookReply};

    let empty = BTreeMap::new();
    let decode = |event: &str, payload: serde_json::Value| {
        DeepSeekAdapter
            .decode_hook(event, &payload, &empty)
            .expect("decode_hook")
    };

    // Permission approval ask + resolution
    let mut approval = decode(
        "approval_request",
        json!({
            "session_id": "sess-1",
            "tool_name": "bash",
            "call_id": "call-approve",
            "reason": "run git push"
        }),
    );
    assert_eq!(approval.class(), AgentHookClass::AwaitingUser);
    assert_eq!(approval.reply(), &HookReply::Silent);
    let approval_obs = approval.take_lifecycle().expect("approval lifecycle");
    assert_eq!(
        approval_obs.signal,
        LifecycleSignal::AwaitingInput {
            kind: AskKind::Permission,
            ask_id: None,
            detail: Some("bash: run git push".to_owned()),
            extra_questions: 0,
            native_key: Some("call-approve".to_owned()),
            granted_mode: None,
            permission_tool: Some(crate::agent_activity::ToolUse {
                name: "bash".to_owned(),
                target: None,
            }),
            plan_excerpt: None,
        }
    );

    // Keyed ask survives a sibling tool completion and clears only on matching resolution
    let waiting = LifecycleState {
        status: AgentStatus::Waiting,
        phase: TurnPhase::Idle,
        compacting: false,
    };
    let mut sibling = decode(
        "tool_end",
        json!({"session_id": "sess-1", "tool_name": "read", "call_id": "call-sibling"}),
    );
    let sibling_sig = sibling.take_lifecycle().expect("sibling").signal;
    let survived = step(
        Some(&waiting),
        Some("call-approve"),
        PriorTurnIds::default(),
        &sibling_sig,
    );
    assert_eq!(survived.next.status, AgentStatus::Waiting);
    assert!(matches!(survived.kind, TransitionKind::Ignored { .. }));

    let mut resolved = decode(
        "approval_resolved",
        json!({"session_id": "sess-1", "call_id": "call-approve"}),
    );
    assert_eq!(resolved.reply(), &HookReply::Silent);
    let resolved_sig = resolved.take_lifecycle().expect("resolved").signal;
    assert_eq!(
        resolved_sig,
        LifecycleSignal::AskResolved {
            native_key: Some("call-approve".to_owned())
        }
    );
    let cleared = step(
        Some(&waiting),
        Some("call-approve"),
        PriorTurnIds::default(),
        &resolved_sig,
    );
    assert_eq!(cleared.next.status, AgentStatus::Running);

    // Settling the turn clears the keyed approval wait; a late approval_resolved stays settled.
    let mut turn_settled = decode(
        "turn_end",
        json!({"session_id": "sess-1", "turn": 1, "reason": {"kind": "completed"}}),
    );
    let settled_sig = turn_settled.take_lifecycle().expect("turn_end").signal;
    let settled = step(
        Some(&waiting),
        Some("call-approve"),
        PriorTurnIds::default(),
        &settled_sig,
    );
    assert_eq!(settled.next.status, AgentStatus::Success);
    let late_approval = step(
        Some(&settled.next),
        None,
        PriorTurnIds::default(),
        &resolved_sig,
    );
    assert_eq!(late_approval.next.status, AgentStatus::Success);
    assert!(matches!(late_approval.kind, TransitionKind::Ignored { .. }));

    // Question + plan_approval + permission intents on user_questions_request
    let mut question = decode(
        "user_questions_request",
        json!({
            "session_id": "sess-1",
            "ask_kind": "question",
            "request_id": "q-1",
            "questions": [
                {
                    "question": "Which target?",
                    "options": [{"label": "debug"}, {"label": "release"}]
                },
                {
                    "question": "Run tests?"
                }
            ]
        }),
    );
    assert_eq!(question.class(), AgentHookClass::AwaitingUser);
    assert_eq!(question.reply(), &HookReply::Silent);
    assert_eq!(question.questions().len(), 2);
    let q_obs = question.take_lifecycle().expect("question lifecycle");
    assert_eq!(
        q_obs.signal,
        LifecycleSignal::AwaitingInput {
            kind: AskKind::Question,
            ask_id: None,
            detail: Some("Which target?".to_owned()),
            extra_questions: 1,
            native_key: Some("q-1".to_owned()),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        }
    );

    let mut plan = decode(
        "user_questions_request",
        json!({
            "session_id": "sess-1",
            "ask_kind": "plan_approval",
            "request_id": "plan-1",
            "detail": "Approve implementation plan"
        }),
    );
    assert_eq!(plan.class(), AgentHookClass::AwaitingUser);
    assert_eq!(plan.reply(), &HookReply::Silent);
    assert_eq!(
        plan.take_lifecycle().expect("plan lifecycle").signal,
        LifecycleSignal::AwaitingInput {
            kind: AskKind::PlanApproval,
            ask_id: None,
            detail: Some("Approve implementation plan".to_owned()),
            extra_questions: 0,
            native_key: Some("plan-1".to_owned()),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        }
    );

    let mut q_resolved = decode(
        "user_questions_resolved",
        json!({"session_id": "sess-1", "request_id": "plan-1"}),
    );
    let q_resolved_sig = q_resolved.take_lifecycle().expect("q_resolved").signal;
    assert_eq!(
        q_resolved_sig,
        LifecycleSignal::AskResolved {
            native_key: Some("plan-1".to_owned())
        }
    );
    let q_mismatch = step(
        Some(&waiting),
        Some("q-1"),
        PriorTurnIds::default(),
        &q_resolved_sig,
    );
    assert_eq!(q_mismatch.next.status, AgentStatus::Waiting);
    assert!(matches!(q_mismatch.kind, TransitionKind::Ignored { .. }));
    let q_settled = step(
        Some(&waiting),
        Some("plan-1"),
        PriorTurnIds::default(),
        &settled_sig,
    );
    assert_eq!(q_settled.next.status, AgentStatus::Success);
    let late_question = step(
        Some(&q_settled.next),
        None,
        PriorTurnIds::default(),
        &q_resolved_sig,
    );
    assert_eq!(late_question.next.status, AgentStatus::Success);
    assert!(matches!(late_question.kind, TransitionKind::Ignored { .. }));

    // Sparse / malformed payloads never panic and stay silent
    for event in [
        "session_start",
        "turn_start",
        "turn_end",
        "approval_request",
        "user_questions_request",
        "subagent_start",
        "subagent_end",
    ] {
        let out = decode(event, json!({}));
        assert_eq!(out.reply(), &HookReply::Silent, "{event}");
        assert!(out.lifecycle().is_none(), "{event} without session_id");
    }
}

#[test]
fn hook_subagents_resolve_distinct_child_and_quarantine_bad_ids() {
    use crate::agents::capabilities::HookCapability;
    use crate::agents::lifecycle::LifecycleSignal;

    let empty = BTreeMap::new();
    let mut start = DeepSeekAdapter
        .decode_hook(
            "subagent_start",
            &json!({
                "session_id": "parent-1",
                "parent_session_id": "parent-1",
                "child_id": "child-1",
                "cwd": "/work/repo",
                "agent_version": "0.2.2-rc.5"
            }),
            &empty,
        )
        .unwrap();
    assert_eq!(
        start.routing().context_agent_id(),
        Some(&AgentSessionId::from("parent-1"))
    );
    assert_eq!(
        start.event_agent_id(),
        Some(&AgentSessionId::from("child-1"))
    );
    let obs = start.take_lifecycle().expect("subagent_start lifecycle");
    assert_eq!(obs.agent_id, Some(AgentSessionId::from("child-1")));
    assert_eq!(obs.parent_agent_id, Some(AgentSessionId::from("parent-1")));
    assert_eq!(obs.signal, LifecycleSignal::SubagentStarted);
    let ctx = start.take_observed_context().expect("parent context");
    assert_eq!(ctx.agent_id, AgentSessionId::from("parent-1"));
    assert_eq!(ctx.context.agent_version.as_deref(), Some("0.2.2-rc.5"));

    let mut stop_ok = DeepSeekAdapter
        .decode_hook(
            "subagent_end",
            &json!({
                "session_id": "parent-1",
                "parent_session_id": "parent-1",
                "child_id": "child-1",
                "stop_reason": "completed",
                "last_assistant_message": "found 3 files"
            }),
            &empty,
        )
        .unwrap();
    assert_eq!(stop_ok.final_message(), Some("found 3 files"));
    assert_eq!(
        stop_ok.take_lifecycle().expect("subagent_end").signal,
        LifecycleSignal::SubagentStopped { errored: false }
    );

    for (stop_reason, expected_errored) in [
        ("error", true),
        ("max-tokens", true),
        ("refusal", true),
        ("completed", false),
        ("aborted", false),
        ("failed", false),
        ("timeout", false),
        ("blocked", false),
        ("forked", false),
    ] {
        let mut stop = DeepSeekAdapter
            .decode_hook(
                "subagent_end",
                &json!({
                    "session_id": "parent-1",
                    "parent_session_id": "parent-1",
                    "child_id": "child-1",
                    "stop_reason": stop_reason
                }),
                &empty,
            )
            .unwrap();
        assert_eq!(
            stop.take_lifecycle().expect(stop_reason).signal,
            LifecycleSignal::SubagentStopped {
                errored: expected_errored
            },
            "stop_reason={stop_reason}"
        );
    }

    // Equal child and parent ids are quarantined
    let quarantined = DeepSeekAdapter
        .decode_hook(
            "subagent_start",
            &json!({
                "session_id": "same-id",
                "parent_session_id": "same-id",
                "child_id": "same-id"
            }),
            &empty,
        )
        .unwrap();
    assert!(quarantined.lifecycle().is_none());
}

#[test]
fn hook_observe_context_stamps_agent_version_and_decode_stamps_transcript_path() {
    use crate::agents::capabilities::HookCapability;

    let observed = DeepSeekAdapter
        .observe_context(
            "deepseek",
            &json!({
                "session_id": "sess-v",
                "agent_version": "0.2.2-rc.5"
            }),
        )
        .expect("context observation");
    assert_eq!(observed.agent_id, AgentSessionId::from("sess-v"));
    assert_eq!(
        observed.context.agent_version.as_deref(),
        Some("0.2.2-rc.5")
    );
    assert!(
        DeepSeekAdapter
            .observe_context("deepseek", &json!({"session_id": "sess-v"}))
            .is_none()
    );
    assert!(
        DeepSeekAdapter
            .observe_context(
                "deepseek",
                &json!({"session_id": "sess-v", "agent_version": "   "})
            )
            .is_none()
    );

    // When the session log already exists under DSH_HOME, decode_hook stamps transcript_path.
    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh");
    let log_path = dsh_home.join("sessions/--work-repo--/sess-v/session.v4.jsonl.zstd");
    fs::create_dir_all(log_path.parent().unwrap()).unwrap();
    fs::write(
        &log_path,
        frame(&[header_line("sess-v", 1_760_000_000_000, "/work/repo")]),
    )
    .unwrap();
    let login_env = BTreeMap::from([(
        "DSH_HOME".to_owned(),
        dsh_home.to_string_lossy().into_owned(),
    )]);
    // Durable transcript boundaries stamp transcript_path; mid-turn events, turn_start,
    // and state_snapshot updates skip the scan because the event log strips them there.
    let expected_path = log_path.to_string_lossy();
    for (event, payload) in [
        (
            "session_start",
            json!({
                "session_id": "sess-v",
                "cwd": "/work/repo",
                "agent_version": "0.2.2-rc.5"
            }),
        ),
        (
            "turn_end",
            json!({
                "session_id": "sess-v",
                "cwd": "/work/repo",
                "turn": 1,
                "reason": {"kind": "completed"},
                "agent_version": "0.2.2-rc.5"
            }),
        ),
        (
            "session_end",
            json!({
                "session_id": "sess-v",
                "cwd": "/work/repo",
                "agent_version": "0.2.2-rc.5"
            }),
        ),
    ] {
        let mut out = DeepSeekAdapter
            .decode_hook(event, &payload, &login_env)
            .unwrap();
        let obs = out.take_lifecycle().expect(event);
        assert_eq!(
            obs.transcript_path.as_deref(),
            Some(expected_path.as_ref()),
            "{event} must stamp transcript_path"
        );
        let ctx = out.take_observed_context().expect("observed_context");
        assert_eq!(ctx.context.agent_version.as_deref(), Some("0.2.2-rc.5"));
    }
    for (event, payload) in [
        (
            "turn_start",
            json!({"session_id": "sess-v", "cwd": "/work/repo", "turn": 1, "prompt": "go"}),
        ),
        (
            "tool_start",
            json!({"session_id": "sess-v", "tool_name": "bash", "call_id": "c1"}),
        ),
        (
            "tool_end",
            json!({"session_id": "sess-v", "tool_name": "bash", "call_id": "c1"}),
        ),
        (
            "turn_start",
            json!({"session_id": "sess-v", "turn": 1, "prompt": "mid-turn steer", "state_snapshot": true}),
        ),
    ] {
        let mut out = DeepSeekAdapter
            .decode_hook(event, &payload, &login_env)
            .unwrap();
        let obs = out.take_lifecycle().expect(event);
        assert_eq!(
            obs.transcript_path, None,
            "{event} must not trigger a session_transcript scan"
        );
    }
}

#[test]
fn hook_mid_turn_state_snapshot_carries_prompt_without_task_or_empty_lifecycle() {
    use crate::agents::capabilities::HookCapability;
    use crate::agents::lifecycle::LifecycleSignal;

    let empty = BTreeMap::new();
    let mut with_prompt = DeepSeekAdapter
        .decode_hook(
            "turn_start",
            &json!({
                "session_id": "sess-snap",
                "turn": 2,
                "prompt": "follow up now",
                "state_snapshot": true
            }),
            &empty,
        )
        .unwrap();
    let obs = with_prompt.take_lifecycle().expect("snapshot lifecycle");
    assert_eq!(
        obs.signal,
        LifecycleSignal::TurnStarted {
            turn_id: Some("2".to_owned())
        }
    );
    assert_eq!(obs.state_snapshot, Some(true));
    assert_eq!(obs.prompt.as_deref(), Some("follow up now"));
    assert_eq!(obs.task, None);

    let blank_prompt = DeepSeekAdapter
        .decode_hook(
            "turn_start",
            &json!({
                "session_id": "sess-snap",
                "turn": 2,
                "prompt": "   ",
                "state_snapshot": true
            }),
            &empty,
        )
        .unwrap();
    assert!(blank_prompt.lifecycle().is_none());

    let mut with_cwd = DeepSeekAdapter
        .decode_hook(
            "turn_start",
            &json!({
                "session_id": "sess-snap",
                "cwd": "/work/snap",
                "turn": 3,
                "prompt": "refine patch",
                "state_snapshot": true
            }),
            &empty,
        )
        .unwrap();
    let cwd_obs = with_cwd.take_lifecycle().expect("snapshot with cwd");
    assert_eq!(cwd_obs.worktree_path.as_deref(), Some("/work/snap"));
    assert_eq!(cwd_obs.state_snapshot, Some(true));
    assert_eq!(cwd_obs.prompt.as_deref(), Some("refine patch"));
    assert_eq!(cwd_obs.task, None);

    let missing_prompt = DeepSeekAdapter
        .decode_hook(
            "turn_start",
            &json!({
                "session_id": "sess-snap",
                "turn": 3,
                "state_snapshot": true
            }),
            &empty,
        )
        .unwrap();
    assert!(missing_prompt.lifecycle().is_none());

    let control_prompt = DeepSeekAdapter
        .decode_hook(
            "turn_start",
            &json!({
                "session_id": "sess-snap",
                "turn": 3,
                "prompt": format!("{}internal", CONTROL_TAG_PREFIXES[0]),
                "state_snapshot": true
            }),
            &empty,
        )
        .unwrap();
    assert!(control_prompt.lifecycle().is_none());

    let mut normal_blank = DeepSeekAdapter
        .decode_hook(
            "turn_start",
            &json!({
                "session_id": "sess-snap",
                "turn": 4,
                "prompt": "   "
            }),
            &empty,
        )
        .unwrap();
    let normal_obs = normal_blank
        .take_lifecycle()
        .expect("normal turn_start with blank prompt");
    assert_eq!(
        normal_obs.signal,
        LifecycleSignal::TurnStarted {
            turn_id: Some("4".to_owned())
        }
    );
    assert_eq!(normal_obs.state_snapshot, None);
    assert_eq!(normal_obs.prompt, None);
    assert_eq!(normal_obs.task, None);
}

#[test]
fn launch_env_skips_launchpad_and_workspace_home_on_boot() {
    use crate::agents::capabilities::LaunchCapability;

    assert_eq!(
        DeepSeekAdapter.launch_env(),
        vec![
            ("DSH_TUI_NO_LAUNCHPAD", "1"),
            ("DSH_TUI_WORKSPACE_TARGET", "."),
        ]
    );
}

#[test]
fn hook_session_start_maps_origin_for_fresh_resume_and_forked() {
    use crate::agents::SessionOrigin;
    use crate::agents::capabilities::HookCapability;

    let empty = BTreeMap::new();
    for (label, payload, expected_origin) in [
        (
            "fresh startup",
            json!({ "session_id": "s-fresh", "source": "startup" }),
            Some(SessionOrigin::Fresh),
        ),
        (
            "plain resume",
            json!({ "session_id": "s-resume", "source": "resume" }),
            None,
        ),
        (
            "forked startup",
            json!({
                "session_id": "s-fork",
                "source": "startup",
                "forked": true,
                "agent_version": "0.2.2-rc.5"
            }),
            Some(SessionOrigin::Forked),
        ),
        (
            "forked resume",
            json!({
                "session_id": "s-fork-resume",
                "source": "resume",
                "forked": true,
                "agent_version": "0.2.2-rc.5"
            }),
            Some(SessionOrigin::Forked),
        ),
    ] {
        let mut out = DeepSeekAdapter
            .decode_hook("session_start", &payload, &empty)
            .unwrap();
        let obs = out.take_lifecycle().expect(label);
        assert_eq!(obs.origin, expected_origin, "{label}");
        if payload.get("agent_version").is_some() {
            let ctx = out.take_observed_context().expect(label);
            assert_eq!(
                ctx.agent_id,
                AgentSessionId::from(payload["session_id"].as_str().unwrap()),
                "{label}: fork context must stay on the fork session id"
            );
        }
    }
}

#[test]
fn deepseek_compact_command_is_bare_unsteered_and_not_rimz_auto_compacted() {
    use crate::agents::registry::soft_compact_skip;
    use crate::agents::{
        ActionPlan, CompactContinuation, CompactGuidance, CompactMidTurn, CompactRequest,
        SoftCompactSkip, auto_compact_enforcer, find_definition, reminder_skip,
    };

    let def = find_definition("deepseek").expect("deepseek builtin");
    let compact = def
        .plan_compact(CompactRequest::Plain)
        .recipe()
        .expect("deepseek declares /compact");
    assert_eq!(compact.token, "/compact");
    assert_eq!(compact.guidance, CompactGuidance::Bare);
    assert_eq!(compact.continuation, CompactContinuation::SeparatePrompt);
    assert_eq!(compact.mid_turn, CompactMidTurn::InterruptThenCommand);
    assert_eq!(compact.render("preserve context"), "/compact");
    assert_eq!(
        def.plan_compact(CompactRequest::Guided),
        ActionPlan::Unsupported
    );

    assert_eq!(auto_compact_enforcer(def), None);
    assert_eq!(soft_compact_skip(def), None);
    assert_eq!(reminder_skip(def), Some(SoftCompactSkip::NoHookContext));
}

#[test]
fn deepseek_profile_model_preset_refusal_names_model_json() {
    let err = DEEPSEEK_SPEC
        .render_preset(&crate::agents::LaunchPreset {
            model: Some("deepseek-v4-pro".to_owned()),
            ..Default::default()
        })
        .expect_err("deepseek refuses profile model")
        .to_string();
    assert!(
        err.contains("model.json") && !err.contains("in `args`"),
        "{err}"
    );
}

#[test]
fn context_refresh_and_fold_log_emit_marked_readings_without_fresh_sentinel() {
    use crate::agents::context::reading::{CallSplit, ContextReading, ReadingShapeMarker};

    let dir = tempfile::tempdir().unwrap();
    let dsh_home = dir.path().join("dsh-home");
    let session_dir = dsh_home.join("sessions/--work-repo--/sess-marked");
    fs::create_dir_all(&session_dir).unwrap();
    let log_path = session_dir.join(ZSTD_LOG_FILENAME);
    let pricing_path = dir.path().join("pricing.sqlite");
    let login_env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let t0 = 1_760_000_000_000_i64;

    let fresh_bytes = frame(&[
        header_line("sess-marked", t0, "/work/repo"),
        request_context_line(0, t0 + 500, "deepseek-flash", Some(1_048_576)),
    ]);
    fs::write(&log_path, &fresh_bytes).unwrap();
    let fresh_log = read_session_log(&log_path).unwrap();
    assert_eq!(fold_log(&fresh_log).state.usage, None);
    let fresh_refresh = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&login_env, "sess-marked", None, None, &pricing_path),
        )
        .unwrap();
    let fresh_tokens = fresh_refresh.context.tokens.into_value().unwrap();
    assert_eq!(fresh_tokens.reading(), None);
    assert_eq!(fresh_tokens.reading_call(), None);
    assert_eq!(fresh_tokens.context_window_size, Some(1_048_576));

    let mut bytes = fresh_bytes;
    bytes.extend_from_slice(&frame(&[append_assistant_line(
        1,
        t0 + 2_000,
        "deepseek-flash",
        json!([{ "type": "text", "text": "ok" }]),
        Some(json!({
            "inputTokens": 120_000,
            "outputTokens": 8_000,
            "cacheReadTokens": 200_000,
            "cacheWriteTokens": 100_000
        })),
    )]));
    fs::write(&log_path, &bytes).unwrap();
    let measured_log = read_session_log(&log_path).unwrap();
    let folded = fold_log(&measured_log);
    let usage = folded.state.usage.expect("folded marked Call usage");
    let expected_call =
        CallSplit::new(Some(120_000), Some(100_000), Some(200_000), Some(8_000)).unwrap();
    assert_eq!(usage.reading_shape(), Some(ReadingShapeMarker::Call));
    assert_eq!(usage.context_window, Some(1_048_576));
    assert_eq!(
        usage.reading(),
        Some(ContextReading::from_call(
            expected_call,
            Timestamp::UNIX_EPOCH
        ))
    );

    let measured_refresh = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&login_env, "sess-marked", None, None, &pricing_path),
        )
        .unwrap();
    let measured_tokens = measured_refresh.context.tokens.into_value().unwrap();
    assert_eq!(
        measured_tokens.reading_shape(),
        Some(ReadingShapeMarker::Call)
    );
    assert_eq!(
        measured_tokens.reading(),
        Some(ContextReading::from_call(
            expected_call,
            Timestamp::from_millisecond(t0 + 2_000).unwrap(),
        ))
    );

    bytes.extend_from_slice(&frame(&[event_line(
        "compaction/summary",
        2,
        t0 + 5_000,
        json!({
            "compactionId": "cmp-1",
            "summary": [{ "type": "text", "text": "s" }],
            "shadowedRange": { "start": 0, "end": 1 },
            "shadowedSeqs": [1],
            "shadowedTokenCount": 420_000,
            "provider": "deepseek-official",
            "model": "deepseek-flash"
        }),
    )]));
    fs::write(&log_path, &bytes).unwrap();
    let compacted_log = read_session_log(&log_path).unwrap();
    let folded_cmp = fold_log(&compacted_log)
        .state
        .usage
        .expect("explicit clear");
    assert!(folded_cmp.is_reading_cleared());
    assert_eq!(folded_cmp.reading(), None);
    assert_eq!(folded_cmp.context_window, Some(1_048_576));
    let merged = folded_cmp.merge(Some(&usage), None);
    assert_eq!(merged.reading(), None);
    assert_eq!(merged.context_window, Some(1_048_576));
}

#[test]
fn tool_start_emits_name_without_target_and_tool_end_omits_it() {
    use crate::agent_activity::ToolUse;
    use crate::agents::testkit::hook_output;

    let pre = hook_output(
        &DeepSeekAdapter,
        "tool_start",
        &json!({
            "session_id": "ds-1",
            "tool_name": "bash",
            "call_id": "call-42"
        }),
    );
    assert_eq!(
        pre.tool_start(),
        Some(&ToolUse {
            name: "bash".to_owned(),
            target: None,
        })
    );

    let end = hook_output(
        &DeepSeekAdapter,
        "tool_end",
        &json!({
            "session_id": "ds-1",
            "tool_name": "bash",
            "call_id": "call-42"
        }),
    );
    assert_eq!(end.tool_start(), None);
}

#[test]
fn subagent_end_reports_native_child_outcome() {
    use crate::agents::SubagentOutcome;
    use crate::agents::capabilities::HookCapability;
    use crate::agents::lifecycle::LifecycleSignal;

    let empty = BTreeMap::new();
    for (stop_reason, expected_errored, expected_outcome) in [
        (Some("completed"), false, Some(SubagentOutcome::Succeeded)),
        (Some("error"), true, Some(SubagentOutcome::Failed)),
        (Some("max-tokens"), true, Some(SubagentOutcome::Failed)),
        (Some("refusal"), true, Some(SubagentOutcome::Failed)),
        (Some("aborted"), false, Some(SubagentOutcome::Cancelled)),
        (Some("forked"), false, None),
        (None, false, None),
    ] {
        let mut payload = json!({
            "session_id": "parent-1",
            "parent_session_id": "parent-1",
            "child_id": "child-1"
        });
        if let Some(reason) = stop_reason {
            payload["stop_reason"] = json!(reason);
        }
        let obs = DeepSeekAdapter
            .decode_hook("subagent_end", &payload, &empty)
            .unwrap()
            .take_lifecycle()
            .expect("subagent_end lifecycle");
        assert_eq!(
            obs.signal,
            LifecycleSignal::SubagentStopped {
                errored: expected_errored
            },
            "stop_reason={stop_reason:?}"
        );
        assert_eq!(
            obs.subagent_outcome, expected_outcome,
            "stop_reason={stop_reason:?}"
        );
    }
}

#[test]
fn turn_end_reasons_and_missing_reason_match_across_hook_and_log_fold() {
    use crate::agents::TurnErrorClass;
    use crate::agents::capabilities::HookCapability;
    use crate::agents::lifecycle::LifecycleSignal;
    use crate::agents::session::LocalSessionLookup;

    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("dsh");
    let bucket = dsh_home.join("sessions/--work-repo--");
    let env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let empty = BTreeMap::new();

    struct TurnEndCase {
        name: &'static str,
        reason: Option<serde_json::Value>,
        status: AgentStatus,
        label: Option<&'static str>,
        signal: LifecycleSignal,
        expect_turn_error: bool,
    }

    let cases = [
        TurnEndCase {
            name: "completed",
            reason: Some(json!({ "kind": "completed" })),
            status: AgentStatus::Success,
            label: None,
            signal: LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: Some("1".to_owned()),
            },
            expect_turn_error: false,
        },
        TurnEndCase {
            name: "aborted",
            reason: Some(json!({ "kind": "aborted" })),
            status: AgentStatus::Idle,
            label: None,
            signal: LifecycleSignal::TurnInterrupted {
                turn_id: Some("1".to_owned()),
            },
            expect_turn_error: false,
        },
        TurnEndCase {
            name: "interrupted",
            reason: Some(json!({ "kind": "interrupted" })),
            status: AgentStatus::Idle,
            label: None,
            signal: LifecycleSignal::TurnInterrupted {
                turn_id: Some("1".to_owned()),
            },
            expect_turn_error: false,
        },
        TurnEndCase {
            name: "blocked",
            reason: Some(json!({ "kind": "blocked" })),
            status: AgentStatus::Failed,
            label: Some("blocked"),
            signal: LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: Some("1".to_owned()),
            },
            expect_turn_error: true,
        },
        TurnEndCase {
            name: "max-tokens",
            reason: Some(json!({ "kind": "max-tokens" })),
            status: AgentStatus::Failed,
            label: Some("max-tokens"),
            signal: LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: Some("1".to_owned()),
            },
            expect_turn_error: true,
        },
        TurnEndCase {
            name: "forked",
            reason: Some(json!({ "kind": "forked" })),
            status: AgentStatus::Failed,
            label: Some("forked"),
            signal: LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: Some("1".to_owned()),
            },
            expect_turn_error: true,
        },
        TurnEndCase {
            name: "error-message",
            reason: Some(json!({
                "kind": "error",
                "error": { "code": "rate_limit", "message": "  too\tmany\nrequests  " }
            })),
            status: AgentStatus::Failed,
            label: Some("too many requests"),
            signal: LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: Some("1".to_owned()),
            },
            expect_turn_error: true,
        },
        TurnEndCase {
            name: "error-code-only",
            reason: Some(json!({
                "kind": "error",
                "error": { "code": "  TOOL_FAILED  ", "message": "   " }
            })),
            status: AgentStatus::Failed,
            label: Some("TOOL_FAILED"),
            signal: LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: Some("1".to_owned()),
            },
            expect_turn_error: true,
        },
        TurnEndCase {
            name: "error-empty",
            reason: Some(json!({ "kind": "error", "error": {} })),
            status: AgentStatus::Failed,
            label: None,
            signal: LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: Some("1".to_owned()),
            },
            expect_turn_error: true,
        },
        TurnEndCase {
            name: "unknown-kind",
            reason: Some(json!({ "kind": "future-reason" })),
            status: AgentStatus::Idle,
            label: None,
            signal: LifecycleSignal::TurnInterrupted {
                turn_id: Some("1".to_owned()),
            },
            expect_turn_error: false,
        },
        TurnEndCase {
            name: "missing-reason",
            reason: None,
            status: AgentStatus::Idle,
            label: None,
            signal: LifecycleSignal::TurnInterrupted {
                turn_id: Some("1".to_owned()),
            },
            expect_turn_error: false,
        },
    ];

    for TurnEndCase {
        name,
        reason,
        status: expected_status,
        label: expected_label,
        signal: expected_signal,
        expect_turn_error,
    } in cases
    {
        let mut hook_payload = json!({ "session_id": name, "turn": 1 });
        let mut log_data = json!({ "turn": 1 });
        if let Some(reason) = reason {
            hook_payload["reason"] = reason.clone();
            log_data["reason"] = reason;
        }

        let mut decoded = DeepSeekAdapter
            .decode_hook("turn_end", &hook_payload, &empty)
            .unwrap();
        let hook_err = decoded
            .turn_error()
            .map(|err| (err.class, err.ended_turn, err.label.clone()));
        let expected_err = expect_turn_error.then(|| {
            (
                TurnErrorClass::Failed,
                true,
                expected_label.map(str::to_owned),
            )
        });
        assert_eq!(hook_err, expected_err, "hook error mismatch for {name}");
        let obs = decoded.take_lifecycle().expect("turn_end lifecycle");
        assert_eq!(
            obs.signal, expected_signal,
            "hook signal mismatch for {name}"
        );

        let session_dir = bucket.join(name);
        fs::create_dir_all(&session_dir).unwrap();
        let content = format!(
            "{}\n{}\n{}\n",
            header_line(name, 1_760_000_000_000, "/work/repo"),
            event_line("turn/start", 0, 1_760_000_001_000, json!({ "turn": 1 })),
            event_line("turn/end", 1, 1_760_000_002_000, log_data),
        );
        fs::write(session_dir.join(PLAIN_LOG_FILENAME), content).unwrap();

        let LocalSessionLookup::Found(located) =
            DeepSeekAdapter.locate_session(&AgentSessionId::from(name), &env)
        else {
            panic!("session {name} must be located");
        };
        let LocalSessionProjection::Lifecycle(state) = located.projection else {
            panic!("session {name} must project lifecycle");
        };
        assert_eq!(
            state.status, expected_status,
            "log status mismatch for {name}"
        );
        assert_eq!(
            state.phase,
            TurnPhase::Idle,
            "log phase mismatch for {name}"
        );
        assert_eq!(
            state.native_prompt_detail.as_deref(),
            expected_label,
            "log label mismatch for {name}"
        );
    }
}

#[test]
fn hook_ask_detail_and_extra_questions_cover_approval_many_and_empty() {
    use crate::agents::AskKind;
    use crate::agents::capabilities::HookCapability;
    use crate::agents::lifecycle::LifecycleSignal;

    let empty = BTreeMap::new();
    let decode_ask = |event: &str, payload: serde_json::Value| {
        let mut out = DeepSeekAdapter
            .decode_hook(event, &payload, &empty)
            .unwrap();
        let q_len = out.questions().len();
        let signal = out.take_lifecycle().expect("ask lifecycle").signal;
        match signal {
            LifecycleSignal::AwaitingInput {
                kind,
                detail,
                extra_questions,
                ..
            } => (kind, q_len, detail, extra_questions),
            other => panic!("expected AwaitingInput for {event}, got {other:?}"),
        }
    };

    assert_eq!(
        decode_ask(
            "approval_request",
            json!({
                "session_id": "s1",
                "tool_name": "bash",
                "call_id": "c1",
                "reason": "  run \n git   push  "
            })
        ),
        (
            AskKind::Permission,
            0,
            Some("bash: run git push".to_owned()),
            0
        )
    );
    assert_eq!(
        decode_ask(
            "approval_request",
            json!({
                "session_id": "s1",
                "tool_name": "bash",
                "call_id": "c2",
                "reason": { "nested": true }
            })
        ),
        (AskKind::Permission, 0, Some("bash".to_owned()), 0)
    );
    assert_eq!(
        decode_ask(
            "approval_request",
            json!({
                "session_id": "s1",
                "tool_name": "   ",
                "call_id": "c3",
                "reason": "  confirm delete  "
            })
        ),
        (AskKind::Permission, 0, Some("confirm delete".to_owned()), 0)
    );
    assert_eq!(
        decode_ask(
            "approval_request",
            json!({ "session_id": "s1", "call_id": "c4" })
        ),
        (AskKind::Permission, 0, None, 0)
    );

    assert_eq!(
        decode_ask(
            "user_questions_request",
            json!({
                "session_id": "s1",
                "ask_kind": "question",
                "request_id": "q5",
                "detail": "fallback detail",
                "questions": [
                    { "question": "First?" },
                    { "question": "Second?" },
                    { "question": "Third?" },
                    { "question": "Fourth?" },
                    { "question": "Fifth?" }
                ]
            })
        ),
        (AskKind::Question, 4, Some("First?".to_owned()), 4)
    );
    assert_eq!(
        decode_ask(
            "user_questions_request",
            json!({
                "session_id": "s1",
                "ask_kind": "question",
                "request_id": "q4",
                "questions": [
                    { "question": "One?" },
                    { "question": "Two?" },
                    { "question": "Three?" },
                    { "question": "Four?" }
                ]
            })
        ),
        (AskKind::Question, 4, Some("One?".to_owned()), 3)
    );
    assert_eq!(
        decode_ask(
            "user_questions_request",
            json!({
                "session_id": "s1",
                "ask_kind": "question",
                "request_id": "q0-detail",
                "detail": "  Confirm selection  ",
                "questions": []
            })
        ),
        (
            AskKind::Question,
            0,
            Some("Confirm selection".to_owned()),
            0
        )
    );
    assert_eq!(
        decode_ask(
            "user_questions_request",
            json!({
                "session_id": "s1",
                "ask_kind": "question",
                "request_id": "q0-none",
                "questions": []
            })
        ),
        (AskKind::Question, 0, None, 0)
    );
}

#[test]
fn first_event_at_and_last_activity_ignore_replaced_tool_result_non_user_and_attempt() {
    use crate::agents::session::LocalSessionLookup;

    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("dsh");
    let bucket = dsh_home.join("sessions/--work-repo--");
    let env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let created_ms = 1_760_000_000_000_i64;
    let ts = |ms: i64| Timestamp::from_millisecond(ms).unwrap();

    let locate = |id: &str, lines: &[serde_json::Value]| {
        let dir = bucket.join(id);
        fs::create_dir_all(&dir).unwrap();
        let body = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(dir.join(PLAIN_LOG_FILENAME), body).unwrap();
        let LocalSessionLookup::Found(obs) =
            DeepSeekAdapter.locate_session(&AgentSessionId::from(id), &env)
        else {
            panic!("session {id} must be located");
        };
        obs
    };

    let replaced_tool_result = |seq: u64, time_ms: i64| {
        json!({
            "type": "tool/result",
            "seq": seq,
            "time": time_ms,
            "surfaceOp": { "op": "replace", "startSeq": 0, "endSeq": 0 },
            "data": { "message": { "toolCallId": "c1" } }
        })
    };
    let attempt = |seq: u64, time_ms: i64| {
        event_line(
            "assistant/attempt",
            seq,
            time_ms,
            json!({ "turn": 1, "step": 1, "stream": [] }),
        )
    };

    let only_ignored = locate(
        "sess-only-ignored",
        &[
            header_line("sess-only-ignored", created_ms, "/work/repo"),
            user_message_line(0, created_ms + 1_000, "runtime-context", "injected"),
            replaced_tool_result(1, created_ms + 2_000),
            event_line(
                "tool/result",
                2,
                created_ms + 2_500,
                json!({ "message": { "toolCallId": "c2" } }),
            ),
            attempt(3, created_ms + 3_000),
        ],
    );
    assert_eq!(only_ignored.first_event_at, None);
    assert_eq!(only_ignored.last_activity, ts(created_ms));

    let after_real = locate(
        "sess-after-real",
        &[
            header_line("sess-after-real", created_ms, "/work/repo"),
            user_message_line(0, created_ms + 1_000, "user", "real prompt"),
            replaced_tool_result(1, created_ms + 2_000),
            user_message_line(2, created_ms + 3_000, "skill-catalog", "skills"),
            attempt(3, created_ms + 4_000),
        ],
    );
    assert_eq!(after_real.first_event_at, Some(ts(created_ms + 1_000)));
    assert_eq!(after_real.last_activity, ts(created_ms + 1_000));

    let append_tool_result = locate(
        "sess-append-result",
        &[
            header_line("sess-append-result", created_ms, "/work/repo"),
            json!({
                "type": "tool/result",
                "seq": 0,
                "time": created_ms + 5_000,
                "surfaceOp": "append",
                "data": { "message": { "toolCallId": "c3" } }
            }),
        ],
    );
    assert_eq!(
        append_tool_result.first_event_at,
        Some(ts(created_ms + 5_000))
    );
    assert_eq!(append_tool_result.last_activity, ts(created_ms + 5_000));
}
