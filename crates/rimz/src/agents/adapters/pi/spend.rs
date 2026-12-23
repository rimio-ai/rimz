//! Pi agent JSONL transcript parser.
//!
//! [`spending`](crate::agents::spending) consumes this parser through the
//! adapter's `parse_spend`, fed every Pi session fleet-wide by the producer.
//! Pi normally logs dollars directly (`usage.cost.total`), which stays
//! authoritative even when it is zero. Token-bearing entries whose cost is
//! absent fall back to the shared model price book.
//!
//! Pi session files live under `~/.pi/agent/sessions/--<cwd-with-dashes>--/`
//! as one `<ISO-timestamp>_<uuid>.jsonl` per session (e.g.
//! `2026-06-04T06-45-56-308Z_019e9161-….jsonl`, the uuid being the session
//! id). Upstream overrides: `--session-dir` / `PI_CODING_AGENT_SESSION_DIR`;
//! the `PI_AGENT_DIR` env honored here is RimZ's own comma-separated test
//! override, not a pi variable. Home and session overrides resolve from the
//! caller's login environment, never the process environment. Upstream
//! shapes are mirrored in `docs/externals/agent-adapter/pi-reference.md`.
//! Usage appears on assistant and tool-result messages and at the top
//! level of compaction, branch-summary, and standalone usage entries.
//! Assistant entries also carry durable tool-call counts:
//! ```json
//! { "type": "message",
//!   "timestamp": "2026-01-01T10:00:00.000Z",
//!   "message": { "role": "assistant",
//!                "model": "gpt-5",
//!                "usage": { "input": 100, "output": 50,
//!                           "cacheRead": 0, "cacheWrite": 0,
//!                           "totalTokens": 150,
//!                           "cost": { "total": 0.042 } } } }
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agents::capabilities::LaunchCapability;
use crate::agents::pricing::{PriceBook, TokenSplit};
use crate::agents::spending::{
    CachedEntry, SpendCursor, SpendParse, SpendUpdate, origin_path, price_split, response_timing,
};

use crate::agents::transcript_fs::{
    deserialize_optional_f64_lossy, deserialize_optional_object_lossy,
    deserialize_optional_string_lossy, deserialize_optional_u64_lossy, try_read_transcript_lines,
};

// ── Typed structs ─────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct PiEntry {
    #[serde(default, deserialize_with = "deserialize_optional_string_lossy")]
    id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_string_lossy")]
    model: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_string_lossy")]
    timestamp: Option<String>,
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_optional_string_lossy"
    )]
    entry_type: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_object_lossy")]
    message: Option<PiMessage>,
    #[serde(default, deserialize_with = "deserialize_optional_object_lossy")]
    usage: Option<PiUsage>,
}

#[derive(Deserialize)]
struct PiSessionHeader {
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_optional_string_lossy"
    )]
    entry_type: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_string_lossy")]
    cwd: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct PiSpendState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cwd: Option<PathBuf>,
}

#[derive(Deserialize)]
struct PiMessage {
    #[serde(default, deserialize_with = "deserialize_optional_string_lossy")]
    role: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_string_lossy")]
    model: Option<String>,
    #[serde(
        rename = "responseModel",
        default,
        deserialize_with = "deserialize_optional_string_lossy"
    )]
    response_model: Option<String>,
    #[serde(default, deserialize_with = "deserialize_pi_content")]
    content: Vec<PiContentBlock>,
    #[serde(
        rename = "durationMs",
        default,
        deserialize_with = "deserialize_optional_u64_lossy"
    )]
    duration_ms: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_object_lossy")]
    usage: Option<PiUsage>,
}

#[derive(Deserialize)]
struct PiContentBlock {
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_optional_string_lossy"
    )]
    kind: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_string_lossy")]
    name: Option<String>,
}

fn deserialize_pi_content<'de, D>(deserializer: D) -> Result<Vec<PiContentBlock>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    let Some(blocks) = value.as_array() else {
        return Ok(Vec::new());
    };
    Ok(blocks
        .iter()
        .filter_map(|block| Deserialize::deserialize(block).ok())
        .collect())
}

