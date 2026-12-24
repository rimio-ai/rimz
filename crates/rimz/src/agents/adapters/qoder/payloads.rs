use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::agents::hook_types::{CompactTrigger, SessionSource};
use crate::agents::transcript_fs::deserialize_optional_string_lossy;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct QoderHook {
    #[serde(deserialize_with = "deserialize_optional_string_lossy")]
    pub(super) session_id: Option<String>,
    #[serde(deserialize_with = "deserialize_source")]
    pub(super) source: SessionSource,
    #[serde(deserialize_with = "deserialize_trigger")]
    pub(super) trigger: CompactTrigger,
    #[serde(deserialize_with = "deserialize_optional_string_lossy")]
    pub(super) reason: Option<String>,
    #[serde(deserialize_with = "deserialize_optional_string_lossy")]
    pub(super) model: Option<String>,
    #[serde(deserialize_with = "deserialize_optional_string_lossy")]
    pub(super) prompt: Option<String>,
    #[serde(deserialize_with = "deserialize_optional_string_lossy")]
    pub(super) tool_name: Option<String>,
    #[serde(deserialize_with = "deserialize_optional_string_lossy")]
    pub(super) tool_use_id: Option<String>,
    #[serde(deserialize_with = "deserialize_optional_string_lossy")]
    pub(super) agent_id: Option<String>,
    #[serde(deserialize_with = "deserialize_optional_string_lossy")]
    pub(super) agent_type: Option<String>,
    #[serde(deserialize_with = "deserialize_optional_string_lossy")]
    pub(super) last_assistant_message: Option<String>,
    #[serde(deserialize_with = "deserialize_stop_error")]
    pub(super) error: QoderStopError,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum QoderStopError {
    RateLimit,
    ServerError,
    Overloaded,
    #[default]
    #[serde(other)]
    Other,
}

fn deserialize_source<'de, D>(deserializer: D) -> Result<SessionSource, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Value::deserialize(deserializer)? {
        Value::Null => SessionSource::Startup,
        value @ Value::String(_) => {
            SessionSource::deserialize(value).unwrap_or(SessionSource::Unknown)
        }
        _ => SessionSource::Unknown,
    })
}

fn deserialize_trigger<'de, D>(deserializer: D) -> Result<CompactTrigger, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Value::deserialize(deserializer)? {
        value @ Value::String(_) => {
            CompactTrigger::deserialize(value).unwrap_or(CompactTrigger::Unknown)
        }
        _ => CompactTrigger::Unknown,
    })
}

fn deserialize_stop_error<'de, D>(deserializer: D) -> Result<QoderStopError, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Value::deserialize(deserializer)? {
        value @ Value::String(_) => {
            QoderStopError::deserialize(value).unwrap_or(QoderStopError::Other)
        }
        _ => QoderStopError::Other,
    })
}
