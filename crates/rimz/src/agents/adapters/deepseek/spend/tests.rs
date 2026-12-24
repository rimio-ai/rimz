use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::agents::capabilities::{ContextCapability, SpendingCapability, TranscriptCapability};
use crate::agents::context::record::AgentContextRecord;
use crate::agents::pricing::PriceBook;
use crate::agents::spending::{
    HeadlineSpec, SilentWalk, SpendScope, SpendUpdate, SpendingFile, SpendingWalker, WalkRequest,
    session_cost_usd,
};
use crate::agents::{AgentContext, CostCoverage, LocalContextRefreshCtx, RefreshTrigger};
use crate::disk::paths::SpendingHistoryPaths;
use crate::ids::{AgentKind, AgentSessionId, LoginKey};

use super::super::log::{PLAIN_LOG_FILENAME, ZSTD_LOG_FILENAME};
use super::super::{DEEPSEEK_SPEC, DeepSeekAdapter};

const T0_MS: i64 = 1_780_000_000_000;
const T0_SECS: u64 = 1_780_000_000;

fn frame(lines: &[String]) -> Vec<u8> {
    let mut joined = String::new();
    for line in lines {
        joined.push_str(line);
        joined.push('\n');
    }
    compress_to_vec(joined.as_bytes(), CompressionLevel::Fastest)
}

fn plain(lines: &[String]) -> String {
    let mut joined = String::new();
    for line in lines {
        joined.push_str(line);
        joined.push('\n');
    }
    joined
}

fn header_line(id: &str, cwd: &str) -> String {
    json!({
        "type": "session",
        "version": 4,
        "id": id,
        "createdAt": T0_MS,
        "cwd": cwd,
        "isSeeded": false,
        "delegationDepth": 0
    })
    .to_string()
}

fn seeded_header_line(
    id: &str,
    cwd: &str,
    parent: &str,
    origin: Option<&str>,
    depth: u64,
) -> String {
    let mut obj = json!({
        "type": "session",
        "version": 4,
        "id": id,
        "createdAt": T0_MS,
        "cwd": cwd,
        "parentSession": parent,
        "isSeeded": true,
        "delegationDepth": depth
    });
    if let Some(origin) = origin {
        obj["origin"] = json!(origin);
    }
    obj.to_string()
}

fn child_header_line(id: &str, cwd: &str, parent: &str, depth: u64) -> String {
    json!({
        "type": "session",
        "version": 4,
        "id": id,
        "createdAt": T0_MS,
        "cwd": cwd,
        "parentSession": parent,
        "origin": "subagent",
        "isSeeded": false,
        "delegationDepth": depth
    })
    .to_string()
}

fn event(event_type: &str, seq: u64, time_ms: i64, data: Value) -> String {
    json!({
        "type": event_type,
        "seq": seq,
        "time": time_ms,
        "data": data
    })
    .to_string()
}

fn surface_event(event_type: &str, seq: u64, time_ms: i64, data: Value) -> String {
    json!({
        "type": event_type,
        "seq": seq,
        "time": time_ms,
        "surfaceOp": "append",
        "data": data
    })
    .to_string()
}

fn req_header(seq: u64, time_ms: i64, provider: &str, model: &str) -> String {
    event(
        "request/header",
        seq,
        time_ms,
        json!({
            "header": {
                "config": {
                    "provider": provider,
                    "model": model,
                    "reasoningEffort": "max"
                }
            },
            "reason": "initial"
        }),
    )
}

fn user_msg(seq: u64, time_ms: i64, text: &str) -> String {
    surface_event(
        "user/message",
        seq,
        time_ms,
        json!({
            "id": format!("u-{seq}"),
            "role": "user",
            "content": [{"type": "text", "text": text}],
            "source": {"kind": "user"}
        }),
    )
}

#[expect(clippy::too_many_arguments)]
fn assistant_msg(
    seq: u64,
    time_ms: i64,
    turn: u64,
    step: u64,
    msg_id: &str,
    source: Value,
    usage: Option<Value>,
    stream: Value,
) -> String {
    let mut data = json!({
        "turn": turn,
        "step": step,
        "message": {
            "id": msg_id,
            "role": "assistant",
            "content": [{"type": "text", "text": "ok"}],
            "source": source
        },
        "stream": stream
    });
    if let Some(usage) = usage {
        data["usage"] = usage;
    }
    surface_event("assistant/message", seq, time_ms, data)
}

fn peak_book() -> PriceBook {
    // Official DeepSeek peak USD rates (LiteLLM snapshot, cache_creation_input_token_cost: 0.0).
    PriceBook::from_litellm_json(
        r#"{
            "deepseek/deepseek-flash": {
                "input_cost_per_token": 0.0000003,
                "output_cost_per_token": 0.0000012,
                "cache_creation_input_token_cost": 0.0,
                "cache_read_input_token_cost": 0.000000006
            },
            "deepseek/deepseek-v4-pro": {
                "input_cost_per_token": 0.00000132,
                "output_cost_per_token": 0.00000396,
                "cache_creation_input_token_cost": 0.0,
                "cache_read_input_token_cost": 0.000000044
            }
        }"#,
    )
}

fn approx_eq(left: f64, right: f64) {
    assert!(
        (left - right).abs() < 1e-12,
        "expected {right:.15}, got {left:.15} (diff {:.3e})",
        (left - right).abs()
    );
}

fn write_session_zstd(dsh_home: &Path, bucket: &str, id: &str, frames: &[&[String]]) -> PathBuf {
    let dir = dsh_home.join("sessions").join(bucket).join(id);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(ZSTD_LOG_FILENAME);
    let mut bytes = Vec::new();
    for lines in frames {
        bytes.extend_from_slice(&frame(lines));
    }
    fs::write(&path, bytes).unwrap();
    path
}

fn write_session_plain(dsh_home: &Path, bucket: &str, id: &str, lines: &[String]) -> PathBuf {
    let dir = dsh_home.join("sessions").join(bucket).join(id);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(PLAIN_LOG_FILENAME);
    fs::write(&path, plain(lines)).unwrap();
    path
}

fn refresh_ctx<'a>(
    login_env: &'a BTreeMap<String, String>,
    agent_id: &'a str,
    prior: Option<&'a AgentContextRecord>,
    pricing_path: &'a Path,
) -> LocalContextRefreshCtx<'a> {
    LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env,
        agent_id,
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: prior.and_then(|rec| rec.transcript_path.as_deref()),
        prior_transcript_stat: prior.and_then(|rec| rec.transcript_stat.as_ref()),
        prior_spend_fold: prior.and_then(|rec| rec.spend_fold.as_ref()),
        prior_model_context_limits_key: None,
        shared_pricing_cache_path: pricing_path,
    }
}

#[test]
fn spending_sources_discovers_zstd_and_plain_logs_from_login_env() {
    let dir = TempDir::new().unwrap();
    let dsh_home = dir.path().join("dsh");
    let zstd_path = write_session_zstd(
        &dsh_home,
        "--work-a--",
        "sess-1",
        &[&[header_line("sess-1", "/work/a")]],
    );
    let plain_path = write_session_plain(
        &dsh_home,
        "--work-b--",
        "sess-2",
        &[header_line("sess-2", "/work/b")],
    );
    fs::write(
        dsh_home.join("sessions/--work-a--/sess-1/session.lock"),
        b"",
    )
    .unwrap();
    fs::write(dsh_home.join("sessions/stray.jsonl"), b"{}\n").unwrap();

    let env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let mut found = DeepSeekAdapter
        .spending_sources(&env)
        .into_iter()
        .flat_map(|source| source.complete_files())
        .collect::<Vec<_>>();
    found.sort();
    assert_eq!(found, vec![zstd_path, plain_path]);
    assert!(
        DeepSeekAdapter
            .spending_sources(&BTreeMap::new())
            .is_empty()
    );
}

