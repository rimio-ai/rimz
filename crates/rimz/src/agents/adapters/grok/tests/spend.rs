use super::*;
use serde_json::json;

struct TurnFixture<'a> {
    number: u64,
    turn_id: &'a str,
    model: &'a str,
    input: u64,
    cache_read: u64,
    cache_create: u64,
    output: u64,
    ticks: Option<i64>,
}

fn turn_json(turn: TurnFixture<'_>) -> serde_json::Value {
    let mut model_obj = json!({
        "inputTokens": turn.input,
        "outputTokens": turn.output,
        "cachedReadTokens": turn.cache_read,
        "cacheCreationTokens": turn.cache_create,
        "reasoningTokens": 0,
        "totalTokens": turn.input + turn.output,
        "modelCalls": 1
    });
    let mut turn_obj = json!({
        "turnNumber": turn.number,
        "endedAt": "2026-12-01T23:25:17.306870558+00:00",
        "turnId": turn.turn_id,
        "inputTokens": turn.input,
        "outputTokens": turn.output,
        "cachedReadTokens": turn.cache_read,
        "cacheCreationTokens": turn.cache_create,
        "reasoningTokens": 0,
        "totalTokens": turn.input + turn.output,
        "modelCalls": 1,
        "turnCount": 1,
        "primaryModelId": turn.model
    });
    if let Some(ticks) = turn.ticks {
        model_obj["costUsdTicks"] = json!(ticks);
        turn_obj["costUsdTicks"] = json!(ticks);
    }
    turn_obj["modelUsage"] = json!({ turn.model: model_obj });
    turn_obj
}

fn usage_envelope(session_id: &str, turns: Vec<serde_json::Value>) -> String {
    json!({
        "sessionId": session_id,
        "updatedAt": "2026-12-01T23:25:17.306870558+00:00",
        "session": {
            "inputTokens": 28268,
            "outputTokens": 91,
            "cachedReadTokens": 7168,
            "cacheCreationTokens": 0,
            "reasoningTokens": 54,
            "totalTokens": 28359,
            "modelCalls": 2,
            "turnCount": turns.len(),
            "primaryModelId": "grok-4.7"
        },
        "turns": turns
    })
    .to_string()
}

#[test]
fn token_split_subtracts_cached_read_and_cache_creation_and_prices_grok_4_7() {
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("agent-host/sessions/s1");
    std::fs::create_dir_all(&session_dir).unwrap();
    let usage_path = session_dir.join("usage.json");
    let turn = turn_json(TurnFixture {
        number: 1,
        turn_id: "turn-1",
        model: "grok-4.7",
        input: 10_000,
        cache_read: 2_000,
        cache_create: 1_000,
        output: 50,
        ticks: None,
    });
    std::fs::write(&usage_path, usage_envelope("s1", vec![turn])).unwrap();

    let prices = PriceBook::fixture();
    let parsed = parse(&usage_path, None, &prices);
    assert_eq!(parsed.update, SpendUpdate::Replace);
    assert!(parsed.read_error.is_none());
    assert_eq!(parsed.entries.len(), 1);
    let row = &parsed.entries[0];
    assert_eq!(row.input, 7_000);
    assert_eq!(row.cache_read, 2_000);
    assert_eq!(row.cache_write, 1_000);
    assert_eq!(row.output, 50);
    assert_eq!(row.dedup_key.as_deref(), Some("grok:turn-1:grok-4.7"));
    assert_eq!(row.thread_id.as_deref(), Some("s1"));
    let expected = 7_000.0 * 2e-6 + 1_000.0 * 2.5e-6 + 2_000.0 * 5e-7 + 50.0 * 6e-6;
    assert!(
        (row.cost_usd - expected).abs() < 1e-12,
        "got {}",
        row.cost_usd
    );
    assert!(parsed.unknown_models.is_empty());

    let transcript_path = dir
        .path()
        .join("agent-host/projects/work/agent-transcripts/s1/s1.jsonl");
    std::fs::create_dir_all(transcript_path.parent().unwrap()).unwrap();
    std::fs::write(&transcript_path, "").unwrap();
    let via_transcript = parse(&transcript_path, None, &prices);
    assert_eq!(via_transcript.update, SpendUpdate::Replace);
    assert_eq!(via_transcript.entries, parsed.entries);
}

