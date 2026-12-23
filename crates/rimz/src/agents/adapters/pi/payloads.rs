use jiff::Timestamp;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::super::context::{CacheWriteRetention, RateLimitWindow, WindowSource, clamp_pct};

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum PiCompactionReason {
    Manual,
    Threshold,
    Overflow,
    #[serde(other)]
    Unknown,
}

impl PiCompactionReason {
    pub(super) const fn auto_flag(&self) -> Option<bool> {
        match self {
            Self::Manual => Some(false),
            Self::Threshold | Self::Overflow => Some(true),
            Self::Unknown => None,
        }
    }
}

#[derive(Default, Deserialize)]
pub(super) struct PiHookPayload {
    pub session_id: Option<String>,
    pub reason: Option<String>,
    pub session_name: Option<String>,
    pub prompt: Option<String>,
    pub stop_reason: Option<String>,
    pub error_message: Option<String>,
    pub last_assistant_message: Option<String>,
    pub model: Option<String>,
    pub model_provider: Option<String>,
    pub fast: Option<bool>,
    pub provider: Option<String>,
    pub effort: Option<String>,
    pub context_window: Option<u64>,
    pub total_cost_usd: Option<f64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_write_input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_cache_write")]
    pub last_cache_write: Option<CacheWriteRetention>,
    pub compaction_reason: Option<PiCompactionReason>,
    #[serde(
        default,
        alias = "rateLimits",
        deserialize_with = "deserialize_rate_limits"
    )]
    pub rate_limits: Vec<PiRateLimitWindow>,
}

pub(super) fn decode_end_reason(raw: &str) -> Option<crate::agents::SessionEndReason> {
    use crate::agents::SessionEndReason;
    match raw.trim() {
        "quit" => Some(SessionEndReason::UserExit),
        "new" => Some(SessionEndReason::Cleared),
        _ => None,
    }
}

pub(super) fn decode_session_origin(raw: &str) -> Option<crate::agents::SessionOrigin> {
    use crate::agents::SessionOrigin;
    match raw.trim() {
        "startup" | "new" => Some(SessionOrigin::Fresh),
        "fork" => Some(SessionOrigin::Forked),
        _ => None,
    }
}

fn deserialize_cache_write<'de, D>(deserializer: D) -> Result<Option<CacheWriteRetention>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(serde_json::from_value(Value::deserialize(deserializer)?).ok())
}

pub(super) struct PiRateLimitWindow {
    used_percentage: Option<u8>,
    resets_at: Option<Timestamp>,
    duration_mins: Option<u32>,
    observed_at: Option<Timestamp>,
}

impl PiRateLimitWindow {
    pub(super) fn to_domain(&self) -> RateLimitWindow {
        RateLimitWindow {
            used_percentage: self.used_percentage,
            resets_at: self.resets_at,
            duration_mins: self.duration_mins,
            observed_at: self.observed_at,
            source: WindowSource::BestEffort,
            ..Default::default()
        }
    }

    fn from_value(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let used_percentage = clamp_pct(field(object, "used_percentage", "usedPercent").and_then(
            |value| match value {
                Value::Number(number) => number.as_f64(),
                Value::String(raw) => raw.trim().parse::<f64>().ok(),
                _ => None,
            },
        ));
        let resets_at = field(object, "resets_at", "resetsAt").and_then(timestamp_from_value);
        let duration_mins = field(object, "duration_mins", "durationMins")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok());
        let observed_at = field(object, "observed_at", "observedAt").and_then(timestamp_from_value);
        (used_percentage.is_some() || resets_at.is_some() || duration_mins.is_some()).then_some(
            Self {
                used_percentage,
                resets_at,
                duration_mins,
                observed_at,
            },
        )
    }
}

fn deserialize_rate_limits<'de, D>(deserializer: D) -> Result<Vec<PiRateLimitWindow>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(rate_limits_from_value(&value))
}

fn rate_limits_from_value(value: &Value) -> Vec<PiRateLimitWindow> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(PiRateLimitWindow::from_value)
        .collect()
}

fn field<'a>(
    object: &'a serde_json::Map<String, Value>,
    canonical: &str,
    alias: &str,
) -> Option<&'a Value> {
    object.get(canonical).or_else(|| object.get(alias))
}

fn timestamp_from_value(value: &Value) -> Option<Timestamp> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .and_then(|seconds| Timestamp::from_second(seconds).ok()),
        Value::String(raw) => raw.parse::<Timestamp>().ok().or_else(|| {
            raw.trim()
                .parse::<i64>()
                .ok()
                .and_then(|seconds| Timestamp::from_second(seconds).ok())
        }),
        _ => None,
    }
}

pub(super) fn parse_payload(payload: &Value) -> PiHookPayload {
    Deserialize::deserialize(payload).unwrap_or_else(|_| PiHookPayload {
        session_id: payload
            .get("session_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        session_name: payload
            .get("session_name")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        rate_limits: payload
            .get("rate_limits")
            .or_else(|| payload.get("rateLimits"))
            .map(rate_limits_from_value)
            .unwrap_or_default(),
        ..PiHookPayload::default()
    })
}

pub(super) fn agent_end_errored(parsed: &PiHookPayload) -> bool {
    matches!(
        parsed.stop_reason.as_deref(),
        Some("error" | "aborted" | "length")
    ) || parsed
        .error_message
        .as_deref()
        .is_some_and(|message| !message.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agent_end_error_signals() {
        let errored = parse_payload(&json!({ "stop_reason": "error" }));
        assert!(agent_end_errored(&errored));
        let aborted = parse_payload(&json!({ "stop_reason": "aborted" }));
        assert!(agent_end_errored(&aborted));
        let message_only =
            parse_payload(&json!({ "stop_reason": "stop", "error_message": "boom" }));
        assert!(agent_end_errored(&message_only));
        let clean = parse_payload(&json!({ "stop_reason": "stop" }));
        assert!(!agent_end_errored(&clean));
        assert!(!agent_end_errored(&parse_payload(&json!({}))));
    }

    #[test]
    fn pi_1_9_1_length_stop_reason_is_errored() {
        assert!(agent_end_errored(&parse_payload(
            &json!({ "stop_reason": "length" })
        )));
        assert!(!agent_end_errored(&parse_payload(
            &json!({ "stop_reason": "toolUse" })
        )));
        assert!(!agent_end_errored(&parse_payload(&json!({
            "stop_reason": "stop",
            "error_message": "   ",
        }))));
    }

    #[test]
    fn tolerant_parse_degrades_to_the_empty_default() {
        let parsed = parse_payload(&json!("not an object"));
        assert!(parsed.prompt.is_none());
        let priced = parse_payload(&json!({ "total_cost_usd": 0.125 }));
        assert_eq!(priced.total_cost_usd, Some(0.125));
        let typed = parse_payload(&json!({
            "total_cost_usd": "not a number",
            "input_tokens": 10,
            "prompt": "p"
        }));
        assert!(typed.total_cost_usd.is_none());
        assert!(typed.input_tokens.is_none());
        assert!(typed.prompt.is_none());
    }

    #[test]
    fn compaction_reason_maps_manual_and_automatic_causes() {
        for (reason, expected) in [
            ("manual", Some(false)),
            ("threshold", Some(true)),
            ("overflow", Some(true)),
            ("future", None),
        ] {
            let parsed = parse_payload(&json!({ "compaction_reason": reason }));
            assert_eq!(
                parsed
                    .compaction_reason
                    .as_ref()
                    .and_then(PiCompactionReason::auto_flag),
                expected,
                "{reason}"
            );
        }
    }
}