#[test]
fn prices_official_and_account_routes_route_switches_and_cache_write_at_input_rate() {
    let dir = TempDir::new().unwrap();
    let dsh_home = dir.path().join("dsh");
    // Turn 1: deepseek-official flash with explicit cacheWriteTokens (disjoint from inputTokens)
    // and message.source omitting model/provider (must attribute to request/header).
    // Turn 2: switch via model/selection to deepseek-account deepseek-v4-pro; message carries
    // BOTH data.usage and a stream usage chunk (must count ONCE).
    // Turn 3: assistant/message omits data.usage, falls back to last stream usage chunk.
    let lines = vec![
        header_line("sess-routes", "/work/repo"),
        req_header(0, T0_MS + 1_000, "deepseek-official", "deepseek-flash"),
        assistant_msg(
            1,
            T0_MS + 2_000,
            1,
            1,
            "m-1",
            json!({"kind": "model"}),
            Some(json!({
                "inputTokens": 1_000_000,
                "outputTokens": 500_000,
                "cacheReadTokens": 1_000_000,
                "cacheWriteTokens": 250_000,
                "totalTokens": 2_750_000
            })),
            json!([]),
        ),
        event(
            "model/selection",
            2,
            T0_MS + 3_000,
            json!({"provider": "deepseek-account", "model": "deepseek-v4-pro"}),
        ),
        assistant_msg(
            3,
            T0_MS + 4_000,
            2,
            1,
            "m-2",
            json!({"kind": "model", "provider": "deepseek-account", "model": "deepseek-v4-pro"}),
            Some(json!({
                "inputTokens": 1_000_000,
                "outputTokens": 1_000_000,
                "cacheReadTokens": 0,
                "cacheWriteTokens": 0
            })),
            json!([{
                "type": "chunk",
                "time": T0_MS + 3_900,
                "chunk": {
                    "type": "usage",
                    "usage": {"inputTokens": 1_000_000, "outputTokens": 1_000_000}
                }
            }]),
        ),
        event(
            "request/context",
            4,
            T0_MS + 5_000,
            json!({"provider": "deepseek-account", "model": "deepseek-flash", "contextWindow": 1_048_576}),
        ),
        assistant_msg(
            5,
            T0_MS + 6_000,
            3,
            1,
            "m-3",
            json!({"kind": "model"}),
            None,
            json!([
                {"type": "chunk", "time": T0_MS + 5_500, "chunk": {"type": "usage", "usage": {"inputTokens": 100, "outputTokens": 1}}},
                {"type": "chunk", "time": T0_MS + 5_900, "chunk": {"type": "usage", "usage": {"inputTokens": 1_000_000, "outputTokens": 0}}}
            ]),
        ),
    ];
    let zstd = write_session_zstd(&dsh_home, "--work-repo--", "sess-routes", &[&lines]);
    let plain_file = write_session_plain(&dsh_home, "--work-repo--", "sess-routes-plain", &lines);

    let book = peak_book();
    let parsed_zstd = DeepSeekAdapter.parse_spend(&zstd, None, &book);
    let parsed_plain = DeepSeekAdapter.parse_spend(&plain_file, None, &book);
    assert_eq!(parsed_zstd.update, SpendUpdate::Replace);
    assert_eq!(parsed_zstd.cursor.anchor, Some(1));
    assert_eq!(parsed_zstd.read_error, None);
    assert_eq!(parsed_zstd.origin, Some(PathBuf::from("/work/repo")));
    assert_eq!(parsed_zstd.entries, parsed_plain.entries);
    assert_eq!(parsed_zstd.entries.len(), 3);

    // m-1: (1M + 0.25M cache_write) * $0.30 + 0.5M * $1.20 + 1M * $0.006 = 0.375 + 0.60 + 0.006 =
    // 0.981
    let e0 = &parsed_zstd.entries[0];
    assert_eq!(e0.model.as_deref(), Some("deepseek-flash"));
    assert_eq!(
        (e0.input, e0.output, e0.cache_write, e0.cache_read),
        (1_000_000, 500_000, 250_000, 1_000_000)
    );
    approx_eq(e0.cost_usd, 0.981);

    // m-2 (deepseek-account is metered API spend): 1M * $1.32 + 1M * $3.96 = $5.28
    let e1 = &parsed_zstd.entries[1];
    assert_eq!(e1.model.as_deref(), Some("deepseek-v4-pro"));
    approx_eq(e1.cost_usd, 5.28);

    // m-3 (stream usage fallback, last chunk wins): 1M * $0.30 = $0.30
    let e2 = &parsed_zstd.entries[2];
    assert_eq!(e2.model.as_deref(), Some("deepseek-flash"));
    assert_eq!((e2.input, e2.output), (1_000_000, 0));
    approx_eq(e2.cost_usd, 0.30);
}

#[test]
fn counts_failed_attempt_retries_and_compaction_summary_without_changing_chat_route_or_fill() {
    let dir = TempDir::new().unwrap();
    let dsh_home = dir.path().join("dsh");
    let lines = vec![
        header_line("sess-retry", "/work/repo"),
        req_header(0, T0_MS + 1_000, "deepseek-account", "deepseek-flash"),
        // Failed attempt with NO usage chunk (e.g. MISSING_CREDENTIAL) -> ignored.
        event(
            "assistant/attempt",
            1,
            T0_MS + 1_500,
            json!({
                "turn": 1,
                "step": 1,
                "stream": [{"type": "chunk", "time": T0_MS + 1_500, "chunk": {"type": "finish", "reason": {"kind": "error"}}}]
            }),
        ),
        // Failed attempt WITH progressive + final usage chunks -> last chunk billed once.
        event(
            "assistant/attempt",
            2,
            T0_MS + 2_000,
            json!({
                "turn": 1,
                "step": 1,
                "stream": [
                    {"type": "chunk", "time": T0_MS + 1_800, "chunk": {"type": "usage", "usage": {"inputTokens": 200_000, "outputTokens": 0}}},
                    {"type": "chunk", "time": T0_MS + 2_000, "chunk": {"type": "usage", "usage": {"inputTokens": 1_000_000, "outputTokens": 100_000}}}
                ]
            }),
        ),
        event(
            "llm/retry-started",
            3,
            T0_MS + 2_500,
            json!({"retryId": "r1", "turn": 1, "step": 1, "retry": 1}),
        ),
        // Committed retry for same (turn=1, step=1) -> ALSO billed once.
        assistant_msg(
            4,
            T0_MS + 3_000,
            1,
            1,
            "m-retry-ok",
            json!({"kind": "model"}),
            Some(json!({"inputTokens": 1_000_000, "outputTokens": 200_000})),
            json!([]),
        ),
        // Compaction summary running on deepseek-v4-pro -> billed under v4-pro, must NOT
        // overwrite active chat route (deepseek-flash) or count as context fill.
        event(
            "compaction/summary",
            5,
            T0_MS + 4_000,
            json!({
                "compactionId": "cmp-1",
                "provider": "deepseek-account",
                "model": "deepseek-v4-pro",
                "summary": "short",
                "usage": {"inputTokens": 1_000_000, "outputTokens": 0}
            }),
        ),
        // Subsequent attempt without new request/header still uses deepseek-flash.
        event(
            "assistant/attempt",
            6,
            T0_MS + 5_000,
            json!({
                "turn": 2,
                "step": 1,
                "stream": [
                    {"type": "chunk", "time": T0_MS + 5_000, "chunk": {"type": "usage", "usage": {"inputTokens": 1_000_000, "outputTokens": 0}}}
                ]
            }),
        ),
    ];
    let path = write_session_plain(&dsh_home, "--work-repo--", "sess-retry", &lines);
    let book = peak_book();
    let parsed = DeepSeekAdapter.parse_spend(&path, None, &book);
    assert_eq!(parsed.entries.len(), 4);
    // attempt seq 2: 0.30 + 0.12 = 0.42
    approx_eq(parsed.entries[0].cost_usd, 0.42);
    assert_eq!(parsed.entries[0].model.as_deref(), Some("deepseek-flash"));
    // message seq 4: 0.30 + 0.24 = 0.54
    approx_eq(parsed.entries[1].cost_usd, 0.54);
    assert_eq!(parsed.entries[1].model.as_deref(), Some("deepseek-flash"));
    // compaction seq 5: 1.32
    approx_eq(parsed.entries[2].cost_usd, 1.32);
    assert_eq!(parsed.entries[2].model.as_deref(), Some("deepseek-v4-pro"));
    // attempt seq 6: 0.30 (chat route stayed deepseek-flash)
    approx_eq(parsed.entries[3].cost_usd, 0.30);
    assert_eq!(parsed.entries[3].model.as_deref(), Some("deepseek-flash"));

    // Compaction summary still clears live context occupancy (not treated as fill).
    let log = super::super::log::read_session_log(&path).unwrap();
    let ts = Timestamp::from_millisecond(T0_MS + 5_000).unwrap();
    let mut rec =
        AgentContextRecord::new("deepseek", "sess-retry", AgentContext::new("deepseek", ts));
    rec.apply_local_refresh(
        &DEEPSEEK_SPEC,
        crate::agents::LocalContextRefresh {
            context: super::super::context::refresh_context(&log),
            ..Default::default()
        },
        ts,
    );
    assert!(
        rec.context
            .tokens
            .as_ref()
            .and_then(|t| t.reading_call())
            .is_none(),
        "compaction/summary and failed assistant/attempt must not set context fill"
    );
}