#[test]
fn fork_excludes_parent_turns_and_dedup_key_is_session_free() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("agent-host/sessions");
    let parent_dir = sessions.join("parent-1");
    let fork_dir = sessions.join("fork-1");
    std::fs::create_dir_all(&parent_dir).unwrap();
    std::fs::create_dir_all(&fork_dir).unwrap();

    let t1 = turn_json(TurnFixture {
        number: 1,
        turn_id: "t-parent-1",
        model: "grok-4.7",
        input: 10_000,
        cache_read: 2_000,
        cache_create: 0,
        output: 30,
        ticks: Some(2_000_000_000),
    });
    let t2 = turn_json(TurnFixture {
        number: 2,
        turn_id: "t-fork-2",
        model: "grok-4.7",
        input: 12_000,
        cache_read: 3_000,
        cache_create: 0,
        output: 40,
        ticks: Some(3_000_000_000),
    });
    std::fs::write(
        parent_dir.join("usage.json"),
        usage_envelope("parent-1", vec![t1.clone()]),
    )
    .unwrap();
    std::fs::write(
        fork_dir.join("usage.json"),
        usage_envelope("fork-1", vec![t1, t2]),
    )
    .unwrap();
    std::fs::write(fork_dir.join("grok-fork"), "parent-1").unwrap();

    let prices = PriceBook::fixture();
    let fork_parsed = parse(&fork_dir.join("usage.json"), None, &prices);
    assert_eq!(fork_parsed.update, SpendUpdate::Replace);
    assert_eq!(fork_parsed.entries.len(), 1);
    assert_eq!(
        fork_parsed.entries[0].dedup_key.as_deref(),
        Some("grok:t-fork-2:grok-4.7")
    );
    assert!((fork_parsed.entries[0].cost_usd - 0.3).abs() < 1e-12);
    assert_eq!(
        cost_from_usage(
            &fork_dir,
            &read_usage(&fork_dir).unwrap(),
            "fork-1",
            &prices
        )
        .unwrap()
        .total_cost_usd,
        Some(0.3)
    );

    let parent_parsed = parse(&parent_dir.join("usage.json"), None, &prices);
    std::fs::remove_file(parent_dir.join("usage.json")).unwrap();
    let fork_without_parent = parse(&fork_dir.join("usage.json"), None, &prices);
    assert_eq!(fork_without_parent.entries.len(), 2);
    assert_eq!(
        parent_parsed.entries[0].dedup_key,
        fork_without_parent.entries[0].dedup_key
    );
}

#[test]
fn fork_excludes_copied_parent_turns_without_turn_id() {
    use crate::agents::capabilities::TranscriptCapability as _;
    use crate::agents::turns::TurnOutcome;

    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("agent-host/sessions");
    let parent_dir = sessions.join("parent-idless");
    let fork_dir = sessions.join("fork-idless");
    let fork_tpath = dir
        .path()
        .join("agent-host/projects/work/agent-transcripts/fork-idless/fork-idless.jsonl");
    std::fs::create_dir_all(&parent_dir).unwrap();
    std::fs::create_dir_all(&fork_dir).unwrap();
    std::fs::create_dir_all(fork_tpath.parent().unwrap()).unwrap();
    std::fs::write(&fork_tpath, "").unwrap();

    let mut t1 = turn_json(TurnFixture {
        number: 1,
        turn_id: "",
        model: "grok-4.7",
        input: 10_000,
        cache_read: 2_000,
        cache_create: 0,
        output: 30,
        ticks: Some(2_000_000_000),
    });
    t1.as_object_mut().unwrap().remove("turnId");
    t1["endedAt"] = json!("2026-12-01T23:25:17Z");

    let mut t2 = turn_json(TurnFixture {
        number: 2,
        turn_id: "",
        model: "grok-4.7",
        input: 12_000,
        cache_read: 3_000,
        cache_create: 0,
        output: 40,
        ticks: Some(3_000_000_000),
    });
    t2.as_object_mut().unwrap().remove("turnId");
    t2["endedAt"] = json!("2026-12-01T23:30:34Z");

    std::fs::write(
        parent_dir.join("usage.json"),
        usage_envelope("parent-idless", vec![t1.clone()]),
    )
    .unwrap();
    std::fs::write(
        fork_dir.join("usage.json"),
        usage_envelope("fork-idless", vec![t1, t2]),
    )
    .unwrap();
    std::fs::write(fork_dir.join("grok-fork"), "parent-idless").unwrap();

    let prices = PriceBook::fixture();
    let fork_parsed = parse(&fork_dir.join("usage.json"), None, &prices);
    assert_eq!(fork_parsed.entries.len(), 1);
    assert!((fork_parsed.entries[0].cost_usd - 0.3).abs() < 1e-12);

    let fork_usage = read_usage(&fork_dir).unwrap();
    assert_eq!(
        cost_from_usage(&fork_dir, &fork_usage, "fork-idless", &prices)
            .unwrap()
            .total_cost_usd,
        Some(0.3)
    );
    let usage = session_usage(Some(&fork_dir), &fork_usage, "fork-idless").unwrap();
    assert_eq!(usage.input_tokens, Some(9_000));
    assert_eq!(usage.cache_read_input_tokens, Some(3_000));
    assert_eq!(usage.output_tokens, Some(40));

    let messages = vec![
        TranscriptMessage {
            role: TranscriptRole::User,
            text: "ancestor prompt".to_owned(),
            at: Some("2026-12-01T23:25:00Z".parse().unwrap()),
        },
        TranscriptMessage {
            role: TranscriptRole::Assistant,
            text: "ancestor reply".to_owned(),
            at: None,
        },
        TranscriptMessage {
            role: TranscriptRole::User,
            text: "fork prompt".to_owned(),
            at: Some("2026-12-01T23:30:00Z".parse().unwrap()),
        },
        TranscriptMessage {
            role: TranscriptRole::Assistant,
            text: "fork reply".to_owned(),
            at: None,
        },
    ];
    let turns = super::super::GrokAdapter.session_turns(
        &fork_tpath,
        &messages,
        &fork_parsed.entries,
        "fork-idless",
        false,
        &prices,
    );
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].cost_usd, None);
    assert_eq!(turns[0].fresh_input, 0);
    assert_eq!(turns[0].outcome, TurnOutcome::Done);
    assert_eq!(turns[1].cost_usd, Some(0.3));
    assert_eq!(turns[1].fresh_input, 9_000);
    assert_eq!(turns[1].outcome, TurnOutcome::Done);

    std::fs::remove_file(parent_dir.join("usage.json")).unwrap();
    let without_parent = parse(&fork_dir.join("usage.json"), None, &prices);
    assert_eq!(without_parent.entries.len(), 2);
}

