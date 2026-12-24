use std::collections::BTreeMap;
use std::path::Path;

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;

use super::super::{
    AgentTokenUsage, FieldPatch, LocalContextPatch, LocalContextRefresh, LocalContextRefreshCtx,
    LocalTokenPatch, TranscriptStat, read_transcript_tail,
};
use super::paths;
use crate::agents::context::reading::{CallSplit, ContextReading};

#[derive(Debug, Deserialize)]
struct OtelSpanEvent {
    name: Option<String>,
    time: Option<Value>,
    timestamp: Option<Value>,
    #[serde(rename = "timeUnixNano")]
    time_unix_nano: Option<Value>,
    attributes: Option<BTreeMap<String, Value>>,
}

#[derive(Debug, Deserialize)]
struct OtelRecord {
    #[serde(rename = "type")]
    record_type: Option<String>,
    name: Option<String>,
    #[serde(rename = "startTime")]
    start_time: Option<Value>,
    #[serde(rename = "endTime")]
    end_time: Option<Value>,
    #[serde(rename = "hrTime")]
    hr_time: Option<Value>,
    #[serde(rename = "_hrTime")]
    underscore_hr_time: Option<Value>,
    time: Option<Value>,
    timestamp: Option<Value>,
    #[serde(rename = "observedTimestamp")]
    observed_timestamp: Option<Value>,
    #[serde(rename = "timeUnixNano")]
    time_unix_nano: Option<Value>,
    attributes: Option<BTreeMap<String, Value>>,
    events: Option<Vec<OtelSpanEvent>>,
}

#[derive(Debug, PartialEq)]
struct ChatUsage {
    model_id: Option<String>,
    reading: Option<ContextReading>,
    cleared_at: Option<Timestamp>,
}

pub(super) fn refresh(ctx: &LocalContextRefreshCtx<'_>) -> Option<LocalContextRefresh> {
    let prior_otel_path = ctx
        .prior_transcript_path
        .map(Path::new)
        .filter(|path| paths::validated_transcript_path(path, ctx.agent_id).is_none());
    let path = paths::otel_source(prior_otel_path, ctx.login_env)?;
    let stat = ctx.changed_transcript(TranscriptStat::from_path(&path)?)?;
    let usage = latest_chat_usage(&read_transcript_tail(&path)?, ctx.agent_id);
    let model_id = usage
        .as_ref()
        .and_then(|usage| usage.model_id.clone())
        .or_else(|| ctx.model_hint.map(ToOwned::to_owned));
    let tokens = usage.and_then(|usage| match (usage.reading, usage.cleared_at) {
        (Some(reading), _) => Some(AgentTokenUsage::from_reading(reading)),
        (None, Some(at)) => Some(AgentTokenUsage::cleared(at)),
        (None, None) => None,
    });
    Some(LocalContextRefresh {
        context: LocalContextPatch {
            model_id: model_id.map_or(FieldPatch::Keep, FieldPatch::Set),
            tokens: LocalTokenPatch::PreserveEstablished(tokens),
            ..LocalContextPatch::authoritative_current()
        },
        transcript_path: Some(path.to_string_lossy().into_owned()),
        transcript_stat: Some(stat),
        ..LocalContextRefresh::default()
    })
}