#[test]
fn price_lookup_prefers_exact_over_fuzzy_and_scoped_over_bare_and_tracks_unknowns() {
    let dir = TempDir::new().unwrap();
    let dsh_home = dir.path().join("dsh");
    let make_log = |id: &str, provider: &str, model: &str, cache_write: u64| {
        write_session_plain(
            &dsh_home,
            "--work--",
            id,
            &[
                header_line(id, "/work"),
                req_header(0, T0_MS + 1_000, provider, model),
                assistant_msg(
                    1,
                    T0_MS + 2_000,
                    1,
                    1,
                    &format!("m-{id}"),
                    json!({"kind": "model", "provider": provider, "model": model}),
                    Some(json!({
                        "inputTokens": 1_000_000,
                        "outputTokens": 0,
                        "cacheWriteTokens": cache_write
                    })),
                    json!([]),
                ),
            ],
        )
    };

    // Earlier scoped candidate matches only fuzzy (`deepseek/deepseek-v4-pro`), while later bare
    // candidate (`deepseek-v4-pro-preview`) matches exact -> exact bare MUST win.
    let fuzzy_vs_exact = PriceBook::from_litellm_json(
        r#"{
            "deepseek/deepseek-v4-pro": {"input_cost_per_token": 0.000009, "output_cost_per_token": 0.000009, "cache_creation_input_token_cost": 0.0},
            "deepseek-v4-pro-preview": {"input_cost_per_token": 0.000002, "output_cost_per_token": 0.000002, "cache_creation_input_token_cost": 0.0}
        }"#,
    );
    let path = make_log(
        "s-exact-bare",
        "deepseek-account",
        "deepseek-v4-pro-preview",
        0,
    );
    let parsed = DeepSeekAdapter.parse_spend(&path, None, &fuzzy_vs_exact);
    approx_eq(parsed.entries[0].cost_usd, 2.0);

    // Both exact -> scoped `deepseek/<model>` beats bare `<model>`.
    let both_exact = PriceBook::from_litellm_json(
        r#"{
            "deepseek/deepseek-flash": {"input_cost_per_token": 0.0000003, "output_cost_per_token": 0.0000012},
            "deepseek-flash": {"input_cost_per_token": 0.000009, "output_cost_per_token": 0.000009}
        }"#,
    );
    // Also checks missing cache_creation field on DeepSeek route prices at 1.0x input, not 1.25x.
    let path = make_log("s-scoped", "deepseek-official", "deepseek-flash", 1_000_000);
    let parsed = DeepSeekAdapter.parse_spend(&path, None, &both_exact);
    approx_eq(parsed.entries[0].cost_usd, 0.60);

    // Third-party llm-pi-ai route keeps the book row's explicit cache_creation rate.
    let third_party = PriceBook::from_litellm_json(
        r#"{
            "anthropic/claude-sonnet-4-6": {
                "input_cost_per_token": 0.000003,
                "output_cost_per_token": 0.000015,
                "cache_creation_input_token_cost": 0.00000375
            }
        }"#,
    );
    let path = make_log("s-3p", "anthropic", "claude-sonnet-4-6", 1_000_000);
    let parsed = DeepSeekAdapter.parse_spend(&path, None, &third_party);
    approx_eq(parsed.entries[0].cost_usd, 6.75);

    // Unknown model keeps tokens at $0 and records both scoped and bare candidates for healing.
    let path = make_log("s-unk", "deepseek-account", "deepseek-v5-future", 0);
    let parsed = DeepSeekAdapter.parse_spend(&path, None, &peak_book());
    assert_eq!(parsed.entries.len(), 1);
    approx_eq(parsed.entries[0].cost_usd, 0.0);
    assert_eq!(parsed.entries[0].input, 1_000_000);
    assert_eq!(
        parsed.unknown_models,
        BTreeMap::from([
            ("deepseek-v5-future".to_owned(), T0_SECS + 2),
            ("deepseek/deepseek-v5-future".to_owned(), T0_SECS + 2),
        ])
    );

    // Sentinel `<synthetic>` keeps tokens at $0 and records no unknown model.
    let path = make_log("s-syn", "deepseek-account", "<synthetic>", 0);
    let parsed = DeepSeekAdapter.parse_spend(&path, None, &peak_book());
    assert_eq!(parsed.entries.len(), 1);
    assert!(parsed.unknown_models.is_empty());
}

#[test]
fn skips_zero_and_negative_usage_and_stalls_on_truncated_resume() {
    let dir = TempDir::new().unwrap();
    let dsh_home = dir.path().join("dsh");
    let lines = vec![
        header_line("sess-edge", "/work"),
        req_header(0, T0_MS + 1_000, "deepseek-account", "deepseek-flash"),
        assistant_msg(
            1,
            T0_MS + 2_000,
            1,
            1,
            "m-zero",
            json!({"kind": "model"}),
            Some(
                json!({"inputTokens": 0, "outputTokens": 0, "cacheReadTokens": 0, "cacheWriteTokens": 0}),
            ),
            json!([]),
        ),
        assistant_msg(
            2,
            T0_MS + 3_000,
            2,
            1,
            "m-neg",
            json!({"kind": "model"}),
            Some(json!({"inputTokens": -5, "outputTokens": 10})),
            json!([]),
        ),
    ];
    let path = write_session_plain(&dsh_home, "--work--", "sess-edge", &lines);
    let book = peak_book();
    let parsed = DeepSeekAdapter.parse_spend(&path, None, &book);
    assert!(parsed.entries.is_empty());
    assert_eq!(parsed.read_error, None);
    assert_eq!(parsed.update, SpendUpdate::Replace);

    // Empty file without resume is clean empty Replace; with resume it stalls to keep cache.
    fs::write(&path, "").unwrap();
    let cold_empty = DeepSeekAdapter.parse_spend(&path, None, &book);
    assert_eq!(cold_empty.read_error, None);
    assert_eq!(cold_empty.update, SpendUpdate::Replace);
    let prior_cursor = parsed.cursor;
    let resumed_empty = DeepSeekAdapter.parse_spend(&path, Some(&prior_cursor), &book);
    assert_eq!(resumed_empty.read_error, None);
    assert_eq!(resumed_empty.update, SpendUpdate::Extend);
    assert_eq!(resumed_empty.cursor, prior_cursor);

    // Missing path and directory return distinct IO read_errors.
    let missing = DeepSeekAdapter.parse_spend(&dsh_home.join("nope.jsonl"), None, &book);
    assert_eq!(missing.read_error, Some(ErrorKind::NotFound));
    let dir_err = DeepSeekAdapter.parse_spend(path.parent().unwrap(), None, &book);
    assert_eq!(dir_err.read_error, Some(ErrorKind::IsADirectory));
}

