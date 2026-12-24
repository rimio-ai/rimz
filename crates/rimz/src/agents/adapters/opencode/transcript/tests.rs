use super::*;
use crate::agents::PriceBook;
use crate::agents::capabilities::{
    HookCapability as _, SpendingCapability as _, TranscriptCapability as _,
};

use super::super::OpencodeAdapter;

fn create_db() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("opencode.db");
    crate::testkit::opencode::OpenCodeDb::new(&path, false, false);
    (dir, path)
}

fn insert_message(path: &Path, id: &str, session_id: &str, kind: &str, at: i64, data: &str) {
    crate::testkit::opencode::OpenCodeDb::new(path, false, false)
        .message(id, session_id, kind, at, data);
}

#[test]
fn reads_one_sessions_visible_conversation_in_part_order() {
    let (_dir, path) = create_db();
    insert_message(
        &path,
        "msg-user",
        "ses-main",
        "user",
        1_780_590_149_000,
        r#"{"time":{"created":"1780590149000"},"text":"  fix the parser  "}"#,
    );
    insert_message(
        &path,
        "msg-assistant",
        "ses-main",
        "assistant",
        1_780_590_150_000,
        r#"{"time":{"created":1780590150000,"completed":1780590151000},"finish":"stop","content":[{"type":"text","text":"First line"},{"type":"reasoning","text":"hidden"},{"type":"text","text":"Second line"}]}"#,
    );
    insert_message(
        &path,
        "msg-other",
        "ses-other",
        "assistant",
        1_780_590_151_000,
        r#"{"time":{"created":1780590151000,"completed":1780590152000},"content":[{"type":"text","text":"other session"}]}"#,
    );

    let messages = read_messages(&path, Some(&AgentSessionId::from("ses-main"))).unwrap();

    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, TranscriptRole::User);
    assert_eq!(messages[0].text, "fix the parser");
    assert_eq!(messages[1].role, TranscriptRole::Assistant);
    assert_eq!(messages[1].text, "First line\nSecond line");
    assert!(messages.iter().all(|message| message.at.is_some()));
}

#[test]
fn cursor_waits_for_completion_and_reads_updated_final_text_once() {
    let (_dir, path) = create_db();
    insert_message(
        &path,
        "msg-old",
        "ses-main",
        "assistant",
        1_000,
        r#"{"time":{"created":1000,"completed":1100},"content":[{"type":"text","text":"old"}]}"#,
    );
    let session_id = AgentSessionId::from("ses-main");
    let path_text = path.to_string_lossy().into_owned();
    let mut cursor = crate::agents::transcript::TranscriptCursor::new(false);
    assert!(
        cursor
            .messages(
                Some(&path_text),
                Some(&session_id),
                crate::agents::definition_by_kind("opencode").unwrap()
            )
            .is_empty()
    );

    insert_message(&path, "msg-malformed", "ses-main", "assistant", 1_500, "{");

    insert_message(
        &path,
        "msg-live",
        "ses-main",
        "assistant",
        2_000,
        r#"{"time":{"created":2000},"content":[{"type":"text","text":"partial"}]}"#,
    );
    assert!(
        cursor
            .messages(
                Some(&path_text),
                Some(&session_id),
                crate::agents::definition_by_kind("opencode").unwrap()
            )
            .is_empty()
    );

    crate::testkit::opencode::OpenCodeDb::new(&path, false, false).update_message("msg-live", 2100, r#"{"time":{"created":2000,"completed":2100},"finish":"stop","content":[{"type":"text","text":"final answer"}]}"#);

    assert_eq!(
        cursor.messages(
            Some(&path_text),
            Some(&session_id),
            crate::agents::definition_by_kind("opencode").unwrap()
        ),
        ["final answer"]
    );
    assert!(
        cursor
            .messages(
                Some(&path_text),
                Some(&session_id),
                crate::agents::definition_by_kind("opencode").unwrap()
            )
            .is_empty()
    );

    insert_message(
        &path,
        "msg-other",
        "ses-other",
        "assistant",
        3_000,
        r#"{"time":{"created":3000,"completed":3100},"content":[{"type":"text","text":"other final"}]}"#,
    );
    assert_eq!(
        cursor.messages(
            Some(&path_text),
            Some(&AgentSessionId::from("ses-other")),
            crate::agents::definition_by_kind("opencode").unwrap(),
        ),
        ["other final"],
        "a session change resets the cursor even though the database path is shared"
    );
}

#[test]
fn full_reads_follow_timestamps_while_incremental_reads_follow_rowids() {
    let (_dir, path) = create_db();
    insert_message(
        &path,
        "msg-newer",
        "ses-main",
        "assistant",
        2_000,
        r#"{"time":{"created":2000,"completed":2100},"finish":"stop","content":[{"type":"text","text":"newer by timestamp"}]}"#,
    );
    insert_message(
        &path,
        "msg-imported",
        "ses-main",
        "assistant",
        1_000,
        r#"{"time":{"created":1000,"completed":1100},"finish":"stop","content":[{"type":"text","text":"older timestamp, higher rowid"}]}"#,
    );
    let session_id = AgentSessionId::from("ses-main");

    let messages = read_messages(&path, Some(&session_id)).unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        ["older timestamp, higher rowid", "newer by timestamp"]
    );

    assert_eq!(position(&path, Some(&session_id)).unwrap().get(), 2);
    let page = read_assistant_page(
        &path,
        Some(&session_id),
        crate::agents::transcript::TranscriptPosition::START,
    )
    .unwrap();
    assert_eq!(
        page.messages,
        ["newer by timestamp", "older timestamp, higher rowid"]
    );
    assert_eq!(page.next.get(), 2);
    assert_eq!(
        last_assistant_message(&path, &session_id).as_deref(),
        Some("older timestamp, higher rowid")
    );
}