fn latest_chat_usage(lines: &str, session_id: &str) -> Option<ChatUsage> {
    let mut latest_model: Option<((i128, usize), String)> = None;
    let mut latest_call: Option<((i128, usize), CallSplit)> = None;
    let mut latest_boundary: Option<(i128, usize)> = None;

    for (index, line) in lines.lines().enumerate() {
        let Ok(record) = serde_json::from_str::<OtelRecord>(line) else {
            continue;
        };
        if record.record_type.as_deref() != Some("span") {
            continue;
        }
        let Some(attributes) = record.attributes.as_ref() else {
            continue;
        };
        if attr_string(attributes, "gen_ai.conversation.id").as_deref() != Some(session_id) {
            continue;
        }
        let span_ts = record_timestamp(&record);
        let operation = attr_string(attributes, "gen_ai.operation.name");
        let name_is_chat = record
            .name
            .as_deref()
            .is_some_and(|name| name == "chat" || name.starts_with("chat "));
        let is_chat = operation.as_deref() == Some("chat") || name_is_chat;

        if let Some(events) = record.events.as_deref() {
            for event in events {
                if !is_compaction_boundary_event(event) {
                    continue;
                }
                let Some(raw_ts) = event_timestamp(event).or(span_ts) else {
                    continue;
                };
                let boundary_ts = if is_chat {
                    span_ts.map_or(raw_ts, |s| raw_ts.max(s))
                } else {
                    raw_ts
                };
                let order = (boundary_ts, index);
                if latest_boundary.is_none_or(|best| order > best) {
                    latest_boundary = Some(order);
                }
            }
        }

        if !is_chat {
            continue;
        }
        let Some(ts) = span_ts else {
            continue;
        };
        let order = (ts, index);
        if let Some(model_id) = attr_string(attributes, "gen_ai.response.model")
            .or_else(|| attr_string(attributes, "gen_ai.request.model"))
            && latest_model.as_ref().is_none_or(|(best, _)| order > *best)
        {
            latest_model = Some((order, model_id));
        }
        if let Some(call) = extract_call_split(attributes)
            && latest_call.as_ref().is_none_or(|(best, _)| order > *best)
        {
            latest_call = Some((order, call));
        }
    }

    let model_id = latest_model.map(|(_, model)| model);
    let reading = latest_call
        .filter(|(call_order, _)| latest_boundary.is_none_or(|boundary| *call_order > boundary))
        .map(|((ts, _), call)| ContextReading::from_call(call, timestamp_from_nanos(ts)));
    let cleared_at = reading
        .is_none()
        .then_some(latest_boundary)
        .flatten()
        .map(|(ts, _)| timestamp_from_nanos(ts));
    (model_id.is_some() || reading.is_some() || cleared_at.is_some()).then_some(ChatUsage {
        model_id,
        reading,
        cleared_at,
    })
}

fn extract_call_split(attributes: &BTreeMap<String, Value>) -> Option<CallSplit> {
    let input_total = attr_u64(attributes, "gen_ai.usage.input_tokens");
    let cache_read = attr_u64(attributes, "gen_ai.usage.cache_read.input_tokens");
    let cache_creation = attr_u64(attributes, "gen_ai.usage.cache_write.input_tokens")
        .or_else(|| attr_u64(attributes, "gen_ai.usage.cache_creation.input_tokens"));
    let output = attr_u64(attributes, "gen_ai.usage.output_tokens");
    let fresh_input = input_total.map(|input| input.saturating_sub(cache_read.unwrap_or(0)));
    CallSplit::new(fresh_input, cache_creation, cache_read, output)
}

fn is_compaction_boundary_event(event: &OtelSpanEvent) -> bool {
    match event.name.as_deref() {
        Some("github.copilot.session.truncation") => true,
        Some("github.copilot.session.compaction_complete") => {
            let failed = event
                .attributes
                .as_ref()
                .and_then(|attrs| attrs.get("github.copilot.success"))
                .is_some_and(|value| match value {
                    Value::Bool(ok) => !ok,
                    Value::String(text) => text.trim().eq_ignore_ascii_case("false"),
                    _ => false,
                });
            !failed
        }
        _ => false,
    }
}

fn event_timestamp(event: &OtelSpanEvent) -> Option<i128> {
    timestamp_parts(event.time.as_ref())
        .or_else(|| timestamp_scalar(event.timestamp.as_ref()))
        .or_else(|| unix_nanos(event.time_unix_nano.as_ref()))
        .or_else(|| timestamp_scalar(event.time.as_ref()))
}

fn timestamp_from_nanos(nanos: i128) -> Timestamp {
    Timestamp::from_nanosecond(nanos).unwrap_or(Timestamp::UNIX_EPOCH)
}

