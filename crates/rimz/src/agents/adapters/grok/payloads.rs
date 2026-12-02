//! Tolerant Grok Build hook payloads.
//!
//! Grok 2.0.x emits both camelCase and snake_case keys in the same JSON
//! envelope. Keep `rename_all = "camelCase"` with no serde aliases so serde
//! ignores the snake_case duplicates instead of rejecting duplicate fields.

use serde::Deserialize;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct HookPayload {
    pub hook_event_name: Option<String>,
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    pub workspace_root: Option<String>,
    /// RFC 3339 dispatch timestamp on the hook wire.
    pub timestamp: Option<String>,
    pub transcript_path: Option<String>,
    pub prompt_id: Option<String>,
    pub source: Option<String>,
    pub model_id: Option<String>,
    pub agent_type: Option<String>,
    pub prompt: Option<String>,
    pub tool_name: Option<String>,
    pub tool_use_id: Option<String>,
    pub notification_type: Option<String>,
    pub message: Option<String>,
    pub title: Option<String>,
    pub level: Option<String>,
    pub error: Option<String>,
    pub error_details: Option<String>,
    pub reason: Option<String>,
    pub cancelled_by: Option<String>,
    pub last_assistant_message: Option<String>,
    pub subagent_id: Option<String>,
    pub subagent_type: Option<String>,
    pub description: Option<String>,
}

pub(super) fn notification_label(payload: &HookPayload) -> Option<&str> {
    payload
        .message
        .as_deref()
        .or(payload.title.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}
