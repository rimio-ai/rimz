use jiff::Timestamp;
#[cfg(test)]
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::agents::account::WindowSpan;
use crate::agents::context::reading::{
    CallSplit, ContextReading, Occupancy, OccupancyMeasure, positive_window,
};
use crate::agents::context::{
    AgentContext, AgentCost, AgentCurrentUsage, AgentPullRequest, AgentRateLimits, AgentTokenUsage,
    AgentTurnError, RateLimitWindow, RateLimitWindowScope, TurnErrorClass, WindowSource,
    cap_turn_error_label,
};
use crate::agents::{
    payload::non_empty_trimmed,
    sanitize_user_prompt,
    transcript::{TranscriptMessage, TranscriptRole},
    version::CliVersion,
};

const PERCENTAGES_MEASURE_AUTO_COMPACT_WINDOW_SINCE: CliVersion = CliVersion::new(2, 1, 336);

#[cfg(test)]
#[derive(Deserialize)]
pub(super) struct StatuslinePayload(Map<String, Value>);

fn map_obj<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a Map<String, Value>> {
    map.get(key).and_then(Value::as_object)
}

fn map_str(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn map_bool(map: &Map<String, Value>, key: &str) -> Option<bool> {
    map.get(key).and_then(Value::as_bool)
}

fn map_u64(map: &Map<String, Value>, key: &str) -> Option<u64> {
    map.get(key).and_then(Value::as_u64)
}

fn map_f64(map: &Map<String, Value>, key: &str) -> Option<f64> {
    map.get(key).and_then(Value::as_f64)
}

fn non_empty<T: Default + PartialEq>(value: T) -> Option<T> {
    (value != T::default()).then_some(value)
}

fn parse_rate_window(limits: &Map<String, Value>, kind: &str) -> Option<RateLimitWindow> {
    let window = map_obj(limits, kind)?;
    let resets_at = window
        .get("resets_at")
        .and_then(Value::as_i64)
        .and_then(|secs| Timestamp::from_second(secs).ok());
    rate_window(kind, map_f64(window, "used_percentage"), resets_at)
}

pub(super) fn rate_window(
    kind: &str,
    used_percentage: Option<f64>,
    resets_at: Option<Timestamp>,
) -> Option<RateLimitWindow> {
    let (duration_mins, scope) = match kind {
        "five_hour" => (Some(WindowSpan::FiveHour.minutes()), None),
        "seven_day" => (Some(WindowSpan::SevenDay.minutes()), None),
        "spend_limit" => (
            None,
            Some(RateLimitWindowScope {
                id: "spend".to_owned(),
                label: "$".to_owned(),
            }),
        ),
        _ => return None,
    };
    Some(RateLimitWindow {
        scope,
        ..super::account::budget_window(
            used_percentage,
            resets_at,
            duration_mins,
            WindowSource::BestEffort,
        )?
    })
}

pub(super) fn api_error_verdict(
    error: Option<&str>,
    status: Option<u64>,
    label: Option<&str>,
) -> Option<TurnErrorClass> {
    if label.is_some_and(crate::agents::context::names_spend_limit) {
        return None;
    }
    match (error.map(str::trim), status) {
        (Some("oauth_org_not_allowed" | "billing_error"), _) => Some(TurnErrorClass::NotEntitled),
        (Some("rate_limit"), _) | (_, Some(429)) => Some(TurnErrorClass::PausedRateLimit),
        (Some("overloaded" | "server_error"), _) => Some(TurnErrorClass::PausedOverloaded),
        _ => None,
    }
}

pub(super) enum RestingTurnOutcome {
    Interrupted(Timestamp),
    Died(AgentTurnError),
}

enum TranscriptScope<'a> {
    Root,
    Subagent(&'a str),
}

#[cfg(test)]
pub(super) fn detect_turn_error(tail: &str) -> Option<AgentTurnError> {
    match detect_resting_turn_outcome(tail, TranscriptScope::Root) {
        Some(RestingTurnOutcome::Died(error)) => Some(error),
        Some(RestingTurnOutcome::Interrupted(_)) | None => None,
    }
}

#[cfg(test)]
pub(super) fn detect_turn_interrupted(tail: &str) -> Option<Timestamp> {
    match detect_resting_turn_outcome(tail, TranscriptScope::Root) {
        Some(RestingTurnOutcome::Interrupted(at)) => Some(at),
        Some(RestingTurnOutcome::Died(_)) | None => None,
    }
}

pub(super) fn detect_resting_turn(tail: &str) -> Option<RestingTurnOutcome> {
    detect_resting_turn_outcome(tail, TranscriptScope::Root)
}

pub(super) fn tool_result_recorded(tail: &str, tool_use_id: &str) -> bool {
    tail.lines()
        .rev()
        .filter_map(|line| conversation_entry(line, &TranscriptScope::Root))
        .any(|entry| {
            entry.get("type").and_then(Value::as_str) == Some("user")
                && has_tool_result(&entry, Some(tool_use_id))
        })
}

pub(super) fn detect_subagent_interrupted(tail: &str, agent_id: &str) -> bool {
    matches!(
        detect_resting_turn_outcome(tail, TranscriptScope::Subagent(agent_id)),
        Some(RestingTurnOutcome::Interrupted(_))
    )
}

fn detect_resting_turn_outcome(
    tail: &str,
    scope: TranscriptScope<'_>,
) -> Option<RestingTurnOutcome> {
    let mut records = conversation_records(tail, scope);
    let (value, at) = records.next()?;
    let at = at?;
    if denial_ends_turn(&value) {
        return Some(RestingTurnOutcome::Died(turn_ending_denial(
            &value, at, records,
        )));
    }
    let entry_type = value.get("type").and_then(Value::as_str);
    if entry_type == Some("assistant")
        && value.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true)
    {
        let label = turn_error_label(&value);
        let verdict = api_error_verdict(
            value.get("error").and_then(Value::as_str),
            value.get("apiErrorStatus").and_then(Value::as_u64),
            label.as_deref(),
        );
        return Some(RestingTurnOutcome::Died(AgentTurnError::classified(
            at, label, verdict,
        )));
    }
    if entry_type == Some("user")
        && conversation_text(&value)
            .is_some_and(|text| text.starts_with("[Request interrupted by user"))
    {
        return Some(RestingTurnOutcome::Interrupted(at));
    }
    None
}