#[test]
fn normalized_conversation_and_spend_produce_one_history_turn() {
    let (_dir, path) = create_db();
    insert_message(
        &path,
        "msg-user",
        "ses-main",
        "user",
        1_780_590_149_000,
        r#"{"time":{"created":1780590149000},"text":"fix history"}"#,
    );
    insert_message(
        &path,
        "msg-assistant",
        "ses-main",
        "assistant",
        1_780_590_150_000,
        r#"{"cost":0.42,"tokens":{"input":100,"output":50},"time":{"created":1780590150000,"completed":1780590151000},"finish":"stop","model":{"id":"gpt-priced","providerID":"openai"},"content":[{"type":"text","text":"done"}]}"#,
    );
    let adapter = OpencodeAdapter;
    let session_id = AgentSessionId::from("ses-main");
    let messages = adapter
        .read_transcript_messages(&path, Some(&session_id))
        .unwrap();
    let spend = adapter.parse_spend(&path, None, &PriceBook::fixture());

    let turns =
        crate::agents::turns::session_turns(&messages, &spend.entries, session_id.as_str(), false);

    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].prompt, "fix history");
    assert_eq!(turns[0].fresh_input, 100);
    assert_eq!(turns[0].output, 50);
    assert_eq!(turns[0].cost_usd, Some(0.42));
    assert_eq!(turns[0].outcome, crate::agents::turns::TurnOutcome::Done);
}

#[test]
fn adapter_reads_the_last_completed_reply_for_turn_end() {
    let (_dir, path) = create_db();
    insert_message(
        &path,
        "msg-assistant",
        "ses-main",
        "assistant",
        2_000,
        r#"{"time":{"created":2000,"completed":2100},"finish":"stop","content":[{"type":"text","text":"completed reply"}]}"#,
    );
    assert_eq!(
        OpencodeAdapter
            .decode_hook(
                "session_idle",
                &serde_json::json!({"session_id":"ses-main","transcript_path":path}),
                &std::collections::BTreeMap::new(),
            )
            .expect("test hook decodes")
            .final_message(),
        Some("completed reply")
    );
    assert_eq!(
        OpencodeAdapter
            .decode_hook(
                "chat_message",
                &serde_json::json!({"session_id":"ses-main","transcript_path":path}),
                &std::collections::BTreeMap::new(),
            )
            .expect("test hook decodes")
            .final_message(),
        None
    );
}

