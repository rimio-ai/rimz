use super::*;
use crate::agents::context::record::AgentContextRecord;
use crate::agents::{
    AgentTokenUsage, FieldPatch, LocalContextRefreshCtx, LocalSpendFold, RefreshTrigger,
};
use std::io::Write as _;

fn post_compaction_patch(content: &str) -> FieldPatch<u64> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    std::fs::write(&path, content).unwrap();
    match refresh(&path, None, None)
        .unwrap()
        .context
        .post_compaction_estimate
    {
        FieldPatch::Keep => FieldPatch::Keep,
        FieldPatch::Clear => FieldPatch::Clear,
        FieldPatch::Set(reading) => {
            assert!(reading.is_estimate());
            FieldPatch::Set(reading.occupancy_tokens().expect("token estimate"))
        }
    }
}

#[test]
fn post_compaction_boundary_beyond_64_kib_sets_the_estimate() {
    let boundary =
        json!({ "subtype": "compact_boundary", "compactMetadata": {"postTokens": 14_786} });
    let record = format!("{}\n", json!({ "content": "x".repeat(1000) }));
    let suffix = format!(
        "{}{}",
        record.repeat(114_495 / record.len()),
        "\n".repeat(114_495 % record.len())
    );
    assert_eq!(suffix.len(), 114_495);
    assert_eq!(
        post_compaction_patch(&format!("{boundary}\n{suffix}")),
        FieldPatch::Set(14_786)
    );
}

#[test]
fn post_compaction_usage_after_the_boundary_clears_the_estimate() {
    let boundary =
        json!({ "subtype": "compact_boundary", "compactMetadata": {"postTokens": 14_786} });
    assert_eq!(
        post_compaction_patch(&format!(
            "{boundary}\n{}\n",
            usage_line("next", 10, 5, 0, 0)
        )),
        FieldPatch::Clear
    );
}

#[test]
fn post_compaction_boundary_without_a_size_clears_the_estimate() {
    assert_eq!(
        post_compaction_patch("{\"subtype\":\"compact_boundary\"}\n"),
        FieldPatch::Clear
    );
}

#[test]
fn post_compaction_whole_file_without_usage_clears_the_estimate() {
    assert_eq!(
        post_compaction_patch("{\"type\":\"user\"}\n"),
        FieldPatch::Clear
    );
}

#[test]
fn post_compaction_bounded_tail_without_usage_keeps_the_estimate() {
    let boundary =
        json!({ "subtype": "compact_boundary", "compactMetadata": {"postTokens": 14_786} });
    assert_eq!(
        post_compaction_patch(&format!(
            "{boundary}\n{}",
            "{\"tool\":true}\n".repeat(100_000)
        )),
        FieldPatch::Keep
    );
}

#[test]
fn post_compaction_local_refresh_persists_set_keep_and_clear_without_measuring_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let boundary =
        json!({ "subtype": "compact_boundary", "compactMetadata": {"postTokens": 14_786} });
    let mut record = AgentContextRecord::new("claude", "session-1", Default::default());
    let sidecar = dir.path().join("context.json");
    for (content, expected) in [
        (format!("{boundary}\n"), Some(14_786)),
        ("{\"tool\":true}\n".repeat(100_000), Some(14_786)),
        ("{\"type\":\"user\"}\n".to_owned(), None),
    ] {
        std::fs::write(&path, content).unwrap();
        record.apply_local_refresh(
            ClaudeAdapter.spec(),
            refresh(&path, None, None).unwrap(),
            Timestamp::UNIX_EPOCH,
        );
        std::fs::write(&sidecar, serde_json::to_vec(&record).unwrap()).unwrap();
        let stored: AgentContextRecord =
            serde_json::from_slice(&std::fs::read(&sidecar).unwrap()).unwrap();
        assert_eq!(
            stored
                .context
                .post_compaction_estimate_reading()
                .and_then(|reading| reading.occupancy_tokens()),
            expected
        );
        assert_eq!(
            stored
                .context
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.reading())
                .and_then(|reading| reading.occupancy_tokens()),
            None
        );
    }
    assert!(
        serde_json::to_value(&record.context)
            .unwrap()
            .get("post_compaction_tokens")
            .is_none()
    );
}