fn conversation_records<'a>(
    tail: &'a str,
    scope: TranscriptScope<'a>,
) -> impl Iterator<Item = (Value, Option<Timestamp>)> + 'a {
    tail.lines().rev().filter_map(move |line| {
        let value = conversation_entry(line, &scope)?;
        if !matches!(
            value.get("type").and_then(Value::as_str),
            Some("assistant" | "user")
        ) {
            return None;
        }
        let at = timestamp(&value);
        Some((value, at))
    })
}

const NO_VERDICT_REASON: &str = "classifier:auto-mode:no-verdict";

fn denial_ends_turn(entry: &Value) -> bool {
    entry.get("type").and_then(Value::as_str) == Some("user")
        && entry.get("toolDenialEndsTurn").and_then(Value::as_bool) == Some(true)
}

fn turn_ending_denial(
    newest: &Value,
    at: Timestamp,
    older: impl Iterator<Item = (Value, Option<Timestamp>)>,
) -> AgentTurnError {
    let older: Vec<Value> = older
        .map(|(entry, _)| entry)
        .take_while(denial_ends_turn)
        .collect();
    fn decision<'a>(entry: &'a Value, field: &str) -> Option<&'a str> {
        entry.get("permissionDecision")?.get(field)?.as_str()
    }
    let run = || std::iter::once(newest).chain(&older);
    let outage = run().find(|entry| decision(entry, "reasonCode") == Some(NO_VERDICT_REASON));
    let refusal =
        outage.or_else(|| run().rfind(|entry| decision(entry, "decision") == Some("reject")));
    let verdict = if outage.is_some() {
        TurnErrorClass::PausedOverloaded
    } else {
        TurnErrorClass::Failed
    };
    AgentTurnError::classified(
        at,
        tool_result_label(refusal.unwrap_or(newest)),
        Some(verdict),
    )
}

fn tool_result_label(entry: &Value) -> Option<String> {
    let result = entry
        .get("message")?
        .get("content")?
        .as_array()?
        .iter()
        .find(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))?;
    first_text_label(result.get("content")?)
}

fn first_text_label(content: &Value) -> Option<String> {
    match content {
        Value::String(text) => cap_turn_error_label(text),
        Value::Array(blocks) => blocks.iter().find_map(|block| {
            block
                .get("text")
                .and_then(Value::as_str)
                .and_then(cap_turn_error_label)
        }),
        _ => None,
    }
}