#[test]
fn subagent_compact_zero_and_incomplete_turns_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let agent_host = dir.path().join("agent-host");
    let session_dir = agent_host.join("sessions/s1");
    std::fs::create_dir_all(&session_dir).unwrap();
    let usage_path = session_dir.join("usage.json");

    let valid = turn_json(TurnFixture {
        number: 1,
        turn_id: "t1",
        model: "grok-4.7",
        input: 1_000,
        cache_read: 200,
        cache_create: 0,
        output: 10,
        ticks: Some(1_000_000_000),
    });
    let compact_zero = json!({
        "turnNumber": 2,
        "endedAt": "2026-12-01T23:28:15Z",
        "turnId": "t-compact",
        "inputTokens": 0,
        "outputTokens": 0,
        "cachedReadTokens": 0,
        "cacheCreationTokens": 0,
        "reasoningTokens": 0,
        "totalTokens": 0,
        "modelCalls": 0,
        "turnCount": 1
    });
    let mut incomplete = turn_json(TurnFixture {
        number: 3,
        turn_id: "t-inc",
        model: "grok-4.7",
        input: 500,
        cache_read: 0,
        cache_create: 0,
        output: 10,
        ticks: Some(500_000_000),
    });
    incomplete["usageIsIncomplete"] = json!(true);
    let mut partial = turn_json(TurnFixture {
        number: 4,
        turn_id: "t-partial",
        model: "grok-4.7",
        input: 500,
        cache_read: 0,
        cache_create: 0,
        output: 10,
        ticks: Some(9_990_000_000),
    });
    partial["costIsPartial"] = json!(true);

    std::fs::write(
        &usage_path,
        usage_envelope("s1", vec![valid, compact_zero, incomplete, partial]),
    )
    .unwrap();

    let prices = PriceBook::fixture();
    let parsed = parse(&usage_path, None, &prices);
    assert_eq!(parsed.entries.len(), 2);
    assert_eq!(
        parsed.entries[0].dedup_key.as_deref(),
        Some("grok:t1:grok-4.7")
    );
    assert!((parsed.entries[0].cost_usd - 0.1).abs() < 1e-12);
    assert_eq!(
        parsed.entries[1].dedup_key.as_deref(),
        Some("grok:t-partial:grok-4.7")
    );
    let expected_partial = 500.0 * 2e-6 + 10.0 * 6e-6;
    assert!((parsed.entries[1].cost_usd - expected_partial).abs() < 1e-12);

    std::fs::create_dir_all(agent_host.join("grok-task-depths")).unwrap();
    std::fs::write(agent_host.join("grok-task-depths/s1"), "1").unwrap();
    let child = parse(&usage_path, None, &prices);
    assert!(child.entries.is_empty());
    assert_eq!(child.update, SpendUpdate::Replace);
    assert!(
        cost_from_usage(
            &session_dir,
            &read_usage(&session_dir).unwrap(),
            "s1",
            &prices
        )
        .is_none()
    );
}

#[test]
fn unknown_models_record_zero_cost_and_session_usage_avoids_double_counting() {
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("agent-host/sessions/s1");
    std::fs::create_dir_all(&session_dir).unwrap();
    let usage_path = session_dir.join("usage.json");
    let turn = turn_json(TurnFixture {
        number: 1,
        turn_id: "t1",
        model: "grok-9-unlisted",
        input: 1_000,
        cache_read: 100,
        cache_create: 50,
        output: 20,
        ticks: None,
    });
    std::fs::write(&usage_path, usage_envelope("s1", vec![turn])).unwrap();

    let parsed = parse(&usage_path, None, &PriceBook::fixture());
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].cost_usd, 0.0);
    assert!(parsed.unknown_models.contains_key("grok-9-unlisted"));

    let usage = read_usage(&session_dir).unwrap();
    let su = session_usage(Some(&session_dir), &usage, "s1").unwrap();
    assert_eq!(su.input_tokens, Some(21_100));
    assert_eq!(su.cache_read_input_tokens, Some(7_168));
    assert_eq!(su.cache_creation_input_tokens, None);
    assert_eq!(su.output_tokens, Some(37));
    assert_eq!(su.thinking_tokens, Some(54));
    assert_eq!(su.displayed_input_tokens(), 21_100);
    assert_eq!(su.displayed_output_tokens(), 91);

    let mut no_session = usage;
    no_session.session = None;
    let from_turns = session_usage(Some(&session_dir), &no_session, "s1").unwrap();
    assert_eq!(from_turns.input_tokens, Some(850));
    assert_eq!(from_turns.cache_read_input_tokens, Some(100));
    assert_eq!(from_turns.cache_creation_input_tokens, Some(50));
    assert_eq!(from_turns.output_tokens, Some(20));
    assert_eq!(from_turns.thinking_tokens, None);
}

