//! OMP's RimZ-authored hook envelopes.

use serde::Deserialize;
use serde_json::Value;

use crate::agents::context::reading::{CallSplit, ContextReading, Occupancy, OccupancyMeasure};
use crate::agents::context::{
    AgentContext, AgentRateLimits, AgentTokenUsage, RateLimitWindow, WindowSource,
};
use crate::agents::{ContextObservation, non_empty_trimmed};
use crate::transcript::{AskOption, AskQuestion};

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Payload {
    pub session_id: Option<String>,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub stop_reason: Option<String>,
    pub error_message: Option<String>,
    pub last_assistant_message: Option<String>,
    pub will_continue: Option<bool>,
    pub context_window: Option<u64>,
    pub total_tokens: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_write_input_tokens: Option<u64>,
    pub context_is_estimate: Option<bool>,
    pub aborted: Option<bool>,
    pub skipped: Option<bool>,
}

pub(super) fn parse(payload: &Value) -> Payload {
    Deserialize::deserialize(payload).unwrap_or_else(|_| Payload {
        session_id: payload
            .get("session_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        ..Payload::default()
    })
}

#[derive(Deserialize)]
struct QuestionInput {
    questions: Vec<Question>,
}

#[derive(Deserialize)]
struct Question {
    question: String,
    #[serde(default)]
    options: Vec<AskOption>,
    #[serde(default)]
    multi: bool,
}

pub(super) fn questions(input: &Value) -> Vec<AskQuestion> {
    let Ok(input) = QuestionInput::deserialize(input) else {
        return Vec::new();
    };
    input
        .questions
        .into_iter()
        .filter_map(|q| {
            Some(AskQuestion {
                question: non_empty_trimmed(&q.question)?,
                options: q.options,
                multi_select: q.multi,
                has_option_previews: false,
            })
        })
        .collect()
}

pub(super) enum OmpReading {
    Reading(ContextReading),
    Cleared(jiff::Timestamp),
    None,
}

pub(super) fn reading(
    parsed: &Payload,
    payload: &Value,
    event: Option<&str>,
    observed_at: jiff::Timestamp,
) -> OmpReading {
    let exact_pct = payload
        .get("context_pct")
        .or_else(|| payload.get("context_window_pct"))
        .and_then(Value::as_f64)
        .and_then(Occupancy::percent);
    let occ = parsed.total_tokens.map(Occupancy::tokens).or(exact_pct);
    let call = CallSplit::new(
        parsed.input_tokens,
        parsed.cache_write_input_tokens,
        parsed.cache_read_input_tokens,
        parsed.output_tokens,
    )
    .filter(|call| !call.is_zero_input());
    let companion = parsed
        .context_window
        .is_none_or(|window| window == 0)
        .then(|| exact_pct.and_then(Occupancy::as_percent))
        .flatten();
    let is_estimate = parsed.context_is_estimate == Some(true)
        || (event == Some("session_compact") && call.is_none());
    if is_estimate {
        return match occ {
            Some(occ) => OmpReading::Reading(
                ContextReading::post_compaction_estimate(occ, observed_at)
                    .with_optional_companion_percent(companion),
            ),
            None => OmpReading::Cleared(observed_at),
        };
    }
    match (occ, call) {
        (Some(occ), Some(call)) => OmpReading::Reading(
            ContextReading::provider_and_call(occ, call, observed_at)
                .with_optional_companion_percent(companion),
        ),
        (Some(occ), None) => OmpReading::Reading(
            ContextReading::occupancy_only(occ, OccupancyMeasure::ProviderFigure, observed_at)
                .with_optional_companion_percent(companion),
        ),
        (None, Some(call)) => OmpReading::Reading(
            ContextReading::from_call(call, observed_at).with_optional_companion_percent(companion),
        ),
        (None, None) => OmpReading::None,
    }
}

pub(super) fn context(source: &str, payload: &Value) -> Option<ContextObservation> {
    let event = payload.get("hook_event_name").and_then(Value::as_str);
    context_for_event(source, event, payload)
}

pub(super) fn context_for_event(
    source: &str,
    event: Option<&str>,
    payload: &Value,
) -> Option<ContextObservation> {
    let parsed = parse(payload);
    let id = parsed.session_id.clone()?;
    let observed_at = jiff::Timestamp::now();
    let tokens = match reading(&parsed, payload, event, observed_at) {
        OmpReading::Reading(reading) => {
            Some(AgentTokenUsage::from_reading(reading).with_context_window(parsed.context_window))
        }
        OmpReading::Cleared(at) => {
            Some(AgentTokenUsage::cleared(at).with_context_window(parsed.context_window))
        }
        OmpReading::None => parsed
            .context_window
            .map(|window| AgentTokenUsage::default().with_context_window(Some(window))),
    };
    let windows = payload
        .get("rate_limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(window)
        .collect::<Vec<_>>();
    if parsed.model.is_none() && parsed.effort.is_none() && tokens.is_none() && windows.is_empty() {
        return None;
    }
    ContextObservation::new(
        id,
        AgentContext {
            model_id: parsed.model,
            effort: parsed.effort,
            tokens,
            rate_limits: (!windows.is_empty()).then_some(AgentRateLimits { windows }),
            ..AgentContext::new(source, observed_at)
        },
    )
}

fn window(value: &Value) -> Option<RateLimitWindow> {
    let object = value.as_object()?;
    let used_percentage = object
        .get("used_percentage")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map(|v| v.round().clamp(0.0, 100.0) as u8);
    let timestamp = |key| {
        object
            .get(key)
            .and_then(Value::as_i64)
            .and_then(|t| jiff::Timestamp::from_second(t).ok())
    };
    let resets_at = timestamp("resets_at");
    let duration_mins = object
        .get("duration_mins")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    if used_percentage.is_none() && resets_at.is_none() && duration_mins.is_none() {
        return None;
    }
    Some(RateLimitWindow {
        used_percentage,
        resets_at,
        duration_mins,
        observed_at: timestamp("observed_at"),
        source: WindowSource::BestEffort,
        ..RateLimitWindow::default()
    })
}