#[test]
fn seeded_forks_and_subagent_forks_skip_inherited_prefix_while_keeping_route() {
    let dir = TempDir::new().unwrap();
    let dsh_home = dir.path().join("dsh");
    // Root fork with two inherited markers (re-fork of a fork): only seq > 4 is own.
    let fork_lines = vec![
        seeded_header_line("fork-2", "/work", "fork-1", None, 0),
        req_header(0, T0_MS + 1_000, "deepseek-account", "deepseek-v4-pro"),
        assistant_msg(
            1,
            T0_MS + 2_000,
            1,
            1,
            "m-root",
            json!({"kind": "model"}),
            Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
            json!([]),
        ),
        event(
            "session/end-seed",
            2,
            T0_MS + 2_000,
            json!({"inherited": true}),
        ),
        assistant_msg(
            3,
            T0_MS + 3_000,
            2,
            1,
            "m-fork1",
            json!({"kind": "model"}),
            Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
            json!([]),
        ),
        event(
            "session/end-seed",
            4,
            T0_MS + 3_000,
            json!({"inherited": true}),
        ),
        // Plain resume marker AFTER the inherited cut must NOT drop seq 6.
        assistant_msg(
            5,
            T0_MS + 4_000,
            3,
            1,
            "m-fork2-own",
            json!({"kind": "model"}),
            Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
            json!([]),
        ),
        event("session/end-seed", 6, T0_MS + 5_000, json!({})),
    ];
    let fork_path = write_session_plain(&dsh_home, "--work--", "fork-2", &fork_lines);
    let book = peak_book();
    let parsed = DeepSeekAdapter.parse_spend(&fork_path, None, &book);
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].thread_id.as_deref(), Some("fork-2"));
    assert_eq!(parsed.entries[0].model.as_deref(), Some("deepseek-v4-pro"));
    approx_eq(parsed.entries[0].cost_usd, 1.32);

    // Incomplete seeded log (no inherited end-seed yet) emits nothing.
    let partial_fork = write_session_plain(
        &dsh_home,
        "--work--",
        "fork-partial",
        &[
            seeded_header_line("fork-partial", "/work", "root", None, 0),
            req_header(0, T0_MS + 1_000, "deepseek-account", "deepseek-flash"),
            assistant_msg(
                1,
                T0_MS + 2_000,
                1,
                1,
                "m-copied",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            ),
        ],
    );
    assert!(
        DeepSeekAdapter
            .parse_spend(&partial_fork, None, &book)
            .entries
            .is_empty()
    );
}