#[test]
fn post_compaction_local_refresh_writes_estimate_reading_without_legacy_key_and_decodes_legacy() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let boundary =
        json!({ "subtype": "compact_boundary", "compactMetadata": {"postTokens": 14_786} });
    std::fs::write(&path, format!("{boundary}\n")).unwrap();
    let mut record = AgentContextRecord::new("claude", "session-1", Default::default());
    record.apply_local_refresh(
        ClaudeAdapter.spec(),
        refresh(&path, None, None).unwrap(),
        Timestamp::UNIX_EPOCH,
    );
    let serialized = serde_json::to_value(&record.context).unwrap();
    assert!(
        serialized.get("post_compaction_tokens").is_none(),
        "new writes must not emit legacy post_compaction_tokens key: {serialized}"
    );
    let stored: crate::agents::AgentContext = serde_json::from_value(serialized).unwrap();
    let estimate = stored
        .post_compaction_estimate_reading()
        .expect("estimate reading round-trips");
    assert!(estimate.is_estimate());
    assert_eq!(estimate.occupancy_tokens(), Some(14_786));

    let legacy: crate::agents::AgentContext = serde_json::from_value(json!({
        "source": "claude",
        "observed_at": "2026-06-04T03:00:00Z",
        "post_compaction_tokens": 14_786,
        "tokens": { "context_window_size": 1_000_000 }
    }))
    .unwrap();
    let legacy_estimate = legacy
        .post_compaction_estimate_reading()
        .expect("legacy post_compaction_tokens still decodes");
    assert!(legacy_estimate.is_estimate());
    assert_eq!(legacy_estimate.occupancy_tokens(), Some(14_786));
}

#[test]
fn newest_main_chain_cache_write_sets_retention() {
    use crate::agents::context::CacheWriteRetention::{FiveMinutes, OneHour, Unsplit};
    let actual: Vec<_> = [
        (Some((0, 100)), OneHour),
        (Some((100, 0)), FiveMinutes),
        (Some((50, 50)), FiveMinutes),
        (None, Unsplit),
    ]
    .into_iter()
    .map(|(split, _)| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut write: Value = serde_json::from_str(&usage_line("write", 10, 5, 100, 0)).unwrap();
        if let Some((five, hour)) = split {
            write["message"]["usage"]["cache_creation"] = json!({
                "ephemeral_5m_input_tokens": five, "ephemeral_1h_input_tokens": hour,
            });
        }
        let mut sidechain = write.clone();
        sidechain["isSidechain"] = json!(true);
        sidechain["message"]["usage"]
            .as_object_mut()
            .unwrap()
            .remove("cache_creation");
        let advisor = usage_block_with_advisor_line("advisor", "msg-advisor", 0, 1, 0, 20);
        std::fs::write(
            &path,
            format!(
                "{write}\n{sidechain}\n{advisor}\n{}\n",
                usage_line("read", 0, 1, 0, 100)
            ),
        )
        .unwrap();
        refresh(&path, None, None)
            .unwrap()
            .context
            .last_cache_write
            .into_set()
    })
    .collect();
    assert_eq!(
        actual,
        [
            Some(OneHour),
            Some(FiveMinutes),
            Some(FiveMinutes),
            Some(Unsplit)
        ]
    );
}