pub(super) fn last_assistant_message(tail: &str) -> Option<String> {
    for line in tail.lines().rev() {
        let Some(value) = conversation_entry(line, &TranscriptScope::Root) else {
            continue;
        };
        let entry_type = value.get("type").and_then(Value::as_str);
        if !matches!(entry_type, Some("assistant" | "user")) {
            continue;
        }
        if entry_type == Some("user") {
            if value.get("isMeta").and_then(Value::as_bool) == Some(true)
                || has_tool_result(&value, None)
            {
                continue;
            }
            return None;
        }
        if value.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        if let Some(text) = conversation_text(&value) {
            return Some(text);
        }
    }
    None
}

const INTERRUPT_MARKERS: [&str; 2] = [
    "[Request interrupted by user]",
    "[Request interrupted by user for tool use]",
];

pub(super) fn parse_messages(lines: &str) -> Vec<TranscriptMessage> {
    lines
        .lines()
        .filter_map(|line| {
            let value = conversation_entry(line, &TranscriptScope::Root)?;
            let (role, text) = match value.get("type").and_then(Value::as_str) {
                Some("user") if value.get("isMeta").and_then(Value::as_bool) != Some(true) => {
                    let raw = conversation_text(&value)?;
                    if INTERRUPT_MARKERS.contains(&raw.as_str()) {
                        return None;
                    }
                    (TranscriptRole::User, sanitize_user_prompt(Some(&raw))?)
                }
                Some("assistant")
                    if value.get("isApiErrorMessage").and_then(Value::as_bool) != Some(true) =>
                {
                    (TranscriptRole::Assistant, conversation_text(&value)?)
                }
                _ => return None,
            };
            Some(TranscriptMessage {
                role,
                at: timestamp(&value),
                text,
            })
        })
        .collect()
}

fn conversation_entry(line: &str, scope: &TranscriptScope<'_>) -> Option<Value> {
    let value = serde_json::from_str::<Value>(line.trim()).ok()?;
    let in_scope = match *scope {
        TranscriptScope::Root => value.get("isSidechain").and_then(Value::as_bool) != Some(true),
        TranscriptScope::Subagent(agent_id) => {
            value.get("agentId").and_then(Value::as_str) == Some(agent_id)
        }
    };
    in_scope.then_some(value)
}

pub(super) fn turn_error_label(entry: &Value) -> Option<String> {
    first_text_label(entry.get("message")?.get("content")?)
}