#[test]
fn attributes_subagents_grandchildren_and_subagent_forks_per_turn_and_stops_at_fork_root() {
    let dir = TempDir::new().unwrap();
    let dsh_home = dir.path().join("dsh");
    let bucket = "--work-repo--";
    let env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);

    let root = write_session_zstd(
        &dsh_home,
        bucket,
        "root-1",
        &[&[
            header_line("root-1", "/work/repo"),
            user_msg(0, T0_MS + 1_000, "first task"),
            req_header(1, T0_MS + 1_500, "deepseek-account", "deepseek-flash"),
            assistant_msg(
                2,
                T0_MS + 2_000,
                1,
                1,
                "m-root-1",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            ),
            event(
                "subagent/catalog",
                3,
                T0_MS + 3_000,
                json!({"version": 3, "childId": "child-1", "childCreatedAt": T0_MS + 3_000, "mode": "continuable", "label": "worker", "name": "w1"}),
            ),
            event(
                "subagent/catalog",
                4,
                T0_MS + 12_000,
                json!({"version": 3, "childId": "child-fork", "childCreatedAt": T0_MS + 12_000, "mode": "continuable", "label": "forker", "name": "f1"}),
            ),
            user_msg(5, T0_MS + 10_000, "second task"),
            assistant_msg(
                6,
                T0_MS + 15_000,
                2,
                1,
                "m-root-2",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            ),
        ]],
    );
    // Direct child spawned during turn 1 (uses subagent/descriptor route), spawns grandchild.
    let child = write_session_zstd(
        &dsh_home,
        bucket,
        "child-1",
        &[&[
            child_header_line("child-1", "/work/repo", "root-1", 1),
            event(
                "subagent/descriptor",
                0,
                T0_MS + 3_100,
                json!({"version": 3, "mode": "continuable", "provider": "spawn", "label": "worker", "agentProvider": "deepseek-account", "agentModel": "deepseek-flash"}),
            ),
            assistant_msg(
                1,
                T0_MS + 4_000,
                1,
                1,
                "m-child-1",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            ),
            event(
                "subagent/catalog",
                2,
                T0_MS + 4_500,
                json!({"version": 3, "childId": "grand-1", "childCreatedAt": T0_MS + 4_500, "mode": "continuable", "label": "leaf", "name": "g1"}),
            ),
        ]],
    );
    // Grandchild (depth 2) during turn 1.
    let grand = write_session_plain(
        &dsh_home,
        bucket,
        "grand-1",
        &[
            child_header_line("grand-1", "/work/repo", "child-1", 2),
            req_header(0, T0_MS + 4_800, "deepseek-account", "deepseek-v4-pro"),
            assistant_msg(
                1,
                T0_MS + 5_000,
                1,
                1,
                "m-grand-1",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            ),
        ],
    );
    // Seeded subagent_fork during turn 2: copies root turn 1 + adds its own call.
    let child_fork = write_session_plain(
        &dsh_home,
        bucket,
        "child-fork",
        &[
            seeded_header_line("child-fork", "/work/repo", "root-1", Some("subagent"), 1),
            req_header(0, T0_MS + 1_500, "deepseek-account", "deepseek-flash"),
            assistant_msg(
                1,
                T0_MS + 2_000,
                1,
                1,
                "m-root-1",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            ),
            event(
                "session/end-seed",
                2,
                T0_MS + 2_000,
                json!({"inherited": true}),
            ),
            assistant_msg(
                3,
                T0_MS + 13_000,
                2,
                1,
                "m-cfork-own",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            ),
        ],
    );
    // Ordinary /fork root and its own subagent: must NOT attach to root-1!
    let _user_fork = write_session_plain(
        &dsh_home,
        bucket,
        "user-fork",
        &[
            seeded_header_line("user-fork", "/work/repo", "root-1", None, 0),
            event(
                "session/end-seed",
                0,
                T0_MS + 2_000,
                json!({"inherited": true}),
            ),
        ],
    );
    let fork_child = write_session_plain(
        &dsh_home,
        bucket,
        "fork-child",
        &[
            child_header_line("fork-child", "/work/repo", "user-fork", 1),
            req_header(0, T0_MS + 6_000, "deepseek-account", "deepseek-flash"),
            assistant_msg(
                1,
                T0_MS + 6_500,
                1,
                1,
                "m-fc",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            ),
        ],
    );

    let book = peak_book();
    let parsed_grand = DeepSeekAdapter.parse_spend(&grand, None, &book);
    assert_eq!(parsed_grand.entries[0].thread_id.as_deref(), Some("root-1"));
    assert!(parsed_grand.entries[0].is_sidechain);

    let parsed_cfork = DeepSeekAdapter.parse_spend(&child_fork, None, &book);
    assert_eq!(parsed_cfork.entries.len(), 1);
    assert_eq!(parsed_cfork.entries[0].thread_id.as_deref(), Some("root-1"));
    assert!(parsed_cfork.entries[0].is_sidechain);

    let parsed_fc = DeepSeekAdapter.parse_spend(&fork_child, None, &book);
    assert_eq!(parsed_fc.entries[0].thread_id.as_deref(), Some("user-fork"));

    let mut transcripts = DeepSeekAdapter.session_spend_transcripts("root-1", Some(&root), &env);
    transcripts.sort();
    let mut expected = vec![
        root.clone(),
        child.clone(),
        grand.clone(),
        child_fork.clone(),
    ];
    expected.sort();
    assert_eq!(transcripts, expected);

    // Per-turn attribution folds child + grand into turn 1, and child_fork into turn 2.
    let messages = DeepSeekAdapter
        .read_transcript_messages(&root, Some(&AgentSessionId::from("root-1")))
        .unwrap();
    let root_spend = DeepSeekAdapter.parse_spend(&root, None, &book);
    let turns = DeepSeekAdapter.session_turns(
        &root,
        &messages,
        &root_spend.entries,
        "root-1",
        false,
        &book,
    );
    assert_eq!(turns.len(), 2);
    // Turn 1: root (0.30) + child (0.30) + grand (1.32) = 1.92
    approx_eq(turns[0].cost_usd.unwrap(), 1.92);
    assert_eq!(turns[0].api_calls, 3);
    // Turn 2: root (0.30) + child_fork own (0.30) = 0.60
    approx_eq(turns[1].cost_usd.unwrap(), 0.60);
    assert_eq!(turns[1].api_calls, 2);

    // Cycle in parentSession must terminate safely without looping.
    let cyc_a = write_session_plain(
        &dsh_home,
        bucket,
        "cyc-a",
        &[
            child_header_line("cyc-a", "/work/repo", "cyc-b", 1),
            req_header(0, T0_MS + 1_000, "deepseek-account", "deepseek-flash"),
            assistant_msg(
                1,
                T0_MS + 2_000,
                1,
                1,
                "m-cyc",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 100, "outputTokens": 0})),
                json!([]),
            ),
        ],
    );
    let _cyc_b = write_session_plain(
        &dsh_home,
        bucket,
        "cyc-b",
        &[child_header_line("cyc-b", "/work/repo", "cyc-a", 2)],
    );
    assert_eq!(
        DeepSeekAdapter
            .parse_spend(&cyc_a, None, &book)
            .entries
            .len(),
        1
    );

    // Live context refresh agrees with settled SpendingWalker total and baseline!
    let pricing_path = dir.path().join("pricing.v1.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(
        &pricing_path,
        r#"{
            "deepseek/deepseek-flash": {"input_cost_per_token": 0.0000003, "output_cost_per_token": 0.0000012, "cache_creation_input_token_cost": 0.0, "cache_read_input_token_cost": 0.000000006},
            "deepseek/deepseek-v4-pro": {"input_cost_per_token": 0.00000132, "output_cost_per_token": 0.00000396, "cache_creation_input_token_cost": 0.0, "cache_read_input_token_cost": 0.000000044}
        }"#,
    );
    let live = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&env, "root-1", None, &pricing_path),
        )
        .expect("live refresh");
    let t1 = Timestamp::from_millisecond(T0_MS + 16_000).unwrap();
    let mut rec = AgentContextRecord::new("deepseek", "root-1", AgentContext::new("deepseek", t1));
    rec.apply_local_refresh(&DEEPSEEK_SPEC, live, t1);
    let cost = rec.context.cost.as_ref().expect("live cost");
    assert_eq!(cost.coverage, CostCoverage::Session);
    approx_eq(cost.total_cost_usd.unwrap(), 2.52);

    // Settled walker: root-1 + child + grand + child_fork count as ONE session ($2.52),
    // and live_baselines["deepseek:root-1"] equals $2.52.
    let adapter = crate::agents::definition_by_kind("deepseek").unwrap();
    let login = LoginKey::default_for(AgentKind::new_unchecked("deepseek"));
    let files = vec![
        root.clone(),
        child.clone(),
        grand.clone(),
        child_fork.clone(),
    ]
    .into_iter()
    .map(|path| SpendingFile {
        adapter,
        login: login.clone(),
        path,
    })
    .collect::<Vec<_>>();
    let mut walker = SpendingWalker::new();
    let history = SpendingHistoryPaths::under(dir.path());
    let scope = SpendScope::for_workspace(Some(Path::new("/work/repo")), &[], None);
    let walked = walker.walk_local(
        &dir.path().join("spending.json"),
        &WalkRequest {
            history: &history,
            files: &files,
            prices: &book,
            now_secs: T0_SECS + 60,
            origin_overrides: &HashMap::new(),
            user_inputs: &[],
            scope: Some(&scope),
            spec: &HeadlineSpec::default(),
        },
        &mut SilentWalk,
    );
    let tally = &walked.spending.by_provider["deepseek"];
    assert_eq!(tally.day.sessions, 1);
    approx_eq(tally.day.usd, 2.52);
    approx_eq(walked.workspace.live_baselines["deepseek:root-1"], 2.52);

    // Copied log file deduplicates cleanly through the walker (still $2.52, not doubled).
    let copy_path = write_session_zstd(
        &dsh_home,
        "--work-repo-copy--",
        "root-1",
        &[&[
            header_line("root-1", "/work/repo"),
            req_header(1, T0_MS + 1_500, "deepseek-account", "deepseek-flash"),
            assistant_msg(
                2,
                T0_MS + 2_000,
                1,
                1,
                "m-root-1",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            ),
        ]],
    );
    let mut files_with_copy = files;
    files_with_copy.push(SpendingFile {
        adapter,
        login,
        path: copy_path,
    });
    let walked_copy = walker.walk_local(
        &dir.path().join("spending.json"),
        &WalkRequest {
            history: &history,
            files: &files_with_copy,
            prices: &book,
            now_secs: T0_SECS + 61,
            origin_overrides: &HashMap::new(),
            user_inputs: &[],
            scope: Some(&scope),
            spec: &HeadlineSpec::default(),
        },
        &mut SilentWalk,
    );
    approx_eq(walked_copy.spending.by_provider["deepseek"].day.usd, 2.52);

    // Unchanged live tick with known children costs zero file opens.
    let opens = super::super::log::test_file_opens();
    assert!(
        DeepSeekAdapter
            .local_context_refresh(
                RefreshTrigger::Tick,
                &refresh_ctx(&env, "root-1", Some(&rec), &pricing_path),
            )
            .is_none()
    );
    assert_eq!(super::super::log::test_file_opens() - opens, 0);

    // Growing ONLY the child log invalidates companion stat and updates live card cost!
    let mut child_bytes = fs::read(&child).unwrap();
    child_bytes.extend_from_slice(&frame(&[assistant_msg(
        3,
        T0_MS + 17_000,
        2,
        1,
        "m-child-2",
        json!({"kind": "model"}),
        Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
        json!([]),
    )]));
    fs::write(&child, child_bytes).unwrap();
    let updated = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&env, "root-1", Some(&rec), &pricing_path),
        )
        .expect("child growth refreshes live cost");
    rec.apply_local_refresh(
        &DEEPSEEK_SPEC,
        updated,
        Timestamp::from_millisecond(T0_MS + 18_000).unwrap(),
    );
    approx_eq(
        rec.context.cost.as_ref().unwrap().total_cost_usd.unwrap(),
        2.82,
    );

    // session_cost_usd helper works on primary transcript directly.
    let primary_only = session_cost_usd(adapter, "root-1", &root, &book).unwrap();
    approx_eq(primary_only.total_cost_usd.unwrap(), 0.60);
}