#[derive(Deserialize)]
struct PiUsage {
    #[serde(default, deserialize_with = "deserialize_optional_u64_lossy")]
    input: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_u64_lossy")]
    output: Option<u64>,
    #[serde(
        rename = "cacheWrite",
        default,
        deserialize_with = "deserialize_optional_u64_lossy"
    )]
    cache_write: Option<u64>,
    #[serde(
        rename = "cacheRead",
        default,
        deserialize_with = "deserialize_optional_u64_lossy"
    )]
    cache_read: Option<u64>,
    #[serde(
        rename = "totalTokens",
        default,
        deserialize_with = "deserialize_optional_u64_lossy"
    )]
    total_tokens: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_object_lossy")]
    cost: Option<PiCost>,
}

#[derive(Deserialize)]
struct PiCost {
    #[serde(default, deserialize_with = "deserialize_optional_f64_lossy")]
    total: Option<f64>,
}

// ── Path discovery ────────────────────────────────────────────────────────────

pub(super) fn pi_session_roots(login_env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let mut roots = Vec::new();

    if let Some(env_val) = login_env.get("PI_AGENT_DIR") {
        for raw in env_val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let p = PathBuf::from(raw);
            roots.push(p);
        }
    } else if let Some(raw) = login_env
        .get("PI_CODING_AGENT_SESSION_DIR")
        .filter(|raw| !raw.is_empty())
    {
        roots.push(PathBuf::from(raw));
    } else if let Some(home) = super::PiAdapter.config_home(login_env) {
        roots.push(home.join("sessions"));
    }

    roots
}

pub(super) fn pi_config_dir_from(configured: Option<&str>, home: Option<&Path>) -> Option<PathBuf> {
    configured
        .filter(|configured| !configured.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|home| home.join(".pi/agent")))
}

// ── Parser ────────────────────────────────────────────────────────────────────