#[test]
fn cache_write_retention_and_recorded_request_keep_on_resume_and_clear_on_replacement() {
    use crate::agents::context::CacheWriteRetention::Unsplit;
    let request = |at: &str, source: &str| {
        json!({"type": "api-request", "timestamp": at, "querySource": source}).to_string()
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    // A retry's record is the latest by time; a record appended before its trigger is not
    // the latest by position; another query source never moves the main conversation's clock.
    std::fs::write(
        &path,
        [
            usage_line("write", 1, 1, 10, 0),
            request("2026-11-11T15:44:52.830Z", "repl_main_thread"),
            request("2026-11-11T15:44:50.000Z", "repl_main_thread"),
            request("2026-11-11T15:45:30.000Z", "sdk"),
        ]
        .map(|line| format!("{line}\n"))
        .concat(),
    )
    .unwrap();
    let first = refresh(&path, None, None).unwrap();
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        "{}",
        usage_line("read", 0, 1, 0, 10)
    )
    .unwrap();
    let resumed = refresh(
        &path,
        first.transcript_stat.as_ref(),
        first.spend_fold.as_set(),
    )
    .unwrap();
    let replacement = format!("{}\n", usage_line("replacement", 0, 1, 0, 10));
    std::fs::write(&path, &replacement).unwrap();
    let rewritten = refresh(
        &path,
        resumed.transcript_stat.as_ref(),
        resumed.spend_fold.as_set(),
    )
    .unwrap();
    let new_path = dir.path().join("new.jsonl");
    std::fs::write(&new_path, replacement).unwrap();
    let moved = ClaudeAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &LocalContextRefreshCtx {
                open_permission_since: None,
                prior_permission_settle: None,
                agent_id: "session-1",
                model_hint: None,
                prior_session_name: None,
                prior_model_display_name: None,
                current_transcript_path: new_path.to_str(),
                prior_transcript_path: path.to_str(),
                prior_transcript_stat: resumed.transcript_stat.as_ref(),
                prior_spend_fold: resumed.spend_fold.as_set(),
                prior_model_context_limits_key: None,
                shared_pricing_cache_path: &dir.path().join("pricing.json"),
                login_env: &BTreeMap::new(),
            },
        )
        .unwrap();
    assert_eq!(
        (
            first.context.recorded_request_at.clone(),
            resumed.context.recorded_request_at.clone(),
            rewritten.context.recorded_request_at.clone(),
            moved.context.recorded_request_at.clone()
        ),
        (
            FieldPatch::Set("2026-11-11T15:44:52.830Z".parse().unwrap()),
            FieldPatch::Keep,
            FieldPatch::Clear,
            FieldPatch::Clear
        )
    );
    assert_eq!(
        (
            first.context.last_cache_write,
            resumed.context.last_cache_write,
            rewritten.context.last_cache_write,
            moved.context.last_cache_write
        ),
        (
            FieldPatch::Set(Unsplit),
            FieldPatch::Keep,
            FieldPatch::Clear,
            FieldPatch::Clear
        )
    );
}