#[test]
fn live_refresh_reprices_unpriced_model_only_when_book_fingerprint_changes() {
    let dir = TempDir::new().unwrap();
    let dsh_home = dir.path().join("dsh");
    let env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let pricing_path = dir.path().join("pricing.v1.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(&pricing_path, r#"{}"#);

    write_session_plain(
        &dsh_home,
        "--work--",
        "sess-heal",
        &[
            header_line("sess-heal", "/work"),
            req_header(0, T0_MS + 1_000, "deepseek-account", "deepseek-v5-new"),
            assistant_msg(
                1,
                T0_MS + 2_000,
                1,
                1,
                "m-heal",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            ),
        ],
    );

    let first = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&env, "sess-heal", None, &pricing_path),
        )
        .expect("initial unpriced refresh");
    let t1 = Timestamp::from_millisecond(T0_MS + 3_000).unwrap();
    let mut rec =
        AgentContextRecord::new("deepseek", "sess-heal", AgentContext::new("deepseek", t1));
    rec.apply_local_refresh(&DEEPSEEK_SPEC, first, t1);
    assert!(rec.context.cost.is_none());
    assert!(
        rec.spend_fold
            .as_ref()
            .is_some_and(LocalSpendFold::has_unpriced)
    );
    // Simulate a refined display name that a reprice-only pass must leave untouched.
    rec.context.model_display_name = Some("Refined Display".to_owned());

    // Same book fingerprint -> returns None, zero file opens, observed_at unchanged.
    let opens = super::super::log::test_file_opens();
    assert!(
        DeepSeekAdapter
            .local_context_refresh(
                RefreshTrigger::Tick,
                &refresh_ctx(&env, "sess-heal", Some(&rec), &pricing_path),
            )
            .is_none()
    );
    assert_eq!(super::super::log::test_file_opens() - opens, 0);
    assert_eq!(rec.context.observed_at, t1);

    // Rebuild pricing table with new fingerprint containing the model -> reprices cost only.
    crate::agents::pricing::testkit::seed_cache_at(
        &pricing_path,
        r#"{"deepseek/deepseek-v5-new":{"input_cost_per_token":0.0000005,"output_cost_per_token":0.000002}}"#,
    );
    let healed = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&env, "sess-heal", Some(&rec), &pricing_path),
        )
        .expect("reprice after book rebuild");
    let t2 = Timestamp::from_millisecond(T0_MS + 4_000).unwrap();
    rec.apply_local_refresh(&DEEPSEEK_SPEC, healed, t2);
    approx_eq(
        rec.context.cost.as_ref().unwrap().total_cost_usd.unwrap(),
        0.50,
    );
    assert_eq!(
        rec.context.model_display_name.as_deref(),
        Some("Refined Display")
    );
    assert!(!rec.spend_fold.as_ref().unwrap().has_unpriced());

    // Next unchanged tick stays idle with zero file opens.
    let opens = super::super::log::test_file_opens();
    assert!(
        DeepSeekAdapter
            .local_context_refresh(
                RefreshTrigger::Tick,
                &refresh_ctx(&env, "sess-heal", Some(&rec), &pricing_path),
            )
            .is_none()
    );
    assert_eq!(super::super::log::test_file_opens() - opens, 0);
}

#[test]
fn torn_zstd_tail_preserves_verified_frames_and_fork_skips_inherited_catalog_children() {
    let dir = TempDir::new().unwrap();
    let dsh_home = dir.path().join("dsh");
    let bucket = "--work--";
    let env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);

    let zstd_path = write_session_zstd(
        &dsh_home,
        bucket,
        "sess-torn",
        &[
            &[
                header_line("sess-torn", "/work"),
                req_header(0, T0_MS + 1_000, "deepseek-account", "deepseek-flash"),
                assistant_msg(
                    1,
                    T0_MS + 2_000,
                    1,
                    1,
                    "m-good",
                    json!({"kind": "model"}),
                    Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                    json!([]),
                ),
            ],
            &[assistant_msg(
                2,
                T0_MS + 3_000,
                2,
                1,
                "m-second",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            )],
        ],
    );
    let mut truncated = fs::read(&zstd_path).unwrap();
    // Truncate inside frame 2 so frame 1 stays verified and frame 2 rolls back cleanly.
    truncated.truncate(truncated.len() - 5);
    fs::write(&zstd_path, truncated).unwrap();
    let book = peak_book();
    let parsed = DeepSeekAdapter.parse_spend(&zstd_path, None, &book);
    assert_eq!(parsed.read_error, None);
    assert_eq!(parsed.update, SpendUpdate::Replace);
    assert_eq!(parsed.entries.len(), 1);
    approx_eq(parsed.entries[0].cost_usd, 0.30);

    // A /fork with an inherited subagent/catalog before `session/end-seed { inherited: true }`
    // must NOT pull the source session's child into its live spend fold.
    let _old_child = write_session_plain(
        &dsh_home,
        bucket,
        "old-child",
        &[
            child_header_line("old-child", "/work", "orig-root", 1),
            req_header(0, T0_MS + 1_500, "deepseek-account", "deepseek-v4-pro"),
            assistant_msg(
                1,
                T0_MS + 1_800,
                1,
                1,
                "m-old-child",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            ),
        ],
    );
    write_session_plain(
        &dsh_home,
        bucket,
        "fork-root",
        &[
            seeded_header_line("fork-root", "/work", "orig-root", None, 0),
            req_header(0, T0_MS + 1_000, "deepseek-account", "deepseek-flash"),
            event(
                "subagent/catalog",
                1,
                T0_MS + 1_200,
                json!({"version": 3, "childId": "old-child", "childCreatedAt": T0_MS + 1_200, "mode": "continuable", "label": "old", "name": "o1"}),
            ),
            event(
                "session/end-seed",
                2,
                T0_MS + 2_000,
                json!({"inherited": true}),
            ),
            assistant_msg(
                3,
                T0_MS + 3_000,
                2,
                1,
                "m-fork-own",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            ),
        ],
    );
    let pricing_path = dir.path().join("pricing.v1.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(
        &pricing_path,
        r#"{
            "deepseek/deepseek-flash": {"input_cost_per_token": 0.0000003, "output_cost_per_token": 0.0000012, "cache_creation_input_token_cost": 0.0},
            "deepseek/deepseek-v4-pro": {"input_cost_per_token": 0.00000132, "output_cost_per_token": 0.00000396, "cache_creation_input_token_cost": 0.0}
        }"#,
    );
    let live = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&env, "fork-root", None, &pricing_path),
        )
        .expect("fork live refresh");
    let ts = Timestamp::from_millisecond(T0_MS + 4_000).unwrap();
    let mut rec =
        AgentContextRecord::new("deepseek", "fork-root", AgentContext::new("deepseek", ts));
    rec.apply_local_refresh(&DEEPSEEK_SPEC, live, ts);
    approx_eq(
        rec.context.cost.as_ref().unwrap().total_cost_usd.unwrap(),
        0.30,
    );
}