#[test]
fn complete_read_requires_a_session_id() {
    let (_dir, path) = create_db();
    let error = read_messages(&path, None).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn v2_transcript_reads_text_and_waits_for_completion() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("opencode.db");
    let db = crate::testkit::opencode::OpenCodeDb::new(&path, false, false);
    db.message(
        "user",
        "ses",
        "user",
        1000,
        r#"{"text":"question","time":{"created":1000}}"#,
    );
    db.message(
        "synthetic",
        "ses",
        "synthetic",
        1100,
        r#"{"text":"hidden"}"#,
    );
    db.message(
        "assistant",
        "ses",
        "assistant",
        2000,
        r#"{"content":[{"type":"text","text":"partial"}],"time":{"created":2000}}"#,
    );
    let session = AgentSessionId::from("ses");
    let messages = read_messages(&path, Some(&session)).expect("v2 conversation is readable");
    assert_eq!(
        messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        ["question", "partial"]
    );
    assert_eq!(
        position(&path, Some(&session)),
        Some(TranscriptPosition::START)
    );
    db.update_message("assistant", 3000, r#"{"content":[{"type":"reasoning","text":"hidden"},{"type":"text","text":"final"},{"type":"text","text":"answer"}],"time":{"created":2000,"completed":3000}}"#);
    let page = read_assistant_page(&path, Some(&session), TranscriptPosition::START).unwrap();
    assert_eq!(page.messages, ["final\nanswer"]);
    assert_eq!(
        last_assistant_message(&path, &session).as_deref(),
        Some("final\nanswer")
    );
    assert!(
        read_assistant_page(&path, Some(&session), page.next)
            .unwrap()
            .messages
            .is_empty()
    );
}

#[test]
fn reads_opencode_2_5_1_session_part_rows_alongside_inline_messages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("opencode.db");
    let db = crate::testkit::opencode::OpenCodeDb::new(&path, false, false);
    db.message(
        "msg-legacy-user",
        "ses-legacy",
        "user",
        1_000,
        r#"{"time":{"created":1000},"text":"old prompt"}"#,
    );
    db.message(
        "msg-legacy-assistant",
        "ses-legacy",
        "assistant",
        1_100,
        r#"{"time":{"created":1100,"completed":1200},"finish":"stop","content":[{"type":"text","text":"legacy inline reply"}]}"#,
    );
    db.message(
        "msg-user",
        "ses-251",
        "user",
        2_000,
        r#"{"time":{"created":2000},"text":"Read notes.txt and reply DONE."}"#,
    );
    db.message(
        "msg-tool",
        "ses-251",
        "assistant",
        2_100,
        r#"{"time":{"created":2100,"completed":2200},"finish":"tool-calls","content":[]}"#,
    );
    db.part(
        "msg-tool",
        "ses-251",
        0,
        "tool",
        2_150,
        r#"{"type":"tool","id":"call_1","name":"read","state":{"status":"completed"}}"#,
    );
    db.message(
        "msg-final",
        "ses-251",
        "assistant",
        2_300,
        r#"{"time":{"created":2300,"completed":2400},"finish":"stop","content":[]}"#,
    );
    db.part(
        "msg-final",
        "ses-251",
        0,
        "reasoning",
        2_310,
        r#"{"type":"reasoning","text":"hidden reasoning"}"#,
    );
    db.part(
        "msg-final",
        "ses-251",
        2,
        "text",
        2_330,
        r#"{"type":"text","text":"Second line"}"#,
    );
    db.part(
        "msg-final",
        "ses-251",
        1,
        "text",
        2_320,
        r#"{"type":"text","text":"First line"}"#,
    );
    db.message(
        "msg-mixed",
        "ses-mixed",
        "assistant",
        3_000,
        r#"{"time":{"created":3000,"completed":3100},"finish":"stop","content":[{"type":"text","text":"inline tail"}]}"#,
    );
    db.part(
        "msg-mixed",
        "ses-mixed",
        0,
        "text",
        3_050,
        r#"{"type":"text","text":"part head"}"#,
    );

    let ses_legacy = AgentSessionId::from("ses-legacy");
    let legacy = read_messages(&path, Some(&ses_legacy)).unwrap();
    assert_eq!(legacy.len(), 2);
    assert_eq!(legacy[1].text, "legacy inline reply");
    assert_eq!(
        last_assistant_message(&path, &ses_legacy).as_deref(),
        Some("legacy inline reply")
    );

    let ses_251 = AgentSessionId::from("ses-251");
    let split = read_messages(&path, Some(&ses_251)).unwrap();
    assert_eq!(split.len(), 2);
    assert_eq!(split[0].role, TranscriptRole::User);
    assert_eq!(split[0].text, "Read notes.txt and reply DONE.");
    assert_eq!(split[1].role, TranscriptRole::Assistant);
    assert_eq!(split[1].text, "First line\nSecond line");
    let page = read_assistant_page(&path, Some(&ses_251), TranscriptPosition::START).unwrap();
    assert_eq!(page.messages, ["First line\nSecond line"]);
    assert_eq!(
        last_assistant_message(&path, &ses_251).as_deref(),
        Some("First line\nSecond line")
    );

    let ses_mixed = AgentSessionId::from("ses-mixed");
    let mixed = read_messages(&path, Some(&ses_mixed)).unwrap();
    assert_eq!(mixed.len(), 1);
    assert_eq!(mixed[0].text, "part head\ninline tail");
    assert_eq!(
        last_assistant_message(&path, &ses_mixed).as_deref(),
        Some("part head\ninline tail")
    );

    db.message(
        "msg-followup",
        "ses-251",
        "assistant",
        2_500,
        r#"{"time":{"created":2500,"completed":2600},"finish":"stop","content":[]}"#,
    );
    db.part(
        "msg-followup",
        "ses-251",
        0,
        "text",
        2_550,
        r#"{"type":"text","text":"Follow-up reply"}"#,
    );
    let next_page = read_assistant_page(&path, Some(&ses_251), page.next).unwrap();
    assert_eq!(next_page.messages, ["Follow-up reply"]);
    assert!(next_page.next > page.next);
    assert_eq!(
        last_assistant_message(&path, &ses_251).as_deref(),
        Some("Follow-up reply")
    );
    let conn = connection(&path).unwrap();
    let bounded = load_session_text_parts(&conn, &ses_251, page.next.get() as i64).unwrap();
    assert_eq!(
        bounded,
        BTreeMap::from([(
            "msg-followup".to_owned(),
            vec!["Follow-up reply".to_owned()]
        )])
    );
}

