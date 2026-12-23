//! Typed input structs for the Claude Code hook protocol.
//!
//! Structs contain only fields RimZ consumes. Each `decode` reads field by
//! field with exact JSON types so one wrong-typed field never resets sibling
//! fields.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::agents::hook_types::{BackgroundTask, CompactTrigger, SessionSource};
use crate::agents::payload::keep_read_tool_response;

fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn non_null_field(value: &Value, key: &str) -> Option<Value> {
    value.get(key).filter(|value| !value.is_null()).cloned()
}

fn effort_level(payload: &Value) -> Option<String> {
    payload
        .get("effort")
        .and_then(|effort| str_field(effort, "level"))
}

/// The one typed payload a Claude hook carries, parsed once per event.
pub(super) enum ClaudeHook {
    SessionStart {
        source: SessionSource,
        model: Option<String>,
    },
    UserPromptSubmit {
        prompt: Option<String>,
    },
    SubagentStart {
        agent_type: Option<String>,
    },
    SubagentStop {
        agent_type: Option<String>,
        effort: Option<String>,
        agent_transcript_path: Option<String>,
    },
    Stop(ClaudeStop),
    StopFailure {
        error: Option<String>,
        last_assistant_message: Option<String>,
    },
    PreToolUse {
        tool_name: Option<String>,
        tool_input: Option<Value>,
    },
    PostToolUse(ClaudePostToolUse),
    PermissionRequest {
        tool_name: Option<String>,
        granted_mode: Option<crate::agents::PermissionMode>,
    },
    PreCompact,
    PostCompact {
        trigger: CompactTrigger,
    },
    SessionEnd {
        reason: Option<crate::agents::SessionEndReason>,
    },
    Other,
}