#[test]
fn idle_session_with_unchanged_stat_and_no_prior_fold_backfills_cost_once() {
    let dir = TempDir::new().unwrap();
    let dsh_home = dir.path().join("dsh");
    let env = BTreeMap::from([("DSH_HOME".into(), dsh_home.to_string_lossy().into_owned())]);
    let pricing_path = dir.path().join("pricing.v1.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(
        &pricing_path,
        r#"{
            "deepseek/deepseek-flash": {"input_cost_per_token": 0.0000003, "output_cost_per_token": 0.0000012, "cache_creation_input_token_cost": 0.0}
        }"#,
    );

    let priced_path = write_session_plain(
        &dsh_home,
        "--work--",
        "sess-backfill",
        &[
            header_line("sess-backfill", "/work"),
            req_header(0, T0_MS + 1_000, "deepseek-account", "deepseek-flash"),
            assistant_msg(
                1,
                T0_MS + 2_000,
                1,
                1,
                "m-1",
                json!({"kind": "model"}),
                Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                json!([]),
            ),
        ],
    );
    let ts = Timestamp::from_millisecond(T0_MS + 3_000).unwrap();
    let mut rec = AgentContextRecord::new(
        "deepseek",
        "sess-backfill",
        AgentContext::new("deepseek", ts),
    );
    rec.transcript_path = Some(priced_path.to_string_lossy().into_owned());
    rec.transcript_stat = TranscriptStat::from_path(&priced_path);
    assert!(rec.spend_fold.is_none());

    let backfill = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&env, "sess-backfill", Some(&rec), &pricing_path),
        )
        .expect("idle pre-spend session must backfill once when prior_spend_fold is None");
    rec.apply_local_refresh(&DEEPSEEK_SPEC, backfill, ts);
    approx_eq(
        rec.context.cost.as_ref().unwrap().total_cost_usd.unwrap(),
        0.30,
    );
    assert!(rec.spend_fold.is_some());

    let opens_before = super::super::log::test_file_opens();
    assert!(
        DeepSeekAdapter
            .local_context_refresh(
                RefreshTrigger::Tick,
                &refresh_ctx(&env, "sess-backfill", Some(&rec), &pricing_path),
            )
            .is_none(),
        "second tick after backfill must stay Unchanged"
    );
    assert_eq!(super::super::log::test_file_opens() - opens_before, 0);

    // An empty/unbilled pre-spend session also settles its fold once and then stops re-reading.
    let empty_path = write_session_plain(
        &dsh_home,
        "--work--",
        "sess-backfill-empty",
        &[header_line("sess-backfill-empty", "/work")],
    );
    let mut empty_rec = AgentContextRecord::new(
        "deepseek",
        "sess-backfill-empty",
        AgentContext::new("deepseek", ts),
    );
    empty_rec.transcript_path = Some(empty_path.to_string_lossy().into_owned());
    empty_rec.transcript_stat = TranscriptStat::from_path(&empty_path);
    let empty_backfill = DeepSeekAdapter
        .local_context_refresh(
            RefreshTrigger::Tick,
            &refresh_ctx(&env, "sess-backfill-empty", Some(&empty_rec), &pricing_path),
        )
        .expect("empty pre-spend session records an empty fold once");
    empty_rec.apply_local_refresh(&DEEPSEEK_SPEC, empty_backfill, ts);
    assert!(empty_rec.spend_fold.is_some());
    assert!(empty_rec.context.cost.is_none());

    let empty_opens = super::super::log::test_file_opens();
    assert!(
        DeepSeekAdapter
            .local_context_refresh(
                RefreshTrigger::Tick,
                &refresh_ctx(&env, "sess-backfill-empty", Some(&empty_rec), &pricing_path),
            )
            .is_none()
    );
    assert_eq!(super::super::log::test_file_opens() - empty_opens, 0);
}