#[test]
fn assistant_page_advances_past_trailing_rows_without_visible_text() {
    let (_dir, path) = create_db();
    let session_id = AgentSessionId::from("ses-trailing-empty");
    insert_message(
        &path,
        "msg-visible",
        "ses-trailing-empty",
        "assistant",
        1_000,
        r#"{"time":{"created":1000,"completed":1100},"finish":"stop","content":[{"type":"text","text":"visible"}]}"#,
    );
    insert_message(
        &path,
        "msg-tool-only",
        "ses-trailing-empty",
        "assistant",
        2_000,
        r#"{"time":{"created":2000,"completed":2100},"finish":"tool-calls","content":[]}"#,
    );

    let first = read_assistant_page(&path, Some(&session_id), TranscriptPosition::START).unwrap();
    assert_eq!(first.messages, ["visible"]);
    assert_eq!(first.next, position(&path, Some(&session_id)).unwrap());
    assert_eq!(first.next.get(), 2);

    insert_message(
        &path,
        "msg-reasoning-only",
        "ses-trailing-empty",
        "assistant",
        3_000,
        r#"{"time":{"created":3000,"completed":3100},"finish":"stop","content":[{"type":"reasoning","text":"hidden"}]}"#,
    );
    let second = read_assistant_page(&path, Some(&session_id), first.next).unwrap();
    assert!(second.messages.is_empty());
    assert_eq!(second.next, position(&path, Some(&session_id)).unwrap());
    assert_eq!(second.next.get(), 3);
}