#[test]
fn partial_model_usage_rows_are_priced_via_price_book() {
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("agent-host/sessions/s1");
    std::fs::create_dir_all(&session_dir).unwrap();
    let usage_path = session_dir.join("usage.json");

    let mut single = turn_json(TurnFixture {
        number: 1,
        turn_id: "t-single-partial",
        model: "grok-4.7",
        input: 1_000,
        cache_read: 200,
        cache_create: 0,
        output: 20,
        ticks: Some(9_990_000_000),
    });
    single["costIsPartial"] = json!(true);
    single["modelUsage"]["grok-4.7"]["costIsPartial"] = json!(true);

    let multi = json!({
        "turnNumber": 2,
        "endedAt": "2026-12-01T23:26:00Z",
        "turnId": "t-multi-partial",
        "inputTokens": 3_000,
        "outputTokens": 50,
        "cachedReadTokens": 0,
        "cacheCreationTokens": 0,
        "reasoningTokens": 0,
        "totalTokens": 3_050,
        "modelCalls": 2,
        "turnCount": 1,
        "primaryModelId": "grok-4.7",
        "costUsdTicks": 9_990_000_000_i64,
        "costIsPartial": true,
        "modelUsage": {
            "grok-4.7": {
                "inputTokens": 1_000,
                "outputTokens": 20,
                "cachedReadTokens": 0,
                "cacheCreationTokens": 0,
                "reasoningTokens": 0,
                "totalTokens": 1_020,
                "modelCalls": 1,
                "costUsdTicks": 1_000_000_000_i64,
                "costIsPartial": true
            },
            "grok-4.5": {
                "inputTokens": 2_000,
                "outputTokens": 30,
                "cachedReadTokens": 0,
                "cacheCreationTokens": 0,
                "reasoningTokens": 0,
                "totalTokens": 2_030,
                "modelCalls": 1,
                "costIsPartial": true
            }
        }
    });

    std::fs::write(&usage_path, usage_envelope("s1", vec![single, multi])).unwrap();
    let prices = PriceBook::fixture();
    let parsed = parse(&usage_path, None, &prices);
    assert_eq!(parsed.entries.len(), 3, "entries={:?}", parsed.entries);
    let expected_single = 800.0 * 2e-6 + 200.0 * 5e-7 + 20.0 * 6e-6;
    assert!((parsed.entries[0].cost_usd - expected_single).abs() < 1e-12);
    assert_eq!(parsed.entries[0].input, 800);
    assert_eq!(parsed.entries[0].cache_read, 200);
    assert!(parsed.entries[1].cost_usd > 0.0);
    assert!(parsed.entries[2].cost_usd > 0.0);
}

#[test]
fn missing_turn_id_scopes_fallback_dedup_key_to_session() {
    let dir = tempfile::tempdir().unwrap();
    let prices = PriceBook::fixture();
    let mut keys = Vec::new();
    for sid in ["s1", "s2"] {
        let sdir = dir.path().join(format!("agent-host/sessions/{sid}"));
        std::fs::create_dir_all(&sdir).unwrap();
        let mut turn = turn_json(TurnFixture {
            number: 1,
            turn_id: "",
            model: "grok-4.7",
            input: 1_000,
            cache_read: 0,
            cache_create: 0,
            output: 10,
            ticks: Some(1_000_000_000),
        });
        turn.as_object_mut().unwrap().remove("turnId");
        let path = sdir.join("usage.json");
        std::fs::write(&path, usage_envelope(sid, vec![turn])).unwrap();
        let parsed = parse(&path, None, &prices);
        assert_eq!(parsed.entries.len(), 1);
        keys.push(parsed.entries[0].dedup_key.clone());
    }
    assert_eq!(keys[0].as_deref(), Some("grok:s1:turn-1:grok-4.7"));
    assert_eq!(keys[1].as_deref(), Some("grok:s2:turn-1:grok-4.7"));
    assert_ne!(keys[0], keys[1]);
}

#[test]
fn undecodable_value_under_an_unnamed_key_leaves_the_usage_readable() {
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("agent-host/sessions/s1");
    std::fs::create_dir_all(&session_dir).unwrap();
    let usage_path = session_dir.join("usage.json");
    let turn = turn_json(TurnFixture {
        number: 1,
        turn_id: "t1",
        model: "grok-4.7",
        input: 1_000,
        cache_read: 0,
        cache_create: 0,
        output: 10,
        ticks: None,
    });

    for object in ["/session", "/turns/0", "/turns/0/modelUsage/grok-4.7"] {
        let mut usage: serde_json::Value =
            serde_json::from_str(&usage_envelope("s1", vec![turn.clone()])).unwrap();
        usage.pointer_mut(object).unwrap()["laterKey"] = json!("LONE_SURROGATE");
        let text = usage.to_string().replace("LONE_SURROGATE", r"\ud800");
        std::fs::write(&usage_path, text).unwrap();

        let parsed = parse(&usage_path, None, &PriceBook::fixture());
        assert_eq!(parsed.update, SpendUpdate::Replace, "{object}");
        assert_eq!(parsed.entries.len(), 1, "{object}");
    }
}