#[test]
fn mid_file_zstd_io_error_defers_instead_of_publishing_partial_spend() {
    struct FailAfter {
        bytes: Vec<u8>,
        pos: usize,
        raw_errno: i32,
    }

    impl io::Read for FailAfter {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.pos < self.bytes.len() {
                let n = (self.bytes.len() - self.pos).min(out.len());
                out[..n].copy_from_slice(&self.bytes[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            Err(io::Error::from_raw_os_error(self.raw_errno))
        }
    }

    let frame1 = frame(&[
        header_line("sess-eio", "/work"),
        req_header(0, T0_MS + 1_000, "deepseek-account", "deepseek-flash"),
        assistant_msg(
            1,
            T0_MS + 2_000,
            1,
            1,
            "m-1",
            json!({"kind": "model"}),
            Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
            json!([]),
        ),
    ]);
    let frame2 = frame(&[assistant_msg(
        2,
        T0_MS + 3_000,
        2,
        1,
        "m-2",
        json!({"kind": "model"}),
        Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
        json!([]),
    )]);
    let book = peak_book();
    let resume = anchored_cursor((frame1.len() + frame2.len()) as u64);
    let eio_errno = 5; // EIO on Linux

    // Case 1: EIO right at the frame boundary after one complete priced frame.
    let mut boundary_reader = io::BufReader::new(FailAfter {
        bytes: frame1.clone(),
        pos: 0,
        raw_errno: eio_errno,
    });
    let boundary_err = super::super::log::read_zstd_log_result(&mut boundary_reader)
        .expect_err("EIO after frame 1 must surface as io::Error, not torn tail");
    assert_eq!(boundary_err.raw_os_error(), Some(eio_errno));
    let parsed = parse_log_result(
        Path::new("/tmp/sessions/--work--/sess-eio/session.v4.jsonl.zstd"),
        (frame1.len() + frame2.len()) as u64,
        Some(&resume),
        &book,
        Err(boundary_err),
    );
    assert!(parsed.read_error.is_some());
    assert_ne!(parsed.read_error, Some(ErrorKind::InvalidData));
    assert!(parsed.entries.is_empty());
    assert_eq!(parsed.cursor, resume);

    // Case 2: EIO mid-way through frame 2 (inside decoder.reset / decode_blocks).
    let mut partial = frame1.clone();
    partial.extend_from_slice(&frame2[..frame2.len().min(8)]);
    let mut mid_reader = io::BufReader::new(FailAfter {
        bytes: partial,
        pos: 0,
        raw_errno: eio_errno,
    });
    let mid_err = super::super::log::read_zstd_log_result(&mut mid_reader)
        .expect_err("EIO mid-frame 2 must surface as io::Error");
    assert_eq!(mid_err.raw_os_error(), Some(eio_errno));

    // Case 3: EIO inside a skippable frame after frame 1 surfaces as io::Error too.
    let mut skip_partial = frame1.clone();
    skip_partial.extend_from_slice(&0x184D_2A50_u32.to_le_bytes());
    skip_partial.extend_from_slice(&16_u32.to_le_bytes());
    skip_partial.extend_from_slice(&[1, 2]);
    let mut skip_reader = io::BufReader::new(FailAfter {
        bytes: skip_partial,
        pos: 0,
        raw_errno: eio_errno,
    });
    let skip_err = super::super::log::read_zstd_log_result(&mut skip_reader)
        .expect_err("EIO inside skippable frame must surface as io::Error");
    assert_eq!(skip_err.raw_os_error(), Some(eio_errno));

    // Case 4: EIO inside the first frame surfaces from the header reader too.
    let mut head_reader = io::BufReader::new(FailAfter {
        bytes: frame1[..frame1.len().min(6)].to_vec(),
        pos: 0,
        raw_errno: eio_errno,
    });
    let head_err = super::super::log::decode_first_zstd_frame_result(&mut head_reader)
        .expect_err("EIO in first frame header must surface as io::Error");
    assert_eq!(head_err.raw_os_error(), Some(eio_errno));

    // Case 5: Genuinely truncated frame 2 (clean EOF) stays a torn tail with frame 1 intact.
    let mut truncated = frame1;
    truncated.extend_from_slice(&frame2[..frame2.len() - 5]);
    let mut torn_reader = io::BufReader::new(io::Cursor::new(truncated));
    let torn_log = super::super::log::read_zstd_log_result(&mut torn_reader)
        .expect("truncated trailing frame remains Ok with torn tail");
    assert!(torn_log.has_torn_tail());
}

#[test]
fn zstd_log_cut_mid_frame_and_unexpected_eof_read_as_torn_not_error() {
    struct UnexpectedEofAfter {
        bytes: Vec<u8>,
        pos: usize,
    }

    impl io::Read for UnexpectedEofAfter {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.pos < self.bytes.len() {
                let n = (self.bytes.len() - self.pos).min(out.len());
                out[..n].copy_from_slice(&self.bytes[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                "truncated mid-frame",
            ))
        }
    }

    let frame1 = frame(&[
        header_line("sess-ueof", "/work"),
        req_header(0, T0_MS + 1_000, "deepseek-account", "deepseek-flash"),
        assistant_msg(
            1,
            T0_MS + 2_000,
            1,
            1,
            "m-1",
            json!({"kind": "model"}),
            Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
            json!([]),
        ),
    ]);
    let frame2 = frame(&[assistant_msg(
        2,
        T0_MS + 3_000,
        2,
        1,
        "m-2",
        json!({"kind": "model"}),
        Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
        json!([]),
    )]);

    let mut mid_bytes = frame1.clone();
    mid_bytes.extend_from_slice(&frame2[..frame2.len().min(8)]);
    let mut skip_bytes = frame1.clone();
    skip_bytes.extend_from_slice(&0x184D_2A50_u32.to_le_bytes());
    skip_bytes.extend_from_slice(&16_u32.to_le_bytes());
    skip_bytes.extend_from_slice(&[1, 2]);

    for (label, bytes) in [
        ("boundary", frame1.clone()),
        ("mid-frame", mid_bytes.clone()),
        ("skippable", skip_bytes),
    ] {
        let mut reader = io::BufReader::new(UnexpectedEofAfter { bytes, pos: 0 });
        let decoded = super::super::log::read_zstd_log_result(&mut reader)
            .unwrap_or_else(|err| panic!("{label}: UnexpectedEof must read as torn, got {err}"));
        assert!(decoded.has_torn_tail(), "{label}");
        assert_eq!(decoded.records_from(0).len(), 2, "{label}");
    }

    let dir = TempDir::new().unwrap();
    let dsh_home = dir.path().join("dsh");
    let zstd_path = dsh_home.join("sessions/--work--/sess-ueof/session.v4.jsonl.zstd");
    fs::create_dir_all(zstd_path.parent().unwrap()).unwrap();
    let mut full_bytes = frame1;
    full_bytes.extend_from_slice(&frame2);
    fs::write(&zstd_path, &full_bytes).unwrap();

    let book = peak_book();
    let full = DeepSeekAdapter.parse_spend(&zstd_path, None, &book);
    assert_eq!(full.entries.len(), 2);
    assert_eq!(full.read_error, None);

    fs::write(&zstd_path, &mid_bytes).unwrap();
    let cold_torn = DeepSeekAdapter.parse_spend(&zstd_path, None, &book);
    assert_eq!(cold_torn.read_error, None);
    assert_eq!(cold_torn.update, SpendUpdate::Replace);
    assert_eq!(cold_torn.entries.len(), 1);
    approx_eq(cold_torn.entries[0].cost_usd, 0.30);

    let resumed_torn = DeepSeekAdapter.parse_spend(&zstd_path, Some(&full.cursor), &book);
    assert_eq!(resumed_torn.read_error, None);
    assert_eq!(resumed_torn.update, SpendUpdate::Extend);
    assert!(resumed_torn.entries.is_empty());
    assert_eq!(resumed_torn.cursor, full.cursor);
}

#[test]
fn price_candidates_cover_prefixed_deepseek_and_prefixed_third_party_models() {
    let dir = TempDir::new().unwrap();
    let dsh_home = dir.path().join("dsh");
    let write_case = |id: &str, provider: &str, model: &str| {
        write_session_plain(
            &dsh_home,
            "--work--",
            id,
            &[
                header_line(id, "/work"),
                req_header(0, T0_MS + 1_000, provider, model),
                assistant_msg(
                    1,
                    T0_MS + 2_000,
                    1,
                    1,
                    &format!("m-{id}"),
                    json!({"kind": "model", "provider": provider, "model": model}),
                    Some(json!({"inputTokens": 1_000_000, "outputTokens": 0})),
                    json!([]),
                ),
            ],
        )
    };

    let empty_book = PriceBook::from_litellm_json("{}");
    let prefixed_ds = write_case("ds-prefixed", "deepseek-account", "deepseek/deepseek-flash");
    let unknown_ds = DeepSeekAdapter.parse_spend(&prefixed_ds, None, &empty_book);
    assert_eq!(
        unknown_ds.unknown_models,
        BTreeMap::from([
            ("deepseek-flash".to_owned(), T0_SECS + 2),
            ("deepseek/deepseek-flash".to_owned(), T0_SECS + 2),
        ])
    );

    let bare_only = PriceBook::from_litellm_json(
        r#"{"deepseek-flash":{"input_cost_per_token":0.0000004,"output_cost_per_token":0.000001}}"#,
    );
    let parsed_bare = DeepSeekAdapter.parse_spend(&prefixed_ds, None, &bare_only);
    approx_eq(parsed_bare.entries[0].cost_usd, 0.40);

    let scoped_and_bare = PriceBook::from_litellm_json(
        r#"{
            "deepseek/deepseek-flash":{"input_cost_per_token":0.0000003,"output_cost_per_token":0.000001},
            "deepseek-flash":{"input_cost_per_token":0.000009,"output_cost_per_token":0.000009}
        }"#,
    );
    let parsed_scoped = DeepSeekAdapter.parse_spend(&prefixed_ds, None, &scoped_and_bare);
    approx_eq(parsed_scoped.entries[0].cost_usd, 0.30);

    let degenerate_ds = write_case("ds-empty-bare", "deepseek-account", "deepseek/");
    let parsed_degen = DeepSeekAdapter.parse_spend(&degenerate_ds, None, &empty_book);
    assert_eq!(
        parsed_degen.unknown_models,
        BTreeMap::from([("deepseek/".to_owned(), T0_SECS + 2)])
    );

    let other_slash_on_ds = write_case("ds-other-slash", "deepseek-account", "other/custom-model");
    let parsed_other_slash = DeepSeekAdapter.parse_spend(&other_slash_on_ds, None, &empty_book);
    assert_eq!(
        parsed_other_slash.unknown_models,
        BTreeMap::from([("other/custom-model".to_owned(), T0_SECS + 2)])
    );

    let prefixed_third_party =
        write_case("tp-prefixed", "open-router", "open_router/claude-sonnet");
    let parsed_tp_prefixed = DeepSeekAdapter.parse_spend(&prefixed_third_party, None, &empty_book);
    assert_eq!(
        parsed_tp_prefixed.unknown_models,
        BTreeMap::from([("open_router/claude-sonnet".to_owned(), T0_SECS + 2)])
    );

    let unprefixed_third_party = write_case("tp-bare", "open-router", "claude-sonnet");
    let parsed_tp_bare = DeepSeekAdapter.parse_spend(&unprefixed_third_party, None, &empty_book);
    assert_eq!(
        parsed_tp_bare.unknown_models,
        BTreeMap::from([
            ("claude-sonnet".to_owned(), T0_SECS + 2),
            ("open_router/claude-sonnet".to_owned(), T0_SECS + 2),
        ])
    );
}