#[test]
fn a_request_refused_for_a_usage_limit_is_not_the_recorded_request() {
    let stamp = |secs: u32| format!("2026-11-09T03:56:{secs:02}.000Z");
    let line = |value: Value| format!("{value}\n");
    let user = |secs, content: Value| {
        line(
            json!({"type": "user", "isSidechain": false, "timestamp": stamp(secs),
            "message": {"role": "user", "content": content}}),
        )
    };
    let prompt = |secs| user(secs, json!("keep going"));
    let tool_result = |secs| {
        user(
            secs,
            json!([{"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"}]),
        )
    };
    let request = |secs| {
        line(json!({"type": "api-request", "timestamp": stamp(secs),
            "querySource": "repl_main_thread"}))
    };
    let assistant = |secs, model: &str, content: Value, extra: Value| {
        let mut entry = json!({"type": "assistant", "isSidechain": false,
            "timestamp": stamp(secs), "requestId": format!("req_{secs}"),
            "message": {"id": format!("msg_{secs}"), "model": model, "role": "assistant",
                "content": content, "usage": {"input_tokens": 0, "output_tokens": 0,
                    "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}}});
        entry
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        line(entry)
    };
    let answer = |secs| {
        let tool = json!([{"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {}}]);
        assistant(secs, "claude-opus-5-5", tool, json!({}))
    };
    // Claude's error entry and the bookkeeping it appends (real-transcripts.md).
    let refused = |secs, error: &str, status: u64| {
        let text = json!([{"type": "text", "text": "You've hit your limit"}]);
        let flags = json!({"error": error, "apiErrorStatus": status, "isApiErrorMessage": true});
        let close = |subtype: &str| {
            line(json!({"type": "system", "subtype": subtype, "timestamp": stamp(secs)}))
        };
        [
            assistant(secs, "<synthetic>", text, flags),
            close("informational"),
            close("turn_duration"),
        ]
        .concat()
    };
    let ran = [prompt(1), request(2), answer(3)].concat();
    let outright = [ran.clone(), prompt(10), request(11)].concat();
    let mid_turn = [outright.clone(), answer(12), tool_result(13), request(14)].concat();
    let at = |secs| FieldPatch::Set(stamp(secs).parse().unwrap());
    let dir = tempfile::tempdir().unwrap();
    for (case, head, tail, whole, split) in [
        (
            "outright",
            &outright,
            refused(12, "rate_limit", 429),
            at(2),
            [at(11), at(2)],
        ),
        (
            "mid-turn",
            &mid_turn,
            refused(15, "rate_limit", 429),
            at(11),
            [at(14), at(11)],
        ),
        (
            "first prompt",
            &[prompt(10), request(11)].concat(),
            refused(12, "rate_limit", 429),
            FieldPatch::Clear,
            [at(11), FieldPatch::Clear],
        ),
        // An overload strikes after the request read the cache, so it still counts.
        (
            "overload",
            &outright,
            refused(12, "server_error", 529),
            at(11),
            [at(11), FieldPatch::Keep],
        ),
    ] {
        let path = dir.path().join(format!("{case}.jsonl"));
        std::fs::write(&path, format!("{head}{tail}")).unwrap();
        let read = refresh(&path, None, None).unwrap();
        assert_eq!(read.context.recorded_request_at, whole, "{case} whole");
        // A refresh can land between the request record and its error entry.
        std::fs::write(&path, head).unwrap();
        let first = refresh(&path, None, None).unwrap();
        write!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap(),
            "{tail}"
        )
        .unwrap();
        let second = refresh(
            &path,
            first.transcript_stat.as_ref(),
            first.spend_fold.as_set(),
        )
        .unwrap();
        assert_eq!(
            [
                first.context.recorded_request_at,
                second.context.recorded_request_at
            ],
            split,
            "{case} split"
        );
    }
    // Claude can append the next request's record before the answer to the one before it; the
    // answer settles only the records stamped at or before it. An answer without a timestamp
    // settles every record, as before.
    let mut unstamped: Value = serde_json::from_str(&answer(12)).unwrap();
    unstamped.as_object_mut().unwrap().remove("timestamp");
    for (case, text, published) in [
        (
            "record before the prior answer",
            [
                outright.clone(),
                request(14),
                answer(12),
                tool_result(13),
                refused(15, "rate_limit", 429),
            ]
            .concat(),
            at(11),
        ),
        (
            "unstamped answer",
            [
                outright.clone(),
                line(unstamped.clone()),
                refused(12, "rate_limit", 429),
            ]
            .concat(),
            at(11),
        ),
    ] {
        let path = dir.path().join(format!("{case}.jsonl"));
        std::fs::write(&path, &text).unwrap();
        let read = refresh(&path, None, None).unwrap();
        assert_eq!(read.context.recorded_request_at, published, "{case} whole");
        // One refresh per line carries the requests across every line boundary.
        std::fs::write(&path, "").unwrap();
        let mut last = refresh(&path, None, None).unwrap();
        let mut latest = FieldPatch::Keep;
        for record in text.split_inclusive('\n') {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            write!(file, "{record}").unwrap();
            last = refresh(
                &path,
                last.transcript_stat.as_ref(),
                last.spend_fold.as_set(),
            )
            .unwrap();
            if last.context.recorded_request_at != FieldPatch::Keep {
                latest = last.context.recorded_request_at.clone();
            }
        }
        assert_eq!(latest, published, "{case} line by line");
    }
}

fn usage_line(request: &str, input: u64, output: u64, cache_write: u64, cache_read: u64) -> String {
    usage_block_line(
        request,
        &format!("msg-{request}"),
        input,
        output,
        cache_write,
        cache_read,
    )
}

fn usage_block_line(
    request: &str,
    message: &str,
    input: u64,
    output: u64,
    cache_write: u64,
    cache_read: u64,
) -> String {
    serde_json::json!({
        "timestamp": "2026-01-01T10:00:00.000Z",
        "requestId": request,
        "message": {
            "id": message,
            "model": "claude-sonnet-4-6",
            "usage": {
                "input_tokens": input,
                "output_tokens": output,
                "cache_creation_input_tokens": cache_write,
                "cache_read_input_tokens": cache_read,
            },
        },
    })
    .to_string()
}

fn usage_block_with_advisor_line(
    request: &str,
    message: &str,
    input: u64,
    output: u64,
    cache_write: u64,
    cache_read: u64,
) -> String {
    serde_json::json!({
        "timestamp": "2026-01-01T10:00:00.000Z",
        "requestId": request,
        "message": {
            "id": message,
            "model": "claude-sonnet-4-6",
            "usage": {
                "input_tokens": input,
                "output_tokens": output,
                "cache_creation_input_tokens": cache_write,
                "cache_read_input_tokens": cache_read,
                "iterations": [{
                    "type": "advisor_message",
                    "model": "claude-sonnet-4-6",
                    "input_tokens": 7,
                    "output_tokens": 3,
                    "cache_creation_input_tokens": 2,
                    "cache_read_input_tokens": 8,
                }],
            },
        },
    })
    .to_string()
}

#[test]
fn local_context_rewrite_regrowth_restarts_fold() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    std::fs::write(&path, format!("{}\n", usage_line("old", 100, 5, 0, 0))).unwrap();
    let first = refresh(&path, None, None).unwrap();
    let replacement = format!(
        "{}\n{}\n",
        usage_line("new-one", 10, 2, 0, 0),
        usage_line("new-two", 20, 3, 0, 0)
    );
    assert!(replacement.len() as u64 > first.transcript_stat.unwrap().len);
    std::fs::write(&path, replacement).unwrap();
    let resumed = refresh(
        &path,
        first.transcript_stat.as_ref(),
        first.spend_fold.as_set(),
    )
    .unwrap();
    let fresh = refresh(&path, None, None).unwrap();
    assert_eq!(resumed.spend_fold, fresh.spend_fold);
}

#[test]
fn local_context_fold_counts_content_block_rows_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session-1.jsonl");
    let repeated = usage_block_with_advisor_line("one", "msg-one", 10, 5, 20, 70);
    std::fs::write(&path, format!("{repeated}\n{repeated}\n")).unwrap();

    let first = refresh(&path, None, None).unwrap();
    assert_eq!(
        session_tokens(&first),
        crate::agents::AgentSessionUsage {
            input_tokens: Some(17),
            output_tokens: Some(8),
            cache_creation_input_tokens: Some(22),
            cache_read_input_tokens: Some(78),
            thinking_tokens: None,
        }
    );
    let first_stat = first.transcript_stat.unwrap();
    let first_fold = first.spend_fold.into_set().unwrap();

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(file, "{repeated}").unwrap();
    writeln!(file, "{}", usage_block_line("two", "msg-two", 3, 2, 0, 5)).unwrap();
    let resumed = refresh(&path, Some(&first_stat), Some(&first_fold)).unwrap();

    assert_eq!(
        session_tokens(&resumed),
        crate::agents::AgentSessionUsage {
            input_tokens: Some(20),
            output_tokens: Some(10),
            cache_creation_input_tokens: Some(22),
            cache_read_input_tokens: Some(83),
            thinking_tokens: None,
        }
    );
}

#[test]
fn local_context_fold_without_request_window_replays_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session-1.jsonl");
    let repeated = usage_block_line("one", "msg-one", 10, 5, 20, 70);
    std::fs::write(&path, format!("{repeated}\n{repeated}\n")).unwrap();
    let stat = crate::agents::TranscriptStat::from_path(&path).unwrap();
    let legacy = LocalSpendFold {
        cursor: crate::agents::spending::SpendCursor::new(stat.len),
        input: 999,
        ..LocalSpendFold::default()
    };

    let replayed = refresh(&path, Some(&stat), Some(&legacy)).unwrap();

    assert_eq!(session_tokens(&replayed).input_tokens, Some(10));
    assert!(
        replayed
            .spend_fold
            .as_set()
            .and_then(|fold| fold.last_requests.first())
            .is_some()
    );
}

fn refresh<'a>(
    path: &'a Path,
    prior_stat: Option<&'a crate::agents::TranscriptStat>,
    prior_fold: Option<&'a LocalSpendFold>,
) -> Option<crate::agents::LocalContextRefresh> {
    ClaudeAdapter.local_context_refresh(
        RefreshTrigger::Tick,
        &LocalContextRefreshCtx {
            open_permission_since: None,
            prior_permission_settle: None,
            login_env: &std::collections::BTreeMap::new(),
            agent_id: "session-1",
            model_hint: None,
            prior_session_name: None,
            prior_model_display_name: None,
            current_transcript_path: Some(path.to_str().unwrap()),
            prior_transcript_path: Some(path.to_str().unwrap()),
            prior_transcript_stat: prior_stat,
            prior_spend_fold: prior_fold,
            prior_model_context_limits_key: None,
            shared_pricing_cache_path: &path.with_extension("pricing.json"),
        },
    )
}

fn session_tokens(
    refresh: &crate::agents::LocalContextRefresh,
) -> crate::agents::AgentSessionUsage {
    let mut record = AgentContextRecord::new("claude", "session-1", Default::default());
    record.apply_local_refresh(ClaudeAdapter.spec(), refresh.clone(), Timestamp::UNIX_EPOCH);
    record
        .context
        .tokens
        .and_then(|tokens| tokens.session_usage)
        .unwrap()
}

#[test]
fn local_context_fold_is_resumable_and_leaves_cost_statusline_owned() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session-1.jsonl");
    std::fs::write(&path, format!("{}\n", usage_line("one", 10, 5, 20, 70))).unwrap();

    let first = refresh(&path, None, None).unwrap();
    assert!(matches!(
        first.context.tokens,
        crate::agents::LocalTokenPatch::Keep
    ));
    let first_usage = session_tokens(&first);
    assert_eq!(first_usage.cache_hit_percent(), Some(70));
    assert!(matches!(first.context.cost, FieldPatch::Keep));
    let first_stat = first.transcript_stat.unwrap();
    let first_fold = first.spend_fold.into_set().unwrap();

    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        "{}",
        usage_line("two", 10, 5, 0, 90)
    )
    .unwrap();
    let resumed = refresh(&path, Some(&first_stat), Some(&first_fold)).unwrap();
    assert!(matches!(
        resumed.context.tokens,
        crate::agents::LocalTokenPatch::Keep
    ));
    let usage = session_tokens(&resumed);
    assert_eq!(
        usage,
        crate::agents::AgentSessionUsage {
            input_tokens: Some(20),
            output_tokens: Some(10),
            cache_creation_input_tokens: Some(20),
            cache_read_input_tokens: Some(160),
            thinking_tokens: None,
        }
    );
    assert_eq!(usage.cache_hit_percent(), Some(80));
    assert!(matches!(resumed.context.cost, FieldPatch::Keep));
}