/// Parse a Pi JSONL file into `CachedEntry` values, resuming from `resume` when
/// given. The first line is a session header carrying `cwd`; the cursor stores
/// that origin so appended usage entries keep their workspace scope without
/// re-reading the header.
///
/// Counts assistant and tool-result message usage plus top-level compaction,
/// branch-summary, and standalone usage. A present non-negative `usage.cost.total` is
/// authoritative; otherwise token-bearing rows with a model are priced through
/// `prices`. Any excess of `totalTokens` over the itemized parts is folded into
/// output so sparse records still contribute their full reported total. Lines
/// without a `"usage"` keyword are skipped before deserialization.
pub(super) fn parse(path: &Path, resume: Option<&SpendCursor>, prices: &PriceBook) -> SpendParse {
    let from_offset = resume.map_or(0, |cursor| cursor.offset);
    let mut state: PiSpendState = resume.map(SpendCursor::state_as).unwrap_or_default();
    let (content, next_offset) = match try_read_transcript_lines(path, from_offset) {
        Ok(Some(read)) => read,
        read => {
            return SpendParse {
                origin: state.cwd.clone(),
                read_error: read.err().map(|error| error.kind()),
                ..SpendParse::stalled(resume)
            };
        }
    };
    let content = String::from_utf8_lossy(&content);
    let mut out = Vec::new();
    let mut unknown_models = BTreeMap::new();

    for line in content.lines() {
        if state.cwd.is_none()
            && let Ok(header) = serde_json::from_str::<PiSessionHeader>(line)
            && header.entry_type.as_deref() == Some("session")
        {
            state.cwd = origin_path(header.cwd.as_deref());
            continue;
        }
        if !line.contains(r#""usage""#) {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<PiEntry>(line) else {
            continue;
        };
        let (usage, model, blocks, duration_ms) = match entry.entry_type.as_deref() {
            Some("message") | None => {
                let Some(message) = entry.message.as_ref() else {
                    continue;
                };
                match message.role.as_deref() {
                    Some("assistant") => (
                        message.usage.as_ref(),
                        message.response_model.as_ref().or(message.model.as_ref()),
                        Some(message.content.as_slice()),
                        message.duration_ms,
                    ),
                    Some("toolResult") => (message.usage.as_ref(), None, None, None),
                    _ => continue,
                }
            }
            Some("compaction" | "branch_summary") => (entry.usage.as_ref(), None, None, None),
            Some("usage") => (entry.usage.as_ref(), entry.model.as_ref(), None, None),
            _ => continue,
        };
        let Some(usage) = usage else { continue };
        let Some(ts) = entry.timestamp.as_deref() else {
            continue;
        };
        let Some(ts_secs) = crate::agents::spending::iso_to_unix_secs(ts) else {
            continue;
        };
        let input = usage.input.unwrap_or(0);
        let mut output = usage.output.unwrap_or(0);
        let cache_write = usage.cache_write.unwrap_or(0);
        let cache_read = usage.cache_read.unwrap_or(0);
        // `totalTokens` is a reported grand total. Fold any excess over the
        // itemized parts into output so it is counted (and, when Pi omits a
        // direct cost, priced) as output — ccusage's `apply_total_token_fallback`
        // behavior. rimz has no separate extra-total bucket, so the gap rides
        // output rather than an unpriced side counter.
        let known_tokens = input
            .saturating_add(output)
            .saturating_add(cache_write)
            .saturating_add(cache_read);
        output =
            output.saturating_add(usage.total_tokens.unwrap_or(0).saturating_sub(known_tokens));
        let token_total = input
            .saturating_add(output)
            .saturating_add(cache_write)
            .saturating_add(cache_read);
        let direct_cost = usage
            .cost
            .as_ref()
            .and_then(|cost| cost.total)
            .filter(|cost| *cost >= 0.0);
        let split = TokenSplit::new(input, output).cached(cache_write, cache_read);
        let cost = match direct_cost {
            Some(cost) => cost,
            // A model that consumed no tokens is not evidence the price book is
            // missing an entry, so an empty turn never joins the unknown chase —
            // and prices to zero either way.
            None => match model.map(String::as_str) {
                Some(model) if token_total > 0 => {
                    price_split(prices, model, split, ts_secs, &mut unknown_models).unwrap_or(0.0)
                }
                _ => 0.0,
            },
        };
        if token_total == 0 && cost <= 0.0 {
            continue;
        }
        let timing = duration_ms.and_then(|ms| response_timing(usage.output.unwrap_or(0), ms));
        let mut cached = CachedEntry {
            model: model.map(|model| model.as_str().into()),
            timing,
            dedup_key: pi_entry_dedup_key(entry.id.as_deref(), ts),
            ..CachedEntry::new(ts_secs, cost, &split)
        };
        // Pi's durable session shape records each call once on the assistant
        // message as a `toolCall` content block. Hook `tool_call` events are
        // extension traffic and do not appear as separate durable session rows.
        for name in blocks
            .unwrap_or_default()
            .iter()
            .filter(|block| block.kind.as_deref() == Some("toolCall"))
            .filter_map(|block| block.name.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            cached.tool_calls.increment(name);
        }
        out.push(cached);
    }
    SpendParse {
        entries: out,
        origin: state.cwd.clone(),
        cursor: SpendCursor::with_state(next_offset, &state),
        unknown_models,
        update: SpendUpdate::Extend,
        read_error: None,
    }
}

