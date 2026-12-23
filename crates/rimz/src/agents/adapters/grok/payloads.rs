//! Tolerant Grok Build hook payloads.
//!
//! Grok 2.0.x emits both camelCase and snake_case keys in the same JSON
//! envelope. Keep `rename_all = "camelCase"` with no serde aliases so serde
//! ignores the snake_case duplicates instead of rejecting duplicate fields.

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::agents::hook_types::BackgroundTask;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct HookPayload {
    pub(super) session_id: Option<String>,
    pub(super) cwd: Option<String>,
    pub(super) workspace_root: Option<String>,
    /// RFC 3339 dispatch timestamp on the hook wire.
    pub(super) timestamp: Option<String>,
    pub(super) transcript_path: Option<String>,
    pub(super) prompt_id: Option<String>,
    #[serde(deserialize_with = "crate::agents::transcript_fs::deserialize_optional_string_lossy")]
    pub(super) permission_mode: Option<String>,
    pub(super) source: Option<String>,
    pub(super) model_id: Option<String>,
    pub(super) agent_type: Option<String>,
    pub(super) prompt: Option<String>,
    pub(super) tool_name: Option<String>,
    pub(super) tool_use_id: Option<String>,
    pub(super) notification_type: Option<String>,
    pub(super) message: Option<String>,
    pub(super) title: Option<String>,
    pub(super) error: Option<String>,
    pub(super) error_details: Option<String>,
    pub(super) reason: Option<String>,
    pub(super) cancelled_by: Option<String>,
    pub(super) last_assistant_message: Option<String>,
    pub(super) subagent_id: Option<String>,
    pub(super) subagent_type: Option<String>,
    pub(super) description: Option<String>,
    /// In-flight background tasks on a `Stop` payload (`None` when absent,
    /// distinct from `Some([])` when Grok reports an empty list).
    #[serde(deserialize_with = "deserialize_background_tasks")]
    pub(super) background_tasks: Option<Vec<BackgroundTask>>,
    /// Scheduled session crons on a `Stop` payload (doc-derived shape).
    #[serde(deserialize_with = "deserialize_session_crons")]
    pub(super) session_crons: Option<Vec<Value>>,
}

pub(super) fn decode_live_mode(raw: &str) -> Option<crate::agents::LivePermissionMode> {
    use crate::agents::LivePermissionMode;
    match raw.trim() {
        "plan" => Some(LivePermissionMode::Plan),
        "default" => Some(LivePermissionMode::Ask),
        "acceptEdits" => Some(LivePermissionMode::AcceptEdits),
        "auto" => Some(LivePermissionMode::Auto),
        "bypassPermissions" => Some(LivePermissionMode::Yolo),
        _ => None,
    }
}

pub(super) fn decode_end_reason(raw: &str) -> Option<crate::agents::SessionEndReason> {
    use crate::agents::SessionEndReason;
    match raw.trim() {
        "shutdown" => Some(SessionEndReason::Shutdown),
        _ => None,
    }
}

impl HookPayload {
    fn live_mode(&self) -> Option<crate::agents::LivePermissionMode> {
        decode_live_mode(self.permission_mode.as_deref()?)
    }

    pub(super) fn granted_mode(&self) -> Option<crate::agents::PermissionMode> {
        use crate::agents::{LivePermissionMode, PermissionMode};
        match self.live_mode()? {
            LivePermissionMode::Auto => Some(PermissionMode::Auto),
            LivePermissionMode::Ask => Some(PermissionMode::Ask),
            LivePermissionMode::Plan => Some(PermissionMode::Plan),
            LivePermissionMode::Yolo => Some(PermissionMode::Yolo),
            LivePermissionMode::AcceptEdits => None,
        }
    }

    pub(super) fn has_pending_background_work(&self) -> bool {
        self.background_tasks
            .as_deref()
            .is_some_and(|tasks| tasks.iter().any(BackgroundTask::is_pending))
            || self
                .session_crons
                .as_deref()
                .is_some_and(|crons| !crons.is_empty())
    }
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn deserialize_background_tasks<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<BackgroundTask>>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(value.as_array().map(|tasks| {
        tasks
            .iter()
            .filter(|task| task.is_object())
            .map(|task| BackgroundTask {
                id: str_field(task, "id"),
                kind: str_field(task, "type"),
                status: str_field(task, "status"),
                description: str_field(task, "description"),
                command: str_field(task, "command"),
            })
            .collect()
    }))
}

fn deserialize_session_crons<'de, D>(deserializer: D) -> Result<Option<Vec<Value>>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(value.as_array().cloned())
}

pub(super) fn notification_label(payload: &HookPayload) -> Option<&str> {
    payload
        .message
        .as_deref()
        .or(payload.title.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}