#[test]
fn empty_fold_keeps_an_established_current_window() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session-1.jsonl");
    std::fs::write(&path, "{\"type\":\"user\"}\n").unwrap();

    let empty = refresh(&path, None, None).unwrap();
    assert!(matches!(
        empty.context.tokens,
        crate::agents::LocalTokenPatch::Keep
    ));

    let mut initial_tokens = AgentTokenUsage::from_tokens(50_000);
    initial_tokens.context_window_size = Some(200_000);
    let mut record = AgentContextRecord::new(
        "claude",
        "session-1",
        crate::agents::AgentContext {
            tokens: Some(initial_tokens),
            ..Default::default()
        },
    );
    record.apply_local_refresh(ClaudeAdapter.spec(), empty, Timestamp::UNIX_EPOCH);

    let tokens = record.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.context_window_size, Some(200_000));
    assert_eq!(tokens.reading_tokens(), Some(50_000));
    assert_eq!(
        crate::agents::context::reading::ContextFill::from_reading(
            tokens.reading().unwrap(),
            tokens.context_window_size,
        )
        .display_percent(),
        Some(25)
    );
    assert_eq!(tokens.session_usage, None);

    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        "{}",
        usage_line("one", 10, 0, 0, 90)
    )
    .unwrap();
    let folded = refresh(
        &path,
        record.transcript_stat.as_ref(),
        record.spend_fold.as_ref(),
    )
    .unwrap();
    assert!(matches!(
        folded.context.tokens,
        crate::agents::LocalTokenPatch::Keep
    ));
    record.apply_local_refresh(ClaudeAdapter.spec(), folded, Timestamp::UNIX_EPOCH);

    let tokens = record.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.context_window_size, Some(200_000));
    assert_eq!(tokens.reading_tokens(), Some(50_000));
    assert_eq!(
        crate::agents::context::reading::ContextFill::from_reading(
            tokens.reading().unwrap(),
            tokens.context_window_size,
        )
        .display_percent(),
        Some(25)
    );
    assert_eq!(
        tokens
            .session_usage
            .as_ref()
            .and_then(crate::agents::AgentSessionUsage::cache_hit_percent),
        Some(90)
    );
}