fn pi_entry_dedup_key(id: Option<&str>, timestamp: &str) -> Option<Box<str>> {
    let id = id.map(str::trim).filter(|id| !id.is_empty())?;
    let timestamp = timestamp.trim();
    Some(format!("pi:{}:{id}:{timestamp}", id.len()).into_boxed_str())
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use tempfile::TempDir;

    fn prices() -> PriceBook {
        PriceBook::from_litellm_json(
            r#"{"pi-priced-model":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002,"cache_read_input_token_cost":0.0000001,"cache_creation_input_token_cost":0.00000125}}"#,
        )
    }

    #[test]
    fn parses_cost_from_usage_cost_total() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(
            f,
            r#"{{"type":"message","timestamp":"2026-06-02T10:00:00.000Z","message":{{"role":"assistant","model":"gpt-5","usage":{{"input":100,"output":50,"cost":{{"total":0.42}}}}}}}}"#
        )
        .unwrap();

        let entries = parse(&path, None, &prices()).entries;
        assert_eq!(entries.len(), 1);
        assert!((entries[0].cost_usd - 0.42).abs() < 1e-9);
        assert_eq!(entries[0].input, 100);
        assert_eq!(entries[0].output, 50);
        assert_eq!(
            entries[0].ts_secs,
            crate::agents::spending::iso_to_unix_secs("2026-06-02T10:00:00.000Z").unwrap()
        );
        assert!(entries[0].message_id.is_none());
        assert!(!entries[0].is_sidechain);
    }

    #[test]
    fn counts_every_upstream_usage_source() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        for line in [
            r#"{"type":"message","timestamp":"2026-06-02T10:00:00.000Z","message":{"role":"assistant","model":"requested-model","responseModel":"response-model","usage":{"input":100,"cost":{"total":0.1}}}}"#,
            r#"{"type":"message","timestamp":"2026-06-02T10:01:00.000Z","message":{"role":"toolResult","usage":{"output":20,"cost":{"total":0.2}}}}"#,
            r#"{"type":"compaction","timestamp":"2026-06-02T10:02:00.000Z","usage":{"cacheRead":30,"cost":{"total":0.3}}}"#,
            r#"{"type":"branch_summary","timestamp":"2026-06-02T10:03:00.000Z","usage":{"cacheWrite":40,"cost":{"total":0.4}}}"#,
            r#"{"type":"usage","kind":"cache_warming","model":"pi-priced-model","timestamp":"2026-06-02T10:04:00.000Z","usage":{"input":50,"cost":{"total":0.5}}}"#,
        ] {
            writeln!(f, "{line}").unwrap();
        }

        let entries = parse(&path, None, &prices()).entries;

        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].model.as_deref(), Some("response-model"));
        assert!(entries[1..4].iter().all(|entry| entry.model.is_none()));
        assert_eq!(entries[4].model.as_deref(), Some("pi-priced-model"));
        assert_eq!(entries.iter().map(|entry| entry.cost_usd).sum::<f64>(), 1.5);
        assert_eq!(entries[1].output, 20);
        assert_eq!(entries[2].cache_read, 30);
        assert_eq!(entries[3].cache_write, 40);
    }

    #[test]
    fn prices_standalone_usage_by_its_model() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        std::fs::write(&path, concat!(
            r#"{"type":"usage","kind":"future-kind","model":"pi-priced-model","timestamp":"2026-06-02T10:00:00.000Z","usage":{"input":100,"output":50}}"#,
            "\n"
        )).unwrap();
        let entries = parse(&path, None, &prices()).entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].model.as_deref(), Some("pi-priced-model"));
        assert!((entries[0].cost_usd - 0.0002).abs() < 1e-12);
    }

    #[test]
    fn captures_each_durable_tool_call_content_block_once() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(
            f,
            r#"{{"type":"message","timestamp":"2026-06-02T10:00:00.000Z","message":{{"role":"assistant","content":[{{"type":"toolCall","name":"read"}},{{"type":"text","text":"working"}},{{"type":"toolCall","name":"bash"}},{{"type":"toolCall","name":"read"}}],"usage":{{"input":100,"output":50,"cost":{{"total":0.42}}}}}}}}"#
        )
        .unwrap();

        let entries = parse(&path, None, &prices()).entries;

        assert_eq!(
            entries[0].tool_calls,
            crate::agents::spending::ToolCounts::from(BTreeMap::from([
                ("bash".to_owned(), 1),
                ("read".to_owned(), 2),
            ]))
        );
    }

    #[test]
    fn carries_session_header_cwd_through_incremental_cursor() {
        let dir = TempDir::new().unwrap();
        let cwd = dir.path().join("repo");
        let path = dir.path().join("session.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(
            f,
            r#"{{"type":"session","version":3,"id":"sess","timestamp":"2026-06-02T09:00:00.000Z","cwd":"{}"}}"#,
            cwd.display()
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"type":"message","timestamp":"2026-06-02T10:00:00.000Z","message":{{"role":"assistant","usage":{{"input":100,"output":50,"cost":{{"total":0.42}}}}}}}}"#
        )
        .unwrap();

        let first = parse(&path, None, &prices());
        assert_eq!(first.entries.len(), 1);
        assert_eq!(first.origin.as_deref(), Some(cwd.as_path()));

        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(
            f,
            r#"{{"type":"message","timestamp":"2026-06-02T11:00:00.000Z","message":{{"role":"assistant","usage":{{"input":200,"output":75,"cost":{{"total":0.84}}}}}}}}"#
        )
        .unwrap();

        let second = parse(&path, Some(&first.cursor), &prices());
        assert_eq!(second.entries.len(), 1);
        assert!((second.entries[0].cost_usd - 0.84).abs() < 1e-9);
        assert_eq!(second.origin.as_deref(), Some(cwd.as_path()));
    }

    #[test]
    fn skips_non_assistant_non_message_and_empty_nonpositive_cost_lines() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        // An unsupported role/type, a tool result without usage, and empty or
        // negative costs each disqualify a line — none reach the entry list.
        for line in [
            r#"{"type":"message","timestamp":"2026-06-02T10:00:00.000Z","message":{"role":"user","usage":{"cost":{"total":1.0}}}}"#,
            r#"{"type":"tool_call","timestamp":"2026-06-02T10:00:00.000Z","message":{"role":"assistant","usage":{"cost":{"total":1.0}}}}"#,
            r#"{"type":"message","timestamp":"2026-06-02T10:00:00.000Z","message":{"role":"toolResult"}}"#,
            r#"{"type":"message","timestamp":"2026-06-02T10:00:00.000Z","message":{"role":"assistant","usage":{"cost":{"total":0.0}}}}"#,
            r#"{"type":"message","timestamp":"2026-06-02T11:00:00.000Z","message":{"role":"assistant","usage":{"cost":{"total":-1.0}}}}"#,
        ] {
            writeln!(f, "{line}").unwrap();
        }

        assert!(parse(&path, None, &prices()).entries.is_empty());
    }

    #[test]
    fn parses_numeric_strings_and_ignores_malformed_nested_values() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        for line in [
            r#"{"type":"message","timestamp":"2026-06-02T10:00:00.000Z","message":{"role":"assistant","usage":{"input":"100","output":"50","cacheRead":"30","cacheWrite":"20","cost":{"total":"0.42"}}}}"#,
            r#"{"type":"message","timestamp":"2026-06-02T11:00:00.000Z","message":{"role":"assistant","model":42,"usage":{"input":true,"output":25,"cacheRead":[],"cacheWrite":{},"cost":{"total":0.21}}}}"#,
            r#"{"type":"message","timestamp":"2026-06-02T12:00:00.000Z","message":{"role":"assistant","usage":{"input":10,"cost":"unavailable"}}}"#,
        ] {
            writeln!(f, "{line}").unwrap();
        }

        let entries = parse(&path, None, &prices()).entries;
        assert_eq!(entries.len(), 3);
        assert_eq!(
            (
                entries[0].input,
                entries[0].output,
                entries[0].cache_read,
                entries[0].cache_write,
            ),
            (100, 50, 30, 20)
        );
        assert!((entries[0].cost_usd - 0.42).abs() < 1e-9);
        assert_eq!((entries[1].input, entries[1].output), (0, 25));
        assert!((entries[1].cost_usd - 0.21).abs() < 1e-9);
        assert_eq!(entries[2].input, 10);
        assert_eq!(entries[2].cost_usd, 0.0);
    }

    #[test]
    fn keeps_zero_cost_tokens_and_prices_missing_cost_with_total_fallback() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        for line in [
            r#"{"type":"message","timestamp":"2026-06-02T10:00:00.000Z","message":{"role":"assistant","model":"pi-priced-model","usage":{"totalTokens":333}}}"#,
            r#"{"type":"message","timestamp":"2026-06-02T11:00:00.000Z","message":{"role":"assistant","model":"pi-priced-model","usage":{"input":100,"output":50,"cost":{"total":0}}}}"#,
            r#"{"type":"message","timestamp":"2026-06-02T12:00:00.000Z","message":{"role":"assistant","model":"unknown-pi-model","usage":{"input":10}}}"#,
        ] {
            writeln!(f, "{line}").unwrap();
        }

        let parsed = parse(&path, None, &prices());

        assert_eq!(parsed.entries.len(), 3);
        assert_eq!(
            (parsed.entries[0].input, parsed.entries[0].output),
            (0, 333)
        );
        assert!((parsed.entries[0].cost_usd - 333.0 * 0.000002).abs() < 1e-12);
        assert_eq!(parsed.entries[1].cost_usd, 0.0);
        assert_eq!(parsed.entries[1].input, 100);
        assert_eq!(parsed.entries[1].output, 50);
        assert_eq!(parsed.entries[2].input, 10);
        assert_eq!(parsed.entries[2].cost_usd, 0.0);
        assert!(parsed.unknown_models.contains_key("unknown-pi-model"));
    }

    #[test]
    fn total_token_gap_folds_into_output_when_output_is_nonzero() {
        // `totalTokens` exceeds the itemized parts while output is already
        // nonzero: the excess rides output so it is counted, and (absent a direct
        // cost) priced as output, instead of being dropped.
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(
            f,
            r#"{{"type":"message","timestamp":"2026-06-02T10:00:00.000Z","message":{{"role":"assistant","model":"pi-priced-model","usage":{{"input":100,"output":20,"cacheRead":30,"totalTokens":200}}}}}}"#
        )
        .unwrap();

        let parsed = parse(&path, None, &prices());
        assert_eq!(parsed.entries.len(), 1);
        let entry = &parsed.entries[0];
        // missing = 200 - (100 + 20 + 30) = 50 → output = 20 + 50 = 70.
        assert_eq!((entry.input, entry.output, entry.cache_read), (100, 70, 30));
        let expected = 100.0 * 0.000001 + 70.0 * 0.000002 + 30.0 * 0.0000001;
        assert!((entry.cost_usd - expected).abs() < 1e-12);
    }

    #[test]
    fn pi_1_9_1_forked_entries_deduplicate_across_files_by_id_and_timestamp() {
        let dir = TempDir::new().unwrap();
        let parent_path = dir
            .path()
            .join("2026-06-02T10-00-00-000Z_parent-session.jsonl");
        let fork_path = dir
            .path()
            .join("2026-06-02T10-05-00-000Z_forked-session.jsonl");
        let shared_lines = [
            r#"{"type":"message","id":"a1b2c3d4","parentId":null,"timestamp":"2026-06-02T10:00:00.125Z","message":{"role":"assistant","model":"gpt-5","usage":{"input":100,"output":50,"cost":{"total":0.10}}}}"#,
            r#"{"type":"message","id":"e5f6a7b8","parentId":"a1b2c3d4","timestamp":"2026-06-02T10:01:00.250Z","message":{"role":"toolResult","usage":{"output":20,"cost":{"total":0.20}}}}"#,
            r#"{"type":"compaction","id":"c9d0e1f2","parentId":"e5f6a7b8","timestamp":"2026-06-02T10:02:00.375Z","usage":{"cacheRead":30,"cost":{"total":0.30}}}"#,
            r#"{"type":"branch_summary","id":"11223344","parentId":"c9d0e1f2","timestamp":"2026-06-02T10:03:00.500Z","usage":{"cacheWrite":40,"cost":{"total":0.40}}}"#,
            r#"{"type":"usage","id":"55667788","parentId":"11223344","kind":"cache_warming","model":"pi-priced-model","timestamp":"2026-06-02T10:04:00.625Z","usage":{"input":50,"cost":{"total":0.50}}}"#,
        ];
        let mut parent_file = std::fs::File::create(&parent_path).unwrap();
        writeln!(
            parent_file,
            r#"{{"type":"session","version":3,"id":"parent-session","timestamp":"2026-06-02T09:59:00.000Z","cwd":"/repo"}}"#
        )
        .unwrap();
        for line in shared_lines {
            writeln!(parent_file, "{line}").unwrap();
        }

        let mut fork_file = std::fs::File::create(&fork_path).unwrap();
        writeln!(
            fork_file,
            r#"{{"type":"session","version":3,"id":"forked-session","parentSession":"{}","timestamp":"2026-06-02T10:05:00.000Z","cwd":"/repo"}}"#,
            parent_path.display()
        )
        .unwrap();
        for line in shared_lines {
            writeln!(fork_file, "{line}").unwrap();
        }
        writeln!(
            fork_file,
            r#"{{"type":"message","id":"99aabbcc","parentId":"55667788","timestamp":"2026-06-02T10:06:00.000Z","message":{{"role":"assistant","model":"gpt-5","usage":{{"input":200,"output":80,"cost":{{"total":0.60}}}}}}}}"#
        )
        .unwrap();

        let parent_entries = parse(&parent_path, None, &prices()).entries;
        let fork_entries = parse(&fork_path, None, &prices()).entries;
        assert_eq!(parent_entries.len(), 5);
        assert_eq!(fork_entries.len(), 6);
        for (parent, forked) in parent_entries.iter().zip(fork_entries.iter()) {
            let key = parent
                .dedup_key
                .as_deref()
                .expect("usage-bearing entry with id gets a dedup key");
            assert!(key.starts_with("pi:"), "{key}");
            assert_eq!(forked.dedup_key.as_deref(), Some(key));
        }

        let mut dedup = crate::agents::spending::SidechainDedup::default();
        for entry in parent_entries.iter().chain(fork_entries.iter()) {
            dedup.insert(entry, ());
        }
        let counted = dedup.into_counted();
        assert_eq!(counted.len(), 6);
        let total_cost: f64 = counted.iter().map(|(entry, ())| entry.cost_usd).sum();
        assert!((total_cost - 2.10).abs() < 1e-9, "got {total_cost}");

        let distinct_path = dir.path().join("distinct.jsonl");
        let mut distinct_file = std::fs::File::create(&distinct_path).unwrap();
        for line in [
            r#"{"type":"message","id":"same-ts-a","timestamp":"2026-06-02T11:00:00.100Z","message":{"role":"assistant","usage":{"input":10,"cost":{"total":0.10}}}}"#,
            r#"{"type":"message","id":"same-ts-b","timestamp":"2026-06-02T11:00:00.100Z","message":{"role":"assistant","usage":{"input":10,"cost":{"total":0.10}}}}"#,
            r#"{"type":"message","id":"same-id","timestamp":"2026-06-02T11:00:00.100Z","message":{"role":"assistant","usage":{"input":10,"cost":{"total":0.10}}}}"#,
            r#"{"type":"message","id":"same-id","timestamp":"2026-06-02T11:00:00.200Z","message":{"role":"assistant","usage":{"input":10,"cost":{"total":0.10}}}}"#,
            r#"{"type":"message","id":"a:b","timestamp":"2026-06-02T11:00:00.300Z","message":{"role":"assistant","usage":{"input":10,"cost":{"total":0.10}}}}"#,
            r#"{"type":"message","id":"a","timestamp":"2026-06-02T11:00:00.300Z","message":{"role":"assistant","usage":{"input":10,"cost":{"total":0.10}}}}"#,
        ] {
            writeln!(distinct_file, "{line}").unwrap();
        }
        let distinct_entries = parse(&distinct_path, None, &prices()).entries;
        assert_eq!(distinct_entries.len(), 6);
        let mut distinct_dedup = crate::agents::spending::SidechainDedup::default();
        for entry in &distinct_entries {
            assert!(entry.dedup_key.is_some());
            distinct_dedup.insert(entry, ());
        }
        assert_eq!(distinct_dedup.into_counted().len(), 6);

        let keyless_path = dir.path().join("keyless.jsonl");
        let mut keyless_file = std::fs::File::create(&keyless_path).unwrap();
        for line in [
            r#"{"type":"message","timestamp":"2026-06-02T12:00:00.000Z","message":{"role":"assistant","usage":{"input":10,"cost":{"total":0.10}}}}"#,
            r#"{"type":"message","id":"","timestamp":"2026-06-02T12:00:00.000Z","message":{"role":"assistant","usage":{"input":10,"cost":{"total":0.10}}}}"#,
            r#"{"type":"message","id":"   ","timestamp":"2026-06-02T12:00:00.000Z","message":{"role":"assistant","usage":{"input":10,"cost":{"total":0.10}}}}"#,
            r#"{"type":"message","id":123,"timestamp":"2026-06-02T12:00:00.000Z","message":{"role":"assistant","usage":{"input":10,"cost":{"total":0.10}}}}"#,
        ] {
            writeln!(keyless_file, "{line}").unwrap();
        }
        let keyless_entries = parse(&keyless_path, None, &prices()).entries;
        assert_eq!(keyless_entries.len(), 4);
        let mut keyless_dedup = crate::agents::spending::SidechainDedup::default();
        for entry in &keyless_entries {
            assert_eq!(entry.dedup_key, None);
            keyless_dedup.insert(entry, ());
        }
        assert_eq!(keyless_dedup.into_counted().len(), 4);
    }

    #[test]
    fn pi_1_9_1_assistant_duration_ms_produces_response_timing() {
        use crate::agents::spending::{ResponseTiming, SpendWindow};

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("timed.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        for line in [
            r#"{"type":"message","id":"m1","timestamp":"2026-06-02T10:00:00.000Z","message":{"role":"assistant","model":"gpt-5","durationMs":5000,"usage":{"input":100,"output":250,"cost":{"total":0.10}}}}"#,
            r#"{"type":"message","id":"m2","timestamp":"2026-06-02T10:01:00.000Z","message":{"role":"assistant","model":"gpt-5","durationMs":"2000","usage":{"input":100,"output":100,"cost":{"total":0.05}}}}"#,
            r#"{"type":"message","id":"m3","timestamp":"2026-06-02T10:02:00.000Z","message":{"role":"assistant","model":"gpt-5","durationMs":201,"usage":{"input":10,"output":100,"cost":{"total":0.01}}}}"#,
            r#"{"type":"message","id":"m4","timestamp":"2026-06-02T10:03:00.000Z","message":{"role":"assistant","model":"gpt-5","durationMs":300000,"usage":{"input":10,"output":100,"cost":{"total":0.01}}}}"#,
            r#"{"type":"message","id":"m5","timestamp":"2026-06-02T10:04:00.000Z","message":{"role":"assistant","model":"gpt-5","durationMs":5000,"usage":{"input":10,"output":99,"cost":{"total":0.01}}}}"#,
            r#"{"type":"message","id":"m6","timestamp":"2026-06-02T10:05:00.000Z","message":{"role":"assistant","model":"gpt-5","durationMs":200,"usage":{"input":10,"output":200,"cost":{"total":0.01}}}}"#,
            r#"{"type":"message","id":"m7","timestamp":"2026-06-02T10:06:00.000Z","message":{"role":"assistant","model":"gpt-5","durationMs":300001,"usage":{"input":10,"output":200,"cost":{"total":0.01}}}}"#,
            r#"{"type":"message","id":"m8","timestamp":"2026-06-02T10:07:00.000Z","message":{"role":"assistant","model":"gpt-5","usage":{"input":10,"output":200,"cost":{"total":0.01}}}}"#,
            r#"{"type":"message","id":"m9","timestamp":"2026-06-02T10:08:00.000Z","message":{"role":"assistant","model":"gpt-5","durationMs":-500,"usage":{"input":10,"output":200,"cost":{"total":0.01}}}}"#,
            r#"{"type":"message","id":"m10","timestamp":"2026-06-02T10:09:00.000Z","message":{"role":"assistant","model":"gpt-5","durationMs":"bad","usage":{"input":10,"output":200,"cost":{"total":0.01}}}}"#,
            r#"{"type":"message","id":"m11","timestamp":"2026-06-02T10:10:00.000Z","message":{"role":"assistant","model":"pi-priced-model","durationMs":5000,"usage":{"totalTokens":500}}}"#,
            r#"{"type":"message","id":"m12","timestamp":"2026-06-02T10:11:00.000Z","message":{"role":"toolResult","durationMs":5000,"usage":{"output":250,"cost":{"total":0.05}}}}"#,
        ] {
            writeln!(f, "{line}").unwrap();
        }

        let entries = parse(&path, None, &prices()).entries;
        assert_eq!(entries.len(), 12);
        assert_eq!(
            entries[0].timing,
            Some(ResponseTiming {
                ms: 5_000,
                output: 250,
            })
        );
        assert_eq!(
            entries[1].timing,
            Some(ResponseTiming {
                ms: 2_000,
                output: 100,
            })
        );
        assert_eq!(
            entries[2].timing,
            Some(ResponseTiming {
                ms: 201,
                output: 100,
            })
        );
        assert_eq!(
            entries[3].timing,
            Some(ResponseTiming {
                ms: 300_000,
                output: 100,
            })
        );
        for (index, entry) in entries[4..].iter().enumerate() {
            assert_eq!(entry.timing, None, "entry index {}", index + 4);
        }
        assert_eq!(entries[10].output, 500);

        let mut window = SpendWindow::default();
        for timing in entries[0..2].iter().filter_map(|entry| entry.timing) {
            window.timed_ms += timing.ms;
            window.timed_output += timing.output;
        }
        assert_eq!(window.tokens_per_sec(), Some(50));
    }
}