fn decode_end_reason(raw: &str) -> Option<crate::agents::SessionEndReason> {
    use crate::agents::SessionEndReason;
    match raw.trim() {
        "prompt_input_exit" => Some(SessionEndReason::UserExit),
        "clear" => Some(SessionEndReason::Cleared),
        "logout" => Some(SessionEndReason::Logout),
        _ => None,
    }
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

fn decode_granted_mode(raw: &str) -> Option<crate::agents::PermissionMode> {
    use crate::agents::{LivePermissionMode, PermissionMode};
    match decode_live_mode(raw)? {
        LivePermissionMode::Auto => Some(PermissionMode::Auto),
        LivePermissionMode::Ask => Some(PermissionMode::Ask),
        LivePermissionMode::Plan => Some(PermissionMode::Plan),
        LivePermissionMode::Yolo => Some(PermissionMode::Yolo),
        LivePermissionMode::AcceptEdits => None,
    }
}

impl ClaudeHook {
    pub(super) fn parse(event_name: &str, payload: &Value) -> Self {
        match event_name {
            "SessionStart" => Self::SessionStart {
                source: match payload.get("source") {
                    None | Some(Value::Null) => SessionSource::Startup,
                    Some(value) => {
                        SessionSource::deserialize(value).unwrap_or(SessionSource::Unknown)
                    }
                },
                model: str_field(payload, "model"),
            },
            "UserPromptSubmit" => Self::UserPromptSubmit {
                prompt: str_field(payload, "prompt"),
            },
            "SubagentStart" => Self::SubagentStart {
                agent_type: str_field(payload, "agent_type"),
            },
            "SubagentStop" => Self::SubagentStop {
                agent_type: str_field(payload, "agent_type"),
                effort: effort_level(payload),
                agent_transcript_path: str_field(payload, "agent_transcript_path"),
            },
            "Stop" => Self::Stop(ClaudeStop::decode(payload)),
            "StopFailure" => Self::StopFailure {
                error: str_field(payload, "error"),
                last_assistant_message: str_field(payload, "last_assistant_message"),
            },
            "PreToolUse" => Self::PreToolUse {
                tool_name: str_field(payload, "tool_name"),
                tool_input: non_null_field(payload, "tool_input"),
            },
            "PostToolUse" => Self::PostToolUse(ClaudePostToolUse::decode(payload)),
            "PermissionRequest" => Self::PermissionRequest {
                tool_name: str_field(payload, "tool_name"),
                granted_mode: str_field(payload, "permission_mode")
                    .as_deref()
                    .and_then(decode_granted_mode),
            },
            "PreCompact" => Self::PreCompact,
            "PostCompact" => Self::PostCompact {
                trigger: payload
                    .get("trigger")
                    .and_then(|value| CompactTrigger::deserialize(value).ok())
                    .unwrap_or(CompactTrigger::Unknown),
            },
            "SessionEnd" => Self::SessionEnd {
                reason: str_field(payload, "reason")
                    .as_deref()
                    .and_then(decode_end_reason),
            },
            _ => Self::Other,
        }
    }

    pub(super) fn subagent_agent_type(&self) -> Option<Option<&str>> {
        match self {
            Self::SubagentStart { agent_type } | Self::SubagentStop { agent_type, .. } => {
                Some(agent_type.as_deref())
            }
            _ => None,
        }
    }
}

/// Silent lifecycle event. `tool_response` holds what [`read_tool_response`]
/// keeps of the tool's output.
pub(super) struct ClaudePostToolUse {
    pub(super) tool_name: Option<String>,
    pub(super) tool_input: Option<Value>,
    pub(super) tool_response: Option<Value>,
}

impl ClaudePostToolUse {
    pub(super) fn decode_raw(payload: &Value) -> Self {
        Self {
            tool_name: str_field(payload, "tool_name"),
            tool_input: non_null_field(payload, "tool_input"),
            tool_response: non_null_field(payload, "tool_response"),
        }
    }

    pub(super) fn decode(payload: &Value) -> Self {
        let mut hook = Self::decode_raw(payload);
        keep_read_tool_response(
            hook.tool_name.as_deref(),
            &mut hook.tool_response,
            read_tool_response,
        );
        hook
    }
}

/// What RimZ reads of a Claude `PostToolUse` response: `AskUserQuestion`
/// answers whole, a `Bash` launch's `backgroundTaskId`, and for every other
/// tool only that a response is present (`{}`).
pub(super) fn read_tool_response(tool_name: &str, response: &Value) -> Option<Value> {
    match tool_name {
        "AskUserQuestion" => None,
        "Bash" => Some(
            response
                .get("backgroundTaskId")
                .map_or_else(|| json!({}), |id| json!({ "backgroundTaskId": id })),
        ),
        _ => Some(json!({})),
    }
}

pub(super) struct ClaudeStop {
    pub(super) effort: Option<String>,
    /// In-flight background tasks (Claude Code v2.1.145+). Any pending task
    /// means the main thread parked and will reawaken; `None` when absent on
    /// older builds, which report no task list at all and end the turn.
    pub(super) background_tasks: Option<Vec<BackgroundTask>>,
    /// Whether `session_crons` (Claude Code v2.1.145+) carries any scheduled
    /// wakeup entry, making this `Stop` a park until Claude submits its prompt.
    pub(super) has_session_crons: bool,
}

impl ClaudeStop {
    pub(super) fn decode(payload: &Value) -> Self {
        let background_tasks = payload
            .get("background_tasks")
            .and_then(Value::as_array)
            .map(|tasks| {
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
            });
        let has_session_crons = payload
            .get("session_crons")
            .and_then(Value::as_array)
            .is_some_and(|crons| !crons.is_empty());
        Self {
            effort: effort_level(payload),
            background_tasks,
            has_session_crons,
        }
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::agents::hook_types::{CompactTrigger, SessionSource};

    #[test]
    fn parse_helpers_flatten_default_and_tolerate_drift() {
        let session = ClaudeHook::parse(
            "SessionStart",
            &json!({
                "session_id": "sess-1",
                "model": "claude-opus-4-8",
                "source": "startup",
                "future_field_from_anthropic": {"nested": 1},
            }),
        );
        assert!(matches!(
            session,
            ClaudeHook::SessionStart {
                source: SessionSource::Startup,
                model: Some(ref model),
            } if model == "claude-opus-4-8"
        ));
        // An unknown source variant falls back rather than failing the parse.
        assert!(matches!(
            ClaudeHook::parse("SessionStart", &json!({"source": "brand_new_source"})),
            ClaudeHook::SessionStart {
                source: SessionSource::Unknown,
                ..
            }
        ));

        let sparse = ClaudeStop::decode(&json!({}));
        assert!(sparse.background_tasks.is_none());
        assert!(!sparse.has_session_crons);
        assert_eq!(sparse.effort, None);

        let stop = ClaudeStop::decode(&json!({
            "background_tasks": [
                {"id": "t1", "status": "running", "description": "linting"},
                {"id": "t2", "status": "completed", "description": "done"}
            ],
            "session_crons": [
                {"id": "cron-1", "schedule": "0 9 * * 1-5", "prompt": "check build"}
            ],
            "effort": {"level": "high"}
        }));
        let tasks = stop.background_tasks.as_deref().unwrap_or_default();
        assert_eq!(tasks.len(), 2);
        assert!(stop.has_session_crons);
        assert_eq!(tasks[0].description.as_deref(), Some("linting"));
        assert_eq!(stop.effort.as_deref(), Some("high"));

        assert!(matches!(
            ClaudeHook::parse("PostCompact", &json!({"trigger": "manual"})),
            ClaudeHook::PostCompact {
                trigger: CompactTrigger::Manual,
            }
        ));
    }
}