#[test]
fn local_context_refresh_stat_gates_and_discovers_session_file() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("projects").join("-repo");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join("session-1.jsonl");
    let request = json!({
        "type": "api-request",
        "timestamp": "2026-11-11T15:44:52.830Z",
        "querySource": "repl_main_thread",
    });
    std::fs::write(
        &path,
        format!("{}\n{request}\n", usage_line("one", 10, 5, 0, 90)),
    )
    .unwrap();

    assert_eq!(
        super::super::local_context::find_session_transcript_under(
            &[dir.path().to_path_buf()],
            "session-1",
        ),
        Some(path.clone())
    );
    let first = refresh(&path, None, None).unwrap();
    assert!(first.context.recorded_request_at.as_set().is_some());
    // No new request read: no patch, so the sidecar and its `observed_at` stay put.
    assert!(
        refresh(
            &path,
            first.transcript_stat.as_ref(),
            first.spend_fold.as_set(),
        )
        .is_none()
    );
}

/// A read that fails while the transcript's stat holds still must not mark the stat read: the
/// next tick rereads the request line instead of waiting for the file to change.
#[cfg(unix)]
#[test]
fn a_failed_read_is_reread_on_the_next_tick() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session-1.jsonl");
    let request = json!({
        "type": "api-request",
        "timestamp": "2026-11-11T15:44:52.830Z",
        "querySource": "repl_main_thread",
    });
    std::fs::write(&path, format!("{request}\n")).unwrap();
    let mode = |bits| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(bits));
    mode(0o000).unwrap();
    if std::fs::read(&path).is_ok() {
        // Root reads through mode 000, so this host cannot produce the read error.
        return;
    }
    let failed = refresh(&path, None, None);
    mode(0o644).unwrap();
    let reread = refresh(
        &path,
        failed
            .as_ref()
            .and_then(|failed| failed.transcript_stat.as_ref()),
        failed
            .as_ref()
            .and_then(|failed| failed.spend_fold.as_set()),
    );
    assert!(
        reread.is_some_and(|reread| reread.context.recorded_request_at.as_set().is_some()),
        "the request line on disk at the failed read is read on the next tick"
    );
}