#[test]
fn mid_rewrite_malformed_or_whitespace_usage_preserves_cached_entries() {
    let dir = tempfile::tempdir().unwrap();
    let sdir = dir.path().join("agent-host/sessions/s1");
    std::fs::create_dir_all(&sdir).unwrap();
    let usage_path = sdir.join("usage.json");
    let prices = PriceBook::fixture();

    let t1 = turn_json(TurnFixture {
        number: 1,
        turn_id: "t1",
        model: "grok-4.7",
        input: 10_000,
        cache_read: 2_000,
        cache_create: 0,
        output: 40,
        ticks: Some(2_000_000_000),
    });
    let t2 = turn_json(TurnFixture {
        number: 2,
        turn_id: "t2",
        model: "grok-4.7",
        input: 5_000,
        cache_read: 0,
        cache_create: 0,
        output: 20,
        ticks: Some(1_000_000_000),
    });
    std::fs::write(&usage_path, usage_envelope("s1", vec![t1.clone(), t2])).unwrap();
    let initial = parse(&usage_path, None, &prices);
    assert_eq!(initial.update, SpendUpdate::Replace);
    assert_eq!(initial.entries.len(), 2);
    assert!(initial.cursor.anchor.is_some());

    std::fs::write(&usage_path, r#"{"sessionId":"s1","turns":[{"#).unwrap();
    let stalled = parse(&usage_path, Some(&initial.cursor), &prices);
    assert_eq!(stalled.update, SpendUpdate::Extend);
    assert!(stalled.entries.is_empty());
    assert_eq!(stalled.cursor, initial.cursor);

    std::fs::write(&usage_path, "   \n").unwrap();
    let ws_stalled = parse(&usage_path, Some(&initial.cursor), &prices);
    assert_eq!(ws_stalled.update, SpendUpdate::Extend);
    assert!(ws_stalled.entries.is_empty());
    assert_eq!(ws_stalled.cursor, initial.cursor);

    let cold_empty = parse(&usage_path, None, &prices);
    assert_eq!(cold_empty.update, SpendUpdate::Replace);
    assert!(cold_empty.entries.is_empty());
    assert!(cold_empty.read_error.is_none());

    std::fs::write(&usage_path, usage_envelope("s1", vec![t1])).unwrap();
    let replaced = parse(&usage_path, Some(&initial.cursor), &prices);
    assert_eq!(replaced.update, SpendUpdate::Replace);
    assert_eq!(replaced.entries.len(), 1);
    assert!(replaced.cursor.anchor.is_some());
}

#[test]
fn session_turns_pairs_grok_turns_across_same_minute_overlap_subagent_rewind_and_fork() {
    use crate::agents::capabilities::TranscriptCapability;
    use crate::agents::turns::TurnOutcome;
    use crate::agents::{TranscriptMessage, TranscriptRole};

    let prices = PriceBook::fixture();
    let adapter = super::super::GrokAdapter;
    let ts = |iso: &str| iso.parse::<jiff::Timestamp>().unwrap();
    let user = |iso: &str, text: &str| TranscriptMessage {
        role: TranscriptRole::User,
        at: Some(ts(iso)),
        text: text.to_owned(),
    };
    let assistant = |text: &str| TranscriptMessage {
        role: TranscriptRole::Assistant,
        at: None,
        text: text.to_owned(),
    };

    {
        let dir = tempfile::tempdir().unwrap();
        let tpath = dir
            .path()
            .join("agent-host/projects/work/agent-transcripts/sa/sa.jsonl");
        let sdir = dir.path().join("agent-host/sessions/sa");
        std::fs::create_dir_all(tpath.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&sdir).unwrap();
        std::fs::write(&tpath, "").unwrap();
        let mut t1 = turn_json(TurnFixture {
            number: 1,
            turn_id: "t1",
            model: "grok-4.7",
            input: 13_789,
            cache_read: 2_560,
            cache_create: 0,
            output: 27,
            ticks: Some(1_000_000_000),
        });
        t1["endedAt"] = json!("2026-12-01T23:25:17Z");
        let mut t2 = turn_json(TurnFixture {
            number: 2,
            turn_id: "t2",
            model: "grok-4.7",
            input: 27_816,
            cache_read: 27_520,
            cache_create: 0,
            output: 67,
            ticks: Some(2_000_000_000),
        });
        t2["endedAt"] = json!("2026-12-01T23:25:43Z");
        std::fs::write(sdir.join("usage.json"), usage_envelope("sa", vec![t1, t2])).unwrap();

        let messages = vec![
            user("2026-12-01T23:25:00Z", "prompt 1"),
            assistant("answer 1"),
            user("2026-12-01T23:25:00Z", "prompt 2"),
            assistant("answer 2"),
        ];
        let spend = parse(&tpath, None, &prices);
        let turns = adapter.session_turns(&tpath, &messages, &spend.entries, "sa", false, &prices);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].fresh_input, 13_789 - 2_560);
        assert_eq!(turns[0].cache_read, 2_560);
        assert_eq!(turns[0].output, 27);
        assert_eq!(turns[0].cost_usd, Some(0.1));
        assert_eq!(turns[0].outcome, TurnOutcome::Done);
        assert_eq!(turns[1].fresh_input, 27_816 - 27_520);
        assert_eq!(turns[1].cache_read, 27_520);
        assert_eq!(turns[1].output, 67);
        assert_eq!(turns[1].cost_usd, Some(0.2));
        assert_eq!(turns[1].outcome, TurnOutcome::Done);
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let tpath = dir
            .path()
            .join("agent-host/projects/work/agent-transcripts/sb/sb.jsonl");
        let sdir = dir.path().join("agent-host/sessions/sb");
        std::fs::create_dir_all(tpath.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&sdir).unwrap();
        std::fs::write(&tpath, "").unwrap();
        let mut t1 = turn_json(TurnFixture {
            number: 1,
            turn_id: "t1",
            model: "grok-4.7",
            input: 1_000,
            cache_read: 0,
            cache_create: 0,
            output: 10,
            ticks: Some(1_000_000_000),
        });
        t1["endedAt"] = json!("2026-12-01T10:01:10Z");
        let mut t2 = turn_json(TurnFixture {
            number: 2,
            turn_id: "t2",
            model: "grok-4.7",
            input: 2_000,
            cache_read: 0,
            cache_create: 0,
            output: 20,
            ticks: Some(2_000_000_000),
        });
        t2["endedAt"] = json!("2026-12-01T10:01:35Z");
        std::fs::write(sdir.join("usage.json"), usage_envelope("sb", vec![t1, t2])).unwrap();

        let messages = vec![
            user("2026-12-01T10:00:00Z", "first"),
            assistant("done 1"),
            user("2026-12-01T10:01:00Z", "second"),
            assistant("done 2"),
        ];
        let spend = parse(&tpath, None, &prices);
        let turns = adapter.session_turns(&tpath, &messages, &spend.entries, "sb", false, &prices);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].fresh_input, 1_000);
        assert_eq!(turns[0].ended_at, Some(ts("2026-12-01T10:01:10Z")));
        assert_eq!(turns[1].fresh_input, 2_000);
        assert_eq!(turns[1].ended_at, Some(ts("2026-12-01T10:01:35Z")));
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let tpath = dir
            .path()
            .join("agent-host/projects/work/agent-transcripts/sc/sc.jsonl");
        let sdir = dir.path().join("agent-host/sessions/sc");
        std::fs::create_dir_all(tpath.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&sdir).unwrap();
        std::fs::write(&tpath, "").unwrap();
        let mut t1 = turn_json(TurnFixture {
            number: 1,
            turn_id: "root-1",
            model: "grok-4.7",
            input: 1_000,
            cache_read: 0,
            cache_create: 0,
            output: 10,
            ticks: Some(1_000_000_000),
        });
        t1["endedAt"] = json!("2026-12-01T23:25:17Z");
        let mut child = turn_json(TurnFixture {
            number: 2,
            turn_id: "usage:child-1:56:0:1796167605954",
            model: "grok-4.7",
            input: 3_000,
            cache_read: 1_000,
            cache_create: 0,
            output: 30,
            ticks: Some(3_000_000_000),
        });
        child["endedAt"] = json!("2026-12-01T23:26:45Z");
        let mut t2 = turn_json(TurnFixture {
            number: 2,
            turn_id: "root-2",
            model: "grok-4.7",
            input: 4_000,
            cache_read: 1_000,
            cache_create: 0,
            output: 40,
            ticks: Some(4_000_000_000),
        });
        t2["endedAt"] = json!("2026-12-01T23:26:47Z");
        std::fs::write(
            sdir.join("usage.json"),
            usage_envelope("sc", vec![t1, child, t2]),
        )
        .unwrap();

        let messages = vec![
            user("2026-12-01T23:25:00Z", "p1"),
            assistant("a1"),
            user("2026-12-01T23:26:00Z", "p2"),
            assistant("a2"),
        ];
        let spend = parse(&tpath, None, &prices);
        let turns = adapter.session_turns(&tpath, &messages, &spend.entries, "sc", false, &prices);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].fresh_input, 1_000);
        assert_eq!(turns[0].api_calls, 1);
        assert_eq!(turns[1].fresh_input, 2_000 + 3_000);
        assert_eq!(turns[1].cache_read, 2_000);
        assert_eq!(turns[1].output, 70);
        assert!((turns[1].cost_usd.unwrap() - 0.7).abs() < 1e-12);
        assert_eq!(turns[1].api_calls, 2);
        assert_eq!(turns[1].ended_at, Some(ts("2026-12-01T23:26:47Z")));
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let tpath = dir
            .path()
            .join("agent-host/projects/work/agent-transcripts/sd/sd.jsonl");
        let sdir = dir.path().join("agent-host/sessions/sd");
        std::fs::create_dir_all(tpath.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&sdir).unwrap();
        std::fs::write(&tpath, "").unwrap();
        let mut t1 = turn_json(TurnFixture {
            number: 1,
            turn_id: "t1",
            model: "grok-4.7",
            input: 13_789,
            cache_read: 2_560,
            cache_create: 0,
            output: 27,
            ticks: Some(1_000_000_000),
        });
        t1["endedAt"] = json!("2026-12-01T23:25:17Z");
        let mut t2_rewound = turn_json(TurnFixture {
            number: 2,
            turn_id: "t2-rewound",
            model: "grok-4.7",
            input: 27_816,
            cache_read: 27_520,
            cache_create: 0,
            output: 67,
            ticks: Some(2_000_000_000),
        });
        t2_rewound["endedAt"] = json!("2026-12-01T23:25:43Z");
        let compact = json!({
            "turnNumber": 3,
            "endedAt": "2026-12-01T23:28:15Z",
            "turnId": "t3-compact",
            "inputTokens": 0,
            "outputTokens": 0,
            "cachedReadTokens": 0,
            "cacheCreationTokens": 0,
            "totalTokens": 0,
            "modelCalls": 0,
            "turnCount": 1
        });
        let mut t4 = turn_json(TurnFixture {
            number: 4,
            turn_id: "t4-postrewind",
            model: "grok-4.7",
            input: 13_868,
            cache_read: 13_824,
            cache_create: 0,
            output: 26,
            ticks: Some(4_000_000_000),
        });
        t4["endedAt"] = json!("2026-12-01T23:29:18Z");
        std::fs::write(
            sdir.join("usage.json"),
            usage_envelope("sd", vec![t1, t2_rewound, compact, t4]),
        )
        .unwrap();

        let messages = vec![
            user("2026-12-01T23:25:00Z", "kept prompt"),
            assistant("kept answer"),
            user("2026-12-01T23:29:00Z", "post-rewind prompt"),
            assistant("post-rewind answer"),
        ];
        let spend = parse(&tpath, None, &prices);
        let turns = adapter.session_turns(&tpath, &messages, &spend.entries, "sd", false, &prices);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].fresh_input, 13_789 - 2_560);
        assert_eq!(turns[0].cost_usd, Some(0.1));
        assert_eq!(turns[1].fresh_input, 13_868 - 13_824);
        assert_eq!(turns[1].cache_read, 13_824);
        assert_eq!(turns[1].output, 26);
        assert_eq!(turns[1].cost_usd, Some(0.4));
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let parent_dir = dir.path().join("agent-host/sessions/parent-f");
        let fork_dir = dir.path().join("agent-host/sessions/fork-f");
        let fork_tpath = dir
            .path()
            .join("agent-host/projects/work/agent-transcripts/fork-f/fork-f.jsonl");
        std::fs::create_dir_all(&parent_dir).unwrap();
        std::fs::create_dir_all(&fork_dir).unwrap();
        std::fs::create_dir_all(fork_tpath.parent().unwrap()).unwrap();
        std::fs::write(&fork_tpath, "").unwrap();
        let mut t1 = turn_json(TurnFixture {
            number: 1,
            turn_id: "t-ancestor",
            model: "grok-4.7",
            input: 10_000,
            cache_read: 2_000,
            cache_create: 0,
            output: 20,
            ticks: Some(1_000_000_000),
        });
        t1["endedAt"] = json!("2026-12-01T23:25:17Z");
        let mut t2 = turn_json(TurnFixture {
            number: 2,
            turn_id: "t-fork-own",
            model: "grok-4.7",
            input: 13_946,
            cache_read: 2_560,
            cache_create: 0,
            output: 28,
            ticks: Some(3_000_000_000),
        });
        t2["endedAt"] = json!("2026-12-01T23:30:34Z");
        std::fs::write(
            parent_dir.join("usage.json"),
            usage_envelope("parent-f", vec![t1.clone()]),
        )
        .unwrap();
        std::fs::write(
            fork_dir.join("usage.json"),
            usage_envelope("fork-f", vec![t1, t2]),
        )
        .unwrap();
        std::fs::write(fork_dir.join("grok-fork"), "parent-f").unwrap();

        let messages = vec![
            user("2026-12-01T23:25:00Z", "ancestor prompt"),
            assistant("ancestor reply"),
            user("2026-12-01T23:30:00Z", "fork prompt"),
            assistant("fork reply"),
            user("2026-12-01T23:31:00Z", "still running"),
        ];
        let spend = parse(&fork_tpath, None, &prices);
        let turns = adapter.session_turns(
            &fork_tpath,
            &messages,
            &spend.entries,
            "fork-f",
            true,
            &prices,
        );
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[0].fresh_input, 0);
        assert_eq!(turns[0].cost_usd, None);
        assert_eq!(turns[0].api_calls, 0);
        assert_eq!(turns[0].outcome, TurnOutcome::Done);
        assert_eq!(turns[1].fresh_input, 13_946 - 2_560);
        assert_eq!(turns[1].cache_read, 2_560);
        assert_eq!(turns[1].output, 28);
        assert_eq!(turns[1].cost_usd, Some(0.3));
        assert_eq!(turns[1].outcome, TurnOutcome::Done);
        assert_eq!(turns[2].fresh_input, 0);
        assert_eq!(turns[2].cost_usd, None);
        assert_eq!(turns[2].outcome, TurnOutcome::Open);
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let tpath = dir
            .path()
            .join("agent-host/projects/work/agent-transcripts/smissing/smissing.jsonl");
        std::fs::create_dir_all(tpath.parent().unwrap()).unwrap();
        std::fs::write(&tpath, "").unwrap();
        let messages = vec![
            user("2026-12-01T23:25:00Z", "first"),
            assistant("reply"),
            user("2026-12-01T23:26:00Z", "open"),
        ];
        let missing_turns =
            adapter.session_turns(&tpath, &messages, &[], "smissing", true, &prices);
        assert_eq!(missing_turns.len(), 2);
        assert_eq!(missing_turns[0].outcome, TurnOutcome::Done);
        assert_eq!(missing_turns[0].fresh_input, 0);
        assert_eq!(missing_turns[0].cost_usd, None);
        assert_eq!(missing_turns[1].outcome, TurnOutcome::Open);

        let sdir = dir.path().join("agent-host/sessions/smissing");
        let depths = dir.path().join("agent-host/grok-task-depths");
        std::fs::create_dir_all(&sdir).unwrap();
        std::fs::create_dir_all(&depths).unwrap();
        let turn = turn_json(TurnFixture {
            number: 1,
            turn_id: "t-child",
            model: "grok-4.7",
            input: 5_000,
            cache_read: 0,
            cache_create: 0,
            output: 20,
            ticks: Some(1_000_000_000),
        });
        std::fs::write(
            sdir.join("usage.json"),
            usage_envelope("smissing", vec![turn]),
        )
        .unwrap();
        std::fs::write(depths.join("smissing"), "1").unwrap();
        let child_turns = adapter.session_turns(&tpath, &messages, &[], "smissing", true, &prices);
        assert_eq!(child_turns.len(), 2);
        assert_eq!(child_turns[0].fresh_input, 0);
        assert_eq!(child_turns[0].cost_usd, None);
        assert_eq!(child_turns[0].outcome, TurnOutcome::Done);
    }
}

