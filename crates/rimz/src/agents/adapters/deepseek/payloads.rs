//! Resilient serde payload types for RimZ's DeepSeek Cordis plugin hooks.

use serde::Deserialize;
use serde_json::Value;

use crate::agents::non_empty_trimmed;

/// Wire payload emitted by `$DSH_HOME/profiles/dsh-tui/rimz.mjs` to
/// `rimz hooks feed --source deepseek`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct DeepSeekHookPayload {
    pub session_id: Option<String>,
    pub parent_session_id: Option<String>,
    pub child_id: Option<String>,
    pub source: Option<String>,
    pub forked: Option<bool>,
    pub agent_version: Option<String>,
    pub turn: Option<u64>,
    pub prompt: Option<String>,
    pub state_snapshot: Option<bool>,
    pub tool_name: Option<String>,
    pub call_id: Option<String>,
    pub is_error: Option<bool>,
    pub ask_kind: Option<String>,
    pub request_id: Option<String>,
    pub detail: Option<String>,
    pub reason: Option<Value>,
    pub auto: Option<bool>,
    pub failed: Option<bool>,
    pub stop_reason: Option<String>,
    pub last_assistant_message: Option<String>,
}

impl DeepSeekHookPayload {
    /// Extract a string approval reason when `reason` is a plain string.
    pub(super) fn approval_reason(&self) -> Option<String> {
        self.reason
            .as_ref()
            .and_then(Value::as_str)
            .and_then(non_empty_trimmed)
    }
}