/// The resting-turn scan runs in the stat-gated refresh, so an Esc, a turn
/// death and a turn-ending denial land without a status line or a mod. Each
/// marker is set only to advance a stored one, and an unchanged transcript
/// refreshes nothing.
#[test]
fn local_refresh_scans_the_resting_turn() {
    let interrupted = concat!(
        r#"{"type":"user","timestamp":"2026-06-04T03:01:00.000Z","message":{"content":"[Request interrupted by user]"}}"#,
        "\n"
    );
    let died = concat!(
        r#"{"type":"assistant","isApiErrorMessage":true,"timestamp":"2026-06-04T03:02:00.000Z","message":{"content":[{"type":"text","text":"API Error: Overloaded"}]}}"#,
        "\n"
    );
    let denied = concat!(
        r#"{"type":"user","timestamp":"2026-06-04T03:03:00.000Z","message":{"role":"user","content":[{"type":"tool_result","content":"Bash was not run and this turn has ended.","is_error":true,"tool_use_id":"toolu_1"}]},"toolDenialEndsTurn":true}"#,
        "\n"
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session-1.jsonl");
    let at = |text: &str| text.parse::<Timestamp>().unwrap();

    std::fs::write(
        &path,
        format!("{}\n{interrupted}", usage_line("one", 10, 5, 0, 0)),
    )
    .unwrap();
    let first = refresh(&path, None, None).unwrap();
    assert!(first.context.markers_advance);
    assert_eq!(
        first.context.settle,
        FieldPatch::Set(TurnSettle::new(
            at("2026-06-04T03:01:00Z"),
            TurnSettleOutcome::Interrupted
        ))
    );
    assert_eq!(first.context.turn_error, FieldPatch::Keep);
    assert!(
        refresh(
            &path,
            first.transcript_stat.as_ref(),
            first.spend_fold.as_set()
        )
        .is_none(),
        "an unchanged transcript refreshes nothing"
    );

    std::fs::write(&path, format!("{interrupted}{died}")).unwrap();
    let error = refresh(&path, None, None).unwrap().context.turn_error;
    let error = error.as_set().expect("turn death lands");
    assert_eq!(error.at, at("2026-06-04T03:02:00Z"));
    assert_eq!(error.class, crate::agents::TurnErrorClass::PausedOverloaded);

    std::fs::write(&path, format!("{interrupted}{denied}")).unwrap();
    let denial = refresh(&path, None, None).unwrap().context;
    assert_eq!(
        denial.turn_error.as_set().map(|error| error.at),
        Some(at("2026-06-04T03:03:00Z")),
        "a turn-ending denial lands"
    );
    assert_eq!(denial.settle, FieldPatch::Keep);

    std::fs::write(&path, format!("{}\n", usage_line("two", 10, 5, 0, 0))).unwrap();
    let working = refresh(&path, None, None).unwrap().context;
    assert_eq!(
        (working.settle, working.turn_error),
        (FieldPatch::Keep, FieldPatch::Keep),
        "a turn not at rest keeps the stored markers"
    );
}

#[test]
fn pricing_fingerprint_change_replays_on_append_without_disturbing_unchanged_stat() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session-1.jsonl");
    std::fs::write(&path, format!("{}\n", usage_line("one", 10, 5, 20, 70))).unwrap();
    let first = refresh(&path, None, None).unwrap();
    let stat = first.transcript_stat.unwrap();
    let mut stale = first.spend_fold.into_set().unwrap();
    let mut state = stale
        .cursor
        .state_as::<Option<serde_json::Value>>()
        .unwrap();
    state["pricing_fingerprint"] = json!("stale-managed-pricing");
    let anchor = stale.cursor.anchor;
    stale.cursor = crate::agents::spending::SpendCursor::with_state(stale.cursor.offset, &state);
    stale.cursor.anchor = anchor;
    stale.input = 999;

    assert!(refresh(&path, Some(&stat), Some(&stale)).is_none());
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        "{}",
        usage_line("two", 10, 5, 0, 90)
    )
    .unwrap();
    let replayed = refresh(&path, Some(&stat), Some(&stale)).unwrap();
    assert_eq!(session_tokens(&replayed).input_tokens, Some(20));
}

