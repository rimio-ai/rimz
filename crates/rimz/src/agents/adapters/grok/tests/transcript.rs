use super::*;
use crate::agents::capabilities::TranscriptCapability;

fn user_line(text: &str) -> String {
    serde_json::json!({
        "role": "user",
        "message": {
            "content": [{"type": "text", "text": text}]
        }
    })
    .to_string()
}

fn assistant_line(blocks: serde_json::Value) -> String {
    serde_json::json!({
        "role": "assistant",
        "message": {
            "content": blocks
        }
    })
    .to_string()
}

#[test]
fn user_timestamp_and_query_envelope_parse_cleanly() {
    let lines = [
        user_line(
            "<timestamp>Tuesday, Dec 1, 2026, 9:10 AM (UTC-6)</timestamp>\n<user_query>\nCheck the failing test\n</user_query>",
        ),
        assistant_line(serde_json::json!([
            {"type": "text", "text": "Reading the test file."},
            {"type": "tool_use", "id": "call_1\nline2", "name": "Read", "input": {"path": "src/lib.rs"}}
        ])),
        assistant_line(serde_json::json!([
            {"type": "tool_use", "id": "call_2", "name": "Shell", "input": {"command": "cargo test"}}
        ])),
        assistant_line(serde_json::json!([
            {"type": "text", "text": "All tests pass."}
        ])),
    ]
    .join("\n");

    let messages = parse_messages(&lines);
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].role, TranscriptRole::User);
    assert_eq!(messages[0].text, "Check the failing test");
    assert_eq!(
        messages[0].at,
        Some("2026-12-01T15:10:00Z".parse::<Timestamp>().unwrap())
    );
    assert_eq!(messages[1].role, TranscriptRole::Assistant);
    assert_eq!(messages[1].text, "Reading the test file.");
    assert_eq!(messages[2].role, TranscriptRole::Assistant);
    assert_eq!(messages[2].text, "All tests pass.");
}

#[test]
fn user_timestamp_handles_intl_variants_and_rfc3339_fallback() {
    for (raw, expected) in [
        (
            "Tuesday, Dec 1, 2026, 5:25 PM (UTC-6)",
            "2026-12-01T23:25:00Z",
        ),
        (
            "Tuesday, Dec 1, 2026, 5:25\u{202f}PM (UTC\u{2212}6)",
            "2026-12-01T23:25:00Z",
        ),
        (
            "Tuesday, December 1, 2026 at 5:25 PM (UTC-6)",
            "2026-12-01T23:25:00Z",
        ),
        (
            "Wednesday, Dec 2, 2026, 12:00 AM (UTC)",
            "2026-12-02T00:00:00Z",
        ),
        (
            "Wednesday, Dec 2, 2026, 12:30 PM (UTC+5:30)",
            "2026-12-02T07:00:00Z",
        ),
        (
            "Monday, January 5, 2026, 14:05:30 (UTC+0)",
            "2026-01-05T14:05:30Z",
        ),
        (
            "2026-12-01T23:25:17.306870558+00:00",
            "2026-12-01T23:25:17.306870558Z",
        ),
    ] {
        assert_eq!(
            parse_user_timestamp(raw),
            Some(expected.parse::<Timestamp>().unwrap()),
            "raw={raw:?}"
        );
    }
    assert_eq!(parse_user_timestamp("not a timestamp"), None);
    for malformed in [
        "Tuesday, Dec 1, 2026, 5:25 PM (UTC+-6)",
        "Tuesday, Dec 1, 2026, 5:25 PM (UTC--99999999)",
        "Tuesday, Dec 1, 2026, 5:25 PM (UTC+5:-30)",
        "Tuesday, Dec 1, 2026, 5:25 PM (UTC+24)",
        "Tuesday, Dec 1, 2026, 5:25 PM (UTC+0:60)",
    ] {
        assert_eq!(
            parse_user_timestamp(malformed),
            None,
            "malformed offset must be rejected: {malformed:?}"
        );
    }
}

#[test]
fn last_assistant_and_parse_messages_read_rewound_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s1.jsonl");
    let before = [
        user_line("<timestamp>2026-12-01T10:00:00Z</timestamp>\n<user_query>\none\n</user_query>"),
        assistant_line(serde_json::json!([{"type": "text", "text": "first answer"}])),
        user_line("<timestamp>2026-12-01T10:01:00Z</timestamp>\n<user_query>\ntwo\n</user_query>"),
        assistant_line(serde_json::json!([{"type": "text", "text": "rewound answer"}])),
    ]
    .join("\n");
    std::fs::write(&path, format!("{before}\n")).unwrap();
    assert_eq!(
        last_assistant_message(&path).as_deref(),
        Some("rewound answer")
    );
    assert_eq!(
        super::super::GrokAdapter.stream_assistant_messages(&before),
        vec!["first answer".to_owned(), "rewound answer".to_owned()]
    );

    // `/rewind` rewrites the transcript shorter at the next turn.
    let after_rewind = [
        user_line("<timestamp>2026-12-01T10:00:00Z</timestamp>\n<user_query>\none\n</user_query>"),
        assistant_line(serde_json::json!([{"type": "text", "text": "first answer"}])),
        user_line(
            "<timestamp>2026-12-01T10:02:00Z</timestamp>\n<user_query>\nreplacement\n</user_query>",
        ),
        assistant_line(serde_json::json!([{"type": "text", "text": "new branch"}])),
    ]
    .join("\n");
    std::fs::write(&path, format!("{after_rewind}\n")).unwrap();
    assert_eq!(last_assistant_message(&path).as_deref(), Some("new branch"));
    assert_eq!(
        parse_messages(&after_rewind)
            .into_iter()
            .map(|msg| msg.text)
            .collect::<Vec<_>>(),
        vec!["one", "first answer", "replacement", "new branch"]
    );

    // Falls back past large trailing tool-only rows outside the bounded tail.
    let padding = serde_json::json!({
        "role": "assistant",
        "message": {
            "content": [{"type": "tool_use", "id": "big", "name": "Read", "input": {"blob": "x".repeat(70_000)}}]
        }
    })
    .to_string();
    std::fs::write(&path, format!("{after_rewind}\n{padding}\n")).unwrap();
    assert_eq!(last_assistant_message(&path).as_deref(), Some("new branch"));
}

#[test]
fn non_conversation_rows_and_control_tags_are_ignored() {
    let lines = [
        r#"{"type":"turn_ended"}"#.to_owned(),
        "not json".to_owned(),
        user_line("<timestamp>2026-12-01T10:00:00Z</timestamp>\n<task-notification>synthetic</task-notification>"),
        user_line("<timestamp>2026-12-01T10:00:01Z</timestamp>\n<user_query>\nreal prompt\n</user_query>"),
    ]
    .join("\n");
    let messages = parse_messages(&lines);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].text, "real prompt");
}