fn conversation_text(entry: &Value) -> Option<String> {
    match entry.get("message")?.get("content")? {
        Value::String(text) => non_empty_trimmed(text),
        Value::Array(blocks) => {
            let text = blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}

fn has_tool_result(entry: &Value, tool_use_id: Option<&str>) -> bool {
    entry
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
        .is_some_and(|blocks| {
            blocks.iter().any(|block| {
                block.get("type").and_then(Value::as_str) == Some("tool_result")
                    && tool_use_id.is_none_or(|id| {
                        block.get("tool_use_id").and_then(Value::as_str) == Some(id)
                    })
            })
        })
}

fn timestamp(entry: &Value) -> Option<Timestamp> {
    entry
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|raw| raw.parse().ok())
}

pub(super) fn parse_context(
    payload: &Value,
    source: &str,
    observed_at: Timestamp,
) -> Option<(String, AgentContext)> {
    let fields = payload.as_object()?;
    let session_id = fields
        .get("session_id")
        .and_then(Value::as_str)
        .and_then(non_empty_trimmed)?;
    Some((session_id, context_from_fields(fields, source, observed_at)))
}

fn context_from_fields(
    fields: &Map<String, Value>,
    source: &str,
    observed_at: Timestamp,
) -> AgentContext {
    let model = map_obj(fields, "model");
    let cost = map_obj(fields, "cost").and_then(|cost| {
        non_empty(AgentCost {
            total_cost_usd: map_f64(cost, "total_cost_usd"),
            total_duration_ms: map_u64(cost, "total_duration_ms"),
            total_api_duration_ms: map_u64(cost, "total_api_duration_ms"),
            total_lines_added: map_u64(cost, "total_lines_added"),
            total_lines_removed: map_u64(cost, "total_lines_removed"),
            ..AgentCost::default()
        })
    });
    let agent_version = map_str(fields, "version");
    let percentages_measure_auto_compact_window = agent_version
        .as_deref()
        .and_then(|version| version.parse::<CliVersion>().ok())
        .is_some_and(|version| version >= PERCENTAGES_MEASURE_AUTO_COMPACT_WINDOW_SINCE);
    let tokens = map_obj(fields, "context_window").and_then(|cw| {
        let window = map_u64(cw, "context_window_size");
        let raw_usage = map_obj(cw, "current_usage").map(|usage| AgentCurrentUsage {
            input_tokens: map_u64(usage, "input_tokens"),
            output_tokens: map_u64(usage, "output_tokens"),
            cache_creation_input_tokens: map_u64(usage, "cache_creation_input_tokens"),
            cache_read_input_tokens: map_u64(usage, "cache_read_input_tokens"),
        });
        let raw_pct = map_f64(cw, "used_percentage")
            .filter(|pct| pct.is_finite())
            .map(|pct| pct.clamp(0.0, 100.0));
        let nonzero_call = raw_usage.as_ref().and_then(CallSplit::from_current_usage);
        let reading = if let Some(call) = nonzero_call {
            let companion = raw_pct.filter(|_| {
                positive_window(window).is_none() && !percentages_measure_auto_compact_window
            });
            Some(
                ContextReading::from_call(call, observed_at)
                    .with_optional_companion_percent(companion),
            )
        } else if let Some(pct) = raw_pct {
            let allow_pct = !percentages_measure_auto_compact_window
                || (pct == 0.0
                    && raw_usage.as_ref().is_some_and(AgentCurrentUsage::is_zero)
                    && positive_window(window).is_some());
            allow_pct
                .then(|| Occupancy::percent(pct))
                .flatten()
                .map(|occ| {
                    ContextReading::occupancy_only(
                        occ,
                        OccupancyMeasure::ProviderFigure,
                        observed_at,
                    )
                })
        } else {
            None
        };
        match reading {
            Some(reading) => {
                Some(AgentTokenUsage::from_reading(reading).with_context_window(window))
            }
            None if window.is_some() => {
                Some(AgentTokenUsage::default().with_context_window(window))
            }
            None => None,
        }
    });
    let windows: Vec<RateLimitWindow> = map_obj(fields, "rate_limits")
        .into_iter()
        .flat_map(|limits| {
            ["five_hour", "seven_day", "spend_limit"]
                .into_iter()
                .filter_map(|kind| parse_rate_window(limits, kind))
        })
        .collect();
    let rate_limits =
        (!windows.is_empty()).then(|| AgentRateLimits { windows }.stamped_at(observed_at));
    let pr = map_obj(fields, "pr").and_then(|pr| {
        non_empty(AgentPullRequest {
            number: map_u64(pr, "number"),
            url: map_str(pr, "url"),
            review_state: map_str(pr, "review_state"),
        })
    });
    AgentContext {
        session_name: map_str(fields, "session_name"),
        model_id: model.and_then(|model| map_str(model, "id")),
        model_display_name: model.and_then(|model| map_str(model, "display_name")),
        effort: map_obj(fields, "effort")
            .and_then(|effort| effort.get("level").and_then(Value::as_str))
            .and_then(non_empty_trimmed),
        fast: map_bool(fields, "fast_mode"),
        permission_mode: map_str(fields, "permission_mode")
            .as_deref()
            .and_then(super::payloads::decode_live_mode),
        thinking_enabled: map_obj(fields, "thinking").and_then(|t| map_bool(t, "enabled")),
        output_style: map_obj(fields, "output_style").and_then(|o| map_str(o, "name")),
        vim_mode: map_obj(fields, "vim").and_then(|vim| map_str(vim, "mode")),
        agent_version,
        exceeds_200k_tokens: map_bool(fields, "exceeds_200k_tokens"),
        cost,
        tokens,
        rate_limits,
        pr,
        ..AgentContext::new(source, observed_at)
    }
}

#[cfg(test)]
impl StatuslinePayload {
    pub(super) fn into_context(self, source: &str, observed_at: Timestamp) -> AgentContext {
        context_from_fields(&self.0, source, observed_at)
    }
}

#[cfg(test)]
mod tests;