#[cfg(unix)]
#[test]
fn pricing_fingerprint_change_with_failed_read_preserves_markers_and_prior_fold() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session-1.jsonl");
    let request = json!({
        "type": "api-request",
        "timestamp": "2026-11-11T15:44:52.830Z",
        "querySource": "repl_main_thread",
    });
    std::fs::write(
        &path,
        format!("{request}\n{}\n", usage_line("one", 10, 5, 20, 70)),
    )
    .unwrap();
    let first = refresh(&path, None, None).unwrap();
    assert!(first.context.recorded_request_at.as_set().is_some());
    assert!(first.context.last_cache_write.as_set().is_some());
    let stat = first.transcript_stat.unwrap();
    let mut stale = first.spend_fold.into_set().unwrap();
    let mut state = stale
        .cursor
        .state_as::<Option<serde_json::Value>>()
        .unwrap();
    state["pricing_fingerprint"] = json!("stale-managed-pricing");
    let anchor = stale.cursor.anchor;
    stale.cursor = crate::agents::spending::SpendCursor::with_state(stale.cursor.offset, &state);
    stale.cursor.anchor = anchor;
    stale.input = 999;

    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        "{}",
        usage_line("two", 10, 5, 0, 90)
    )
    .unwrap();
    let mode = |bits| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(bits));
    mode(0o000).unwrap();
    if std::fs::read(&path).is_ok() {
        mode(0o644).unwrap();
        return;
    }
    let failed = refresh(&path, Some(&stat), Some(&stale)).unwrap();
    mode(0o644).unwrap();
    assert_eq!(
        failed.context.recorded_request_at,
        FieldPatch::Keep,
        "{failed:?}"
    );
    assert_eq!(
        failed.context.last_cache_write,
        FieldPatch::Keep,
        "{failed:?}"
    );
    assert_eq!(failed.spend_fold, FieldPatch::Keep, "{failed:?}");
    assert!(failed.transcript_stat.is_none(), "{failed:?}");

    let replayed = refresh(&path, failed.transcript_stat.as_ref(), Some(&stale)).unwrap();
    assert_eq!(
        session_tokens(&replayed).input_tokens,
        Some(20),
        "{replayed:?}"
    );
}

#[test]
fn post_compaction_overflowing_usage_clears_the_estimate() {
    let boundary =
        json!({ "subtype": "compact_boundary", "compactMetadata": {"postTokens": 14_786} });
    let overflow = json!({
        "type": "assistant",
        "message": {
            "model": "claude-opus-4-8",
            "usage": {
                "input_tokens": u64::MAX,
                "cache_read_input_tokens": 10,
                "output_tokens": 5
            }
        }
    });
    assert_eq!(
        post_compaction_patch(&format!(
            "{boundary}\n{}{overflow}\n",
            "{\"tool\":true}\n".repeat(10_000)
        )),
        FieldPatch::Clear
    );
}