fn attr_string(attributes: &BTreeMap<String, Value>, key: &str) -> Option<String> {
    attributes
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn attr_u64(attributes: &BTreeMap<String, Value>, key: &str) -> Option<u64> {
    value_u64(attributes.get(key)?)
}

fn record_timestamp(record: &OtelRecord) -> Option<i128> {
    timestamp_parts(record.end_time.as_ref())
        .or_else(|| timestamp_parts(record.start_time.as_ref()))
        .or_else(|| timestamp_parts(record.hr_time.as_ref()))
        .or_else(|| timestamp_parts(record.underscore_hr_time.as_ref()))
        .or_else(|| timestamp_parts(record.time.as_ref()))
        .or_else(|| timestamp_scalar(record.timestamp.as_ref()))
        .or_else(|| timestamp_scalar(record.observed_timestamp.as_ref()))
        .or_else(|| unix_nanos(record.time_unix_nano.as_ref()))
}

fn timestamp_parts(value: Option<&Value>) -> Option<i128> {
    let parts = value?.as_array()?;
    let seconds = value_u64(parts.first()?)? as i128;
    let nanos = value_u64(parts.get(1)?)? as i128;
    seconds.checked_mul(1_000_000_000)?.checked_add(nanos)
}

fn timestamp_scalar(value: Option<&Value>) -> Option<i128> {
    if let Some(text) = value?.as_str()
        && let Ok(timestamp) = text.parse::<jiff::Timestamp>()
    {
        return Some(timestamp.as_millisecond() as i128 * 1_000_000);
    }
    let raw = value_u64(value?)? as i128;
    Some(if raw >= 100_000_000_000_000_000 {
        raw
    } else if raw >= 100_000_000_000_000 {
        raw * 1_000
    } else if raw >= 100_000_000_000 {
        raw * 1_000_000
    } else {
        raw * 1_000_000_000
    })
}

fn unix_nanos(value: Option<&Value>) -> Option<i128> {
    Some(value_u64(value?)? as i128)
}

fn value_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(value) => value.as_u64(),
        Value::String(value) => value.trim().parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    const FIXTURE: &str = include_str!("tests/fixtures/otel.jsonl");
    const INTERLEAVED_FIXTURE: &str = include_str!("tests/fixtures/otel-interleaved.jsonl");

    #[test]
    fn captured_chat_span_maps_model_and_latest_call_tokens() {
        let usage = latest_chat_usage(FIXTURE, "session-fixture").unwrap();
        assert_eq!(usage.model_id.as_deref(), Some("gpt-5-mini"));
        assert_eq!(usage.cleared_at, None);
        assert_eq!(
            usage.reading.and_then(|reading| reading.call()),
            CallSplit::new(Some(10_596), None, Some(1_664), Some(140))
        );
        assert!(latest_chat_usage(FIXTURE, "other-session").is_none());
        assert!(!format!("{usage:?}").contains("secret"));
    }

    #[test]
    fn newest_timestamp_wins_with_sparse_numeric_drift() {
        let lines = r#"
{"type":"span","name":"chat requested","timestamp":"2026-07-13T15:13:20Z","attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"s","gen_ai.request.model":"requested","gen_ai.usage.input_tokens":"20","gen_ai.usage.cache_read.input_tokens":"25","gen_ai.usage.cache_creation.input_tokens":"3","gen_ai.usage.output_tokens":"4","gen_ai.input.messages":"secret"}}
{"type":"span","name":"chat resolved","endTime":[1783955603,940841369],"attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"s","gen_ai.request.model":"requested","gen_ai.response.model":"resolved","gen_ai.usage.input_tokens":40,"gen_ai.usage.cache_read.input_tokens":10,"gen_ai.usage.cache_write.input_tokens":"5","gen_ai.usage.output_tokens":6}}
"#;
        let usage = latest_chat_usage(lines, "s").unwrap();
        assert_eq!(usage.model_id.as_deref(), Some("resolved"));
        assert_eq!(usage.cleared_at, None);
        assert_eq!(
            usage.reading.and_then(|reading| reading.call()),
            CallSplit::new(Some(30), Some(5), Some(10), Some(6))
        );
    }

    #[test]
    fn interleaved_shared_file_isolates_sessions_and_tolerates_noise() {
        let usage_a = latest_chat_usage(INTERLEAVED_FIXTURE, "session-a").unwrap();
        assert_eq!(usage_a.model_id.as_deref(), Some("gpt-a-new"));
        assert_eq!(usage_a.cleared_at, None);
        assert_eq!(
            usage_a.reading.and_then(|reading| reading.call()),
            CallSplit::new(Some(90), None, Some(10), Some(11))
        );
        let usage_b = latest_chat_usage(INTERLEAVED_FIXTURE, "session-b").unwrap();
        assert_eq!(usage_b.model_id.as_deref(), Some("gpt-b"));
        assert_eq!(usage_b.cleared_at, None);
        assert_eq!(
            usage_b.reading.and_then(|reading| reading.call()),
            CallSplit::new(Some(35), Some(2), Some(5), Some(7))
        );
    }

    #[test]
    fn rejects_unattributed_and_non_span_records() {
        for line in [
            r#"{"type":"metric","name":"chat x","timestamp":1,"attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"s"}}"#,
            r#"{"type":"log","name":"chat x","timestamp":1,"attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"s"}}"#,
            r#"{"type":"span","name":"invoke_agent","timestamp":1,"attributes":{"gen_ai.operation.name":"invoke_agent","gen_ai.conversation.id":"s"}}"#,
            r#"{"type":"span","name":"chat x","attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"s"}}"#,
        ] {
            assert!(latest_chat_usage(line, "s").is_none(), "{line}");
        }
    }

    #[test]
    fn local_refresh_stat_gates_then_reads_an_appended_matching_span() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.jsonl");
        std::fs::write(&path, FIXTURE).unwrap();
        let pricing = dir.path().join("pricing.json");
        let first = refresh(&LocalContextRefreshCtx {
            open_permission_since: None,
            prior_permission_settle: None,
            login_env: &std::collections::BTreeMap::new(),
            agent_id: "session-fixture",
            model_hint: None,
            prior_session_name: None,
            prior_model_display_name: None,
            current_transcript_path: None,
            prior_transcript_path: Some(path.to_str().unwrap()),
            prior_transcript_stat: None,
            prior_spend_fold: None,
            prior_model_context_limits_key: None,
            shared_pricing_cache_path: &pricing,
        })
        .unwrap();
        assert_eq!(
            first.context.model_id.as_set().map(String::as_str),
            Some("gpt-5-mini")
        );
        let stat = first.transcript_stat.unwrap();
        assert!(
            refresh(&LocalContextRefreshCtx {
                open_permission_since: None,
                prior_permission_settle: None,
                login_env: &std::collections::BTreeMap::new(),
                agent_id: "session-fixture",
                model_hint: None,
                prior_session_name: None,
                prior_model_display_name: None,
                current_transcript_path: None,
                prior_transcript_path: first.transcript_path.as_deref(),
                prior_transcript_stat: Some(&stat),
                prior_spend_fold: None,
                prior_model_context_limits_key: None,
                shared_pricing_cache_path: &pricing,
            })
            .is_none()
        );

        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"type\":\"span\",\"name\":\"chat next\",\"timeUnixNano\":\"1783955606000000000\",\"attributes\":{\"gen_ai.operation.name\":\"chat\",\"gen_ai.conversation.id\":\"session-fixture\",\"gen_ai.response.model\":\"next-model\",\"gen_ai.usage.output_tokens\":1}}\n")
            .unwrap();
        let next = refresh(&LocalContextRefreshCtx {
            open_permission_since: None,
            prior_permission_settle: None,
            login_env: &std::collections::BTreeMap::new(),
            agent_id: "session-fixture",
            model_hint: None,
            prior_session_name: None,
            prior_model_display_name: None,
            current_transcript_path: None,
            prior_transcript_path: first.transcript_path.as_deref(),
            prior_transcript_stat: Some(&stat),
            prior_spend_fold: None,
            prior_model_context_limits_key: None,
            shared_pricing_cache_path: &pricing,
        })
        .unwrap();
        assert_eq!(
            next.context.model_id.as_set().map(String::as_str),
            Some("next-model")
        );
        assert_ne!(next.transcript_stat, Some(stat));
    }

    #[test]
    fn local_refresh_anchors_an_empty_managed_file_then_sees_a_bounded_tail_append() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.jsonl");
        std::fs::write(&path, "").unwrap();
        let pricing = dir.path().join("pricing.json");
        let anchored = refresh(&LocalContextRefreshCtx {
            open_permission_since: None,
            prior_permission_settle: None,
            login_env: &std::collections::BTreeMap::new(),
            agent_id: "session-a",
            model_hint: None,
            prior_session_name: None,
            prior_model_display_name: None,
            current_transcript_path: None,
            prior_transcript_path: Some(path.to_str().unwrap()),
            prior_transcript_stat: None,
            prior_spend_fold: None,
            prior_model_context_limits_key: None,
            shared_pricing_cache_path: &pricing,
        })
        .unwrap();
        assert_eq!(anchored.transcript_path.as_deref(), path.to_str());
        assert!(anchored.context.tokens.as_value().is_none());

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        for _ in 0..2_500 {
            writeln!(file, r#"{{"type":"metric","name":"padding"}}"#).unwrap();
        }
        file.write_all(INTERLEAVED_FIXTURE.as_bytes()).unwrap();

        let refreshed = refresh(&LocalContextRefreshCtx {
            open_permission_since: None,
            prior_permission_settle: None,
            login_env: &std::collections::BTreeMap::new(),
            agent_id: "session-a",
            model_hint: None,
            prior_session_name: None,
            prior_model_display_name: None,
            current_transcript_path: None,
            prior_transcript_path: anchored.transcript_path.as_deref(),
            prior_transcript_stat: anchored.transcript_stat.as_ref(),
            prior_spend_fold: None,
            prior_model_context_limits_key: None,
            shared_pricing_cache_path: &pricing,
        })
        .unwrap();
        assert_eq!(
            refreshed.context.model_id.as_set().map(String::as_str),
            Some("gpt-a-new")
        );
        assert!(refreshed.context.tokens.as_value().is_some());
    }

    #[test]
    fn otel_refresh_drops_pre_compaction_call_and_clears_sidecar_while_keeping_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.jsonl");
        let pricing = dir.path().join("pricing.json");
        let t1 = jiff::Timestamp::from_second(1_783_955_600).unwrap();
        let t2 = jiff::Timestamp::from_second(1_783_955_610).unwrap();
        let t3 = jiff::Timestamp::from_second(1_783_955_620).unwrap();
        let pre_chat = r#"{"type":"span","name":"chat pre","endTime":[1783955600,0],"attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"sess-c","gen_ai.response.model":"gpt-5-mini","gen_ai.usage.input_tokens":10000,"gen_ai.usage.cache_read.input_tokens":1000,"gen_ai.usage.output_tokens":50}}"#;
        let failed_compact = r#"{"type":"span","name":"invoke_agent","endTime":[1783955605,0],"attributes":{"gen_ai.operation.name":"invoke_agent","gen_ai.conversation.id":"sess-c"},"events":[{"name":"github.copilot.session.compaction_complete","time":[1783955605,0],"attributes":{"github.copilot.success":false}}]}"#;
        let ok_compact = r#"{"type":"span","name":"invoke_agent","endTime":[1783955699,0],"attributes":{"gen_ai.operation.name":"invoke_agent","gen_ai.conversation.id":"sess-c"},"events":[{"name":"github.copilot.session.compaction_complete","time":[1783955610,0],"attributes":{"github.copilot.success":true}}]}"#;
        let post_chat = r#"{"type":"span","name":"chat post","endTime":[1783955620,0],"attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"sess-c","gen_ai.response.model":"gpt-5-mini","gen_ai.usage.input_tokens":3000,"gen_ai.usage.cache_read.input_tokens":500,"gen_ai.usage.output_tokens":20}}"#;
        let truncation = r#"{"type":"span","name":"invoke_agent","endTime":[1783955699,0],"attributes":{"gen_ai.operation.name":"invoke_agent","gen_ai.conversation.id":"sess-c"},"events":[{"name":"github.copilot.session.truncation","time":[1783955630,0]}]}"#;

        let run_refresh = |prior_stat: Option<&TranscriptStat>| {
            refresh(&LocalContextRefreshCtx {
                open_permission_since: None,
                prior_permission_settle: None,
                login_env: &std::collections::BTreeMap::new(),
                agent_id: "sess-c",
                model_hint: None,
                prior_session_name: None,
                prior_model_display_name: None,
                current_transcript_path: None,
                prior_transcript_path: Some(path.to_str().unwrap()),
                prior_transcript_stat: prior_stat,
                prior_spend_fold: None,
                prior_model_context_limits_key: None,
                shared_pricing_cache_path: &pricing,
            })
            .unwrap()
        };

        std::fs::write(&path, format!("{pre_chat}\n{failed_compact}\n")).unwrap();
        let first = run_refresh(None);
        let mut record = crate::agents::context::record::AgentContextRecord::new(
            "copilot",
            "sess-c",
            crate::agents::context::AgentContext::new("copilot", t1),
        );
        use crate::agents::capabilities::CoreCapability as _;
        let spec = super::super::CopilotAdapter.spec();
        record.apply_local_refresh(spec, first, t1);
        assert_eq!(
            record
                .context
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.reading())
                .and_then(|reading| reading.occupancy_tokens()),
            Some(10_000)
        );
        assert_eq!(record.context.model_id.as_deref(), Some("gpt-5-mini"));

        std::fs::write(&path, format!("{pre_chat}\n{ok_compact}\n")).unwrap();
        let cleared_refresh = run_refresh(None);
        record.apply_local_refresh(spec, cleared_refresh, t2);
        let cleared_tokens = record.context.tokens.as_ref().unwrap();
        assert_eq!(cleared_tokens.reading(), None);
        assert_eq!(cleared_tokens.explicit_clear_at(), Some(t2));
        assert_eq!(record.context.model_id.as_deref(), Some("gpt-5-mini"));

        std::fs::write(&path, format!("{pre_chat}\n{post_chat}\n{ok_compact}\n")).unwrap();
        let post_refresh = run_refresh(None);
        record.apply_local_refresh(spec, post_refresh, t3);
        assert_eq!(
            record
                .context
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.reading())
                .and_then(|reading| reading.occupancy_tokens()),
            Some(3_000)
        );

        let t4 = jiff::Timestamp::from_second(1_783_955_630).unwrap();
        std::fs::write(&path, format!("{post_chat}\n{truncation}\n")).unwrap();
        let trunc_refresh = run_refresh(None);
        record.apply_local_refresh(spec, trunc_refresh, t4);
        assert_eq!(
            record
                .context
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.reading()),
            None
        );
        assert_eq!(
            record
                .context
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.explicit_clear_at()),
            Some(t4)
        );
    }

    #[test]
    fn otel_zero_input_and_usage_less_spans_do_not_mask_compaction_or_valid_calls() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.jsonl");
        let pricing = dir.path().join("pricing.json");
        let t1 = jiff::Timestamp::from_second(1_783_955_600).unwrap();
        let t2 = jiff::Timestamp::from_second(1_783_955_610).unwrap();
        let t3 = jiff::Timestamp::from_second(1_783_955_620).unwrap();
        let pre_chat = r#"{"type":"span","name":"chat pre","endTime":[1783955600,0],"attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"sess-b3","gen_ai.response.model":"gpt-5-mini","gen_ai.usage.input_tokens":10000,"gen_ai.usage.output_tokens":50}}"#;
        let ok_compact = r#"{"type":"span","name":"invoke_agent","endTime":[1783955699,0],"attributes":{"gen_ai.operation.name":"invoke_agent","gen_ai.conversation.id":"sess-b3"},"events":[{"name":"github.copilot.session.compaction_complete","time":[1783955610,0],"attributes":{"github.copilot.success":true}}]}"#;
        let post_chat = r#"{"type":"span","name":"chat post","endTime":[1783955615,0],"attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"sess-b3","gen_ai.response.model":"gpt-5-mini","gen_ai.usage.input_tokens":3000,"gen_ai.usage.output_tokens":20}}"#;
        let usageless_chat = r#"{"type":"span","name":"chat err","endTime":[1783955620,0],"attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"sess-b3","gen_ai.response.model":"gpt-5-next"}}"#;
        let zero_input_chat = r#"{"type":"span","name":"chat zero","endTime":[1783955625,0],"attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"sess-b3","gen_ai.response.model":"gpt-5-next","gen_ai.usage.input_tokens":0,"gen_ai.usage.output_tokens":50}}"#;

        let run_refresh = || {
            refresh(&LocalContextRefreshCtx {
                open_permission_since: None,
                prior_permission_settle: None,
                login_env: &std::collections::BTreeMap::new(),
                agent_id: "sess-b3",
                model_hint: None,
                prior_session_name: None,
                prior_model_display_name: None,
                current_transcript_path: None,
                prior_transcript_path: Some(path.to_str().unwrap()),
                prior_transcript_stat: None,
                prior_spend_fold: None,
                prior_model_context_limits_key: None,
                shared_pricing_cache_path: &pricing,
            })
            .unwrap()
        };
        use crate::agents::capabilities::CoreCapability as _;
        let spec = super::super::CopilotAdapter.spec();

        let mut record = crate::agents::context::record::AgentContextRecord::new(
            "copilot",
            "sess-b3",
            crate::agents::context::AgentContext::new("copilot", t1),
        );
        std::fs::write(&path, format!("{pre_chat}\n")).unwrap();
        record.apply_local_refresh(spec, run_refresh(), t1);
        assert_eq!(
            record
                .context
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.reading())
                .and_then(|reading| reading.occupancy_tokens()),
            Some(10_000)
        );

        std::fs::write(
            &path,
            format!("{pre_chat}\n{ok_compact}\n{usageless_chat}\n"),
        )
        .unwrap();
        record.apply_local_refresh(spec, run_refresh(), t2);
        let cleared = record.context.tokens.as_ref().unwrap();
        assert_eq!(cleared.reading(), None);
        assert_eq!(cleared.explicit_clear_at(), Some(t2));
        assert_eq!(record.context.model_id.as_deref(), Some("gpt-5-next"));

        std::fs::write(
            &path,
            format!("{pre_chat}\n{ok_compact}\n{post_chat}\n{usageless_chat}\n"),
        )
        .unwrap();
        record.apply_local_refresh(spec, run_refresh(), t3);
        let kept = record.context.tokens.as_ref().unwrap();
        assert_eq!(
            kept.reading()
                .and_then(|reading| reading.occupancy_tokens()),
            Some(3_000)
        );
        assert_eq!(record.context.model_id.as_deref(), Some("gpt-5-next"));

        std::fs::write(&path, format!("{zero_input_chat}\n")).unwrap();
        let mut zero_record = crate::agents::context::record::AgentContextRecord::new(
            "copilot",
            "sess-b3",
            crate::agents::context::AgentContext::new("copilot", t1),
        );
        zero_record.apply_local_refresh(spec, run_refresh(), t1);
        assert_eq!(
            zero_record
                .context
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.reading()),
            None
        );
    }

    #[test]
    fn otel_boundary_tie_breaking_and_model_only_spans_are_pinned() {
        let ts = Timestamp::from_second(1_783_955_610).unwrap();
        let call = r#"{"type":"span","name":"chat","endTime":[1783955610,0],"attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"s","gen_ai.response.model":"gpt-5-mini","gen_ai.usage.input_tokens":500,"gen_ai.usage.output_tokens":20}}"#;
        let boundary = r#"{"type":"span","name":"invoke_agent","endTime":[1783955610,0],"attributes":{"gen_ai.operation.name":"invoke_agent","gen_ai.conversation.id":"s"},"events":[{"name":"github.copilot.session.truncation","time":[1783955610,0]}]}"#;
        let combined = r#"{"type":"span","name":"chat","endTime":[1783955610,0],"attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"s","gen_ai.response.model":"gpt-5-mini","gen_ai.usage.input_tokens":500,"gen_ai.usage.output_tokens":20},"events":[{"name":"github.copilot.session.truncation","time":[1783955610,0]}]}"#;
        let model_only = r#"{"type":"span","name":"chat","endTime":[1783955610,0],"attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":"s","gen_ai.response.model":"gpt-5-mini"}}"#;

        let call_then_boundary = latest_chat_usage(&format!("{call}\n{boundary}\n"), "s").unwrap();
        assert_eq!(call_then_boundary.model_id.as_deref(), Some("gpt-5-mini"));
        assert_eq!(call_then_boundary.reading, None);
        assert_eq!(call_then_boundary.cleared_at, Some(ts));

        let boundary_then_call = latest_chat_usage(&format!("{boundary}\n{call}\n"), "s").unwrap();
        assert_eq!(boundary_then_call.model_id.as_deref(), Some("gpt-5-mini"));
        assert_eq!(
            boundary_then_call
                .reading
                .and_then(|reading| reading.call()),
            CallSplit::new(Some(500), None, None, Some(20))
        );
        assert_eq!(boundary_then_call.cleared_at, None);

        let same_line = latest_chat_usage(combined, "s").unwrap();
        assert_eq!(same_line.model_id.as_deref(), Some("gpt-5-mini"));
        assert_eq!(same_line.reading, None);
        assert_eq!(same_line.cleared_at, Some(ts));

        let model_and_boundary =
            latest_chat_usage(&format!("{model_only}\n{boundary}\n"), "s").unwrap();
        assert_eq!(model_and_boundary.model_id.as_deref(), Some("gpt-5-mini"));
        assert_eq!(model_and_boundary.reading, None);
        assert_eq!(model_and_boundary.cleared_at, Some(ts));
    }

    #[test]
    fn otel_refresh_ignores_provider_transcript_in_prior_slot() {
        let dir = tempfile::tempdir().unwrap();
        let session_dir = dir.path().join("session-state").join("session-fixture");
        std::fs::create_dir_all(&session_dir).unwrap();
        let transcript = session_dir.join("events.jsonl");
        std::fs::write(
            &transcript,
            r#"{"type":"user.message","data":{"content":"hi"}}"#,
        )
        .unwrap();
        let otel_path = dir.path().join("copilot-otel.jsonl");
        std::fs::write(&otel_path, FIXTURE).unwrap();
        let pricing = dir.path().join("pricing.json");
        let login_env = std::collections::BTreeMap::from([(
            "COPILOT_OTEL_FILE_EXPORTER_PATH".to_owned(),
            otel_path.to_string_lossy().into_owned(),
        )]);

        let refreshed = refresh(&LocalContextRefreshCtx {
            open_permission_since: None,
            prior_permission_settle: None,
            login_env: &login_env,
            agent_id: "session-fixture",
            model_hint: None,
            prior_session_name: None,
            prior_model_display_name: None,
            current_transcript_path: None,
            prior_transcript_path: Some(transcript.to_str().unwrap()),
            prior_transcript_stat: None,
            prior_spend_fold: None,
            prior_model_context_limits_key: None,
            shared_pricing_cache_path: &pricing,
        })
        .unwrap();

        assert_eq!(refreshed.transcript_path.as_deref(), otel_path.to_str());
        assert_eq!(
            refreshed.context.model_id.as_set().map(String::as_str),
            Some("gpt-5-mini")
        );
    }
}
