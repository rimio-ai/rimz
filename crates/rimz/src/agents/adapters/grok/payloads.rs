use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::agents::hook_types::BackgroundTask;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct HookPayload {
    pub(super) session_id: Option<String>,
    pub(super) cwd: Option<String>,
    pub(super) workspace_root: Option<String>,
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
    #[serde(deserialize_with = "deserialize_background_tasks")]
    pub(super) background_tasks: Option<Vec<BackgroundTask>>,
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

pub(super) fn raw_permission_mode(parsed: &HookPayload, payload: &Value) -> Option<String> {
    parsed.permission_mode.clone().or_else(|| {
        payload
            .get("permission_mode")
            .and_then(Value::as_str)
            .and_then(crate::agents::non_empty_trimmed)
    })
}

pub(super) fn granted_mode(
    mode: crate::agents::LivePermissionMode,
) -> Option<crate::agents::PermissionMode> {
    use crate::agents::{LivePermissionMode, PermissionMode};
    match mode {
        LivePermissionMode::Auto => Some(PermissionMode::Auto),
        LivePermissionMode::Ask => Some(PermissionMode::Ask),
        LivePermissionMode::Plan => Some(PermissionMode::Plan),
        LivePermissionMode::Yolo => Some(PermissionMode::Yolo),
        LivePermissionMode::AcceptEdits => None,
    }
}

impl HookPayload {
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
    [payload.message.as_deref(), payload.title.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
}