#[test]
fn last_assistant_message_scans_past_trailing_rows_without_visible_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("opencode.db");
    let db = crate::testkit::opencode::OpenCodeDb::new(&path, false, false);

    let inline_session = AgentSessionId::from("ses-inline");
    db.message(
        "msg-inline-visible",
        inline_session.as_str(),
        "assistant",
        1_000,
        r#"{"time":{"created":1000,"completed":1100},"finish":"stop","content":[{"type":"text","text":"inline reply"}]}"#,
    );
    db.message(
        "msg-inline-tool",
        inline_session.as_str(),
        "assistant",
        2_000,
        r#"{"time":{"created":2000,"completed":2100},"finish":"tool-calls","content":[]}"#,
    );
    db.message(
        "msg-inline-reasoning",
        inline_session.as_str(),
        "assistant",
        3_000,
        r#"{"time":{"created":3000,"completed":3100},"finish":"stop","content":[{"type":"reasoning","text":"hidden"}]}"#,
    );
    assert_eq!(
        last_assistant_message(&path, &inline_session).as_deref(),
        Some("inline reply")
    );
    assert_eq!(
        OpencodeAdapter
            .decode_hook(
                "session_idle",
                &serde_json::json!({"session_id": inline_session.as_str(), "transcript_path": path}),
                &std::collections::BTreeMap::new(),
            )
            .expect("test hook decodes")
            .final_message(),
        Some("inline reply")
    );

    let parts_session = AgentSessionId::from("ses-parts");
    db.message(
        "msg-parts-visible",
        parts_session.as_str(),
        "assistant",
        1_000,
        r#"{"time":{"created":1000,"completed":1100},"finish":"stop","content":[]}"#,
    );
    db.part(
        "msg-parts-visible",
        parts_session.as_str(),
        1,
        "text",
        1_050,
        r#"{"type":"text","text":"Second line"}"#,
    );
    db.part(
        "msg-parts-visible",
        parts_session.as_str(),
        0,
        "text",
        1_020,
        r#"{"type":"text","text":"First line"}"#,
    );
    db.message(
        "msg-parts-tool",
        parts_session.as_str(),
        "assistant",
        2_000,
        r#"{"time":{"created":2000,"completed":2100},"finish":"tool-calls","content":[]}"#,
    );
    db.part(
        "msg-parts-tool",
        parts_session.as_str(),
        0,
        "tool",
        2_050,
        r#"{"type":"tool","id":"call_1","name":"read","state":{"status":"completed"}}"#,
    );
    db.message(
        "msg-parts-reasoning",
        parts_session.as_str(),
        "assistant",
        2_500,
        r#"{"time":{"created":2500,"completed":2600},"finish":"stop","content":[]}"#,
    );
    db.part(
        "msg-parts-reasoning",
        parts_session.as_str(),
        0,
        "reasoning",
        2_550,
        r#"{"type":"reasoning","text":"hidden"}"#,
    );
    db.message(
        "msg-parts-incomplete",
        parts_session.as_str(),
        "assistant",
        3_000,
        r#"{"time":{"created":3000},"content":[{"type":"text","text":"streaming"}]}"#,
    );
    assert_eq!(
        last_assistant_message(&path, &parts_session).as_deref(),
        Some("First line\nSecond line")
    );

    let empty_session = AgentSessionId::from("ses-empty");
    db.message(
        "msg-empty-tool",
        empty_session.as_str(),
        "assistant",
        1_000,
        r#"{"time":{"created":1000,"completed":1100},"finish":"tool-calls","content":[]}"#,
    );
    db.message(
        "msg-empty-reasoning",
        empty_session.as_str(),
        "assistant",
        2_000,
        r#"{"time":{"created":2000,"completed":2100},"finish":"stop","content":[{"type":"reasoning","text":"hidden"}]}"#,
    );
    assert_eq!(last_assistant_message(&path, &empty_session), None);

    let legacy_path = dir.path().join("legacy.db");
    let legacy = rusqlite::Connection::open(&legacy_path).unwrap();
    legacy
        .execute_batch(
            "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT, type TEXT, time_created INTEGER);",
        )
        .unwrap();
    legacy
        .execute(
            "INSERT INTO session_message (id, session_id, data, type, time_created) VALUES (?1, ?2, ?3, 'assistant', ?4)",
            rusqlite::params![
                "legacy-visible",
                "ses-legacy-only",
                r#"{"time":{"created":1000,"completed":1100},"finish":"stop","content":[{"type":"text","text":"legacy visible"}]}"#,
                1_000_i64,
            ],
        )
        .unwrap();
    legacy
        .execute(
            "INSERT INTO session_message (id, session_id, data, type, time_created) VALUES (?1, ?2, ?3, 'assistant', ?4)",
            rusqlite::params![
                "legacy-tool",
                "ses-legacy-only",
                r#"{"time":{"created":2000,"completed":2100},"finish":"tool-calls","content":[]}"#,
                2_000_i64,
            ],
        )
        .unwrap();
    drop(legacy);
    assert_eq!(
        last_assistant_message(&legacy_path, &AgentSessionId::from("ses-legacy-only")).as_deref(),
        Some("legacy visible")
    );

    let errored_turn_session = AgentSessionId::from("ses-errored-turn");
    db.message(
        "msg-err-u1",
        errored_turn_session.as_str(),
        "user",
        1_000,
        r#"{"text":"first prompt","time":{"created":1000}}"#,
    );
    db.message(
        "msg-err-a1",
        errored_turn_session.as_str(),
        "assistant",
        1_100,
        r#"{"time":{"created":1100,"completed":1200},"finish":"stop","content":[{"type":"text","text":"done"}]}"#,
    );
    db.message(
        "msg-err-u2",
        errored_turn_session.as_str(),
        "user",
        2_000,
        r#"{"text":"second prompt","time":{"created":2000}}"#,
    );
    db.message(
        "msg-err-a2",
        errored_turn_session.as_str(),
        "assistant",
        2_100,
        r#"{"time":{"created":2100,"completed":2200},"finish":"error","error":{"name":"ProviderError"},"content":[]}"#,
    );
    assert_eq!(last_assistant_message(&path, &errored_turn_session), None);
    assert_eq!(
        OpencodeAdapter
            .decode_hook(
                "session_error",
                &serde_json::json!({
                    "session_id": errored_turn_session.as_str(),
                    "transcript_path": path,
                    "error": "provider error"
                }),
                &std::collections::BTreeMap::new(),
            )
            .expect("test hook decodes")
            .final_message(),
        None
    );

    let same_turn_session = AgentSessionId::from("ses-same-turn-with-user");
    db.message(
        "msg-same-u1",
        same_turn_session.as_str(),
        "user",
        1_000,
        r#"{"text":"turn 1","time":{"created":1000}}"#,
    );
    db.message(
        "msg-same-a1",
        same_turn_session.as_str(),
        "assistant",
        1_100,
        r#"{"time":{"created":1100,"completed":1200},"finish":"stop","content":[{"type":"text","text":"earlier turn"}]}"#,
    );
    db.message(
        "msg-same-u2",
        same_turn_session.as_str(),
        "user",
        2_000,
        r#"{"text":"turn 2","time":{"created":2000}}"#,
    );
    db.message(
        "msg-same-a2",
        same_turn_session.as_str(),
        "assistant",
        2_100,
        r#"{"time":{"created":2100,"completed":2200},"finish":"stop","content":[{"type":"text","text":"current turn reply"}]}"#,
    );
    db.message(
        "msg-same-a3",
        same_turn_session.as_str(),
        "assistant",
        2_300,
        r#"{"time":{"created":2300,"completed":2400},"finish":"tool-calls","content":[]}"#,
    );
    db.message(
        "msg-same-idle",
        same_turn_session.as_str(),
        "idle",
        2_500,
        r#"{"time":{"created":2500}}"#,
    );
    assert_eq!(
        last_assistant_message(&path, &same_turn_session).as_deref(),
        Some("current turn reply")
    );
}