#[test]
fn blank_session_id_falls_back_through_hint_then_directory_for_parse_and_session_turns() {
    use crate::agents::capabilities::{SpendingCapability, TranscriptCapability};

    let dir = tempfile::tempdir().unwrap();
    let agent_host = dir.path().join("agent-host");
    let session_dir = agent_host.join("sessions/dir-id");
    let depths_dir = agent_host.join("grok-task-depths");
    std::fs::create_dir_all(&session_dir).unwrap();
    std::fs::create_dir_all(&depths_dir).unwrap();

    let mut turn = turn_json(TurnFixture {
        number: 1,
        turn_id: "",
        model: "grok-4.7",
        input: 1_000,
        cache_read: 0,
        cache_create: 0,
        output: 20,
        ticks: Some(1_000_000_000),
    });
    turn.as_object_mut().unwrap().remove("turnId");
    turn["endedAt"] = json!("2026-12-01T23:25:17Z");

    let usage_path = session_dir.join("usage.json");
    std::fs::write(&usage_path, usage_envelope("   ", vec![turn.clone()])).unwrap();

    let prices = PriceBook::fixture();
    let adapter = super::super::GrokAdapter;
    let parsed = adapter.parse_spend(&usage_path, None, &prices);
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].thread_id.as_deref(), Some("dir-id"));
    assert_eq!(
        parsed.entries[0].dedup_key.as_deref(),
        Some("grok:dir-id:turn-1:grok-4.7")
    );

    let messages = vec![
        TranscriptMessage {
            role: TranscriptRole::User,
            at: Some("2026-12-01T23:25:00Z".parse().unwrap()),
            text: "hello".to_owned(),
        },
        TranscriptMessage {
            role: TranscriptRole::Assistant,
            at: None,
            text: "world".to_owned(),
        },
    ];

    std::fs::write(depths_dir.join("dir-id"), "1").unwrap();
    assert!(
        adapter
            .parse_spend(&usage_path, None, &prices)
            .entries
            .is_empty()
    );

    let with_hint = adapter.session_turns(&usage_path, &messages, &[], "hint-id", false, &prices);
    assert_eq!(with_hint.len(), 1);
    assert_eq!(with_hint[0].fresh_input, 1_000);
    assert_eq!(with_hint[0].cost_usd, Some(0.1));

    let without_hint = adapter.session_turns(&usage_path, &messages, &[], "   ", false, &prices);
    assert_eq!(without_hint.len(), 1);
    assert_eq!(without_hint[0].fresh_input, 0);
    assert_eq!(without_hint[0].cost_usd, None);

    std::fs::write(&usage_path, usage_envelope("  file-id  ", vec![turn])).unwrap();
    let parsed_file_id = adapter.parse_spend(&usage_path, None, &prices);
    assert_eq!(parsed_file_id.entries.len(), 1);
    assert_eq!(
        parsed_file_id.entries[0].thread_id.as_deref(),
        Some("file-id")
    );

    std::fs::write(depths_dir.join("file-id"), "1").unwrap();
    let file_id_beats_hint =
        adapter.session_turns(&usage_path, &messages, &[], "hint-id", false, &prices);
    assert_eq!(file_id_beats_hint.len(), 1);
    assert_eq!(file_id_beats_hint[0].fresh_input, 0);
    assert_eq!(file_id_beats_hint[0].cost_usd, None);
}
