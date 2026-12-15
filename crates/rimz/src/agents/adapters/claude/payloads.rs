//! Typed input structs for the Claude Code hook protocol.
//!
//! Structs contain only fields RimZ consumes. Each `decode` reads field by
//! field with exact JSON types so one wrong-typed field never resets sibling
//! fields.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::agents::hook_types::{BackgroundTask, CompactTrigger, HookEventCommon, SessionSource};
use crate::agents::payload::keep_read_tool_response;

fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn non_null_field(value: &Value, key: &str) -> Option<Value> {
    value.get(key).filter(|value| !value.is_null()).cloned()
}

/// Reasoning-effort marker (`effort: { "level": … }`).
#[derive(Debug, Clone, Default)]
pub struct HookEffort {
    pub level: Option<String>,
}

/// Claude-specific common fields: universal [`HookEventCommon`], model id (with
/// optional `[1m]` marker), reasoning effort, and subagent identity.
#[derive(Debug, Clone, Default)]
pub struct ClaudeCommon {
    pub common: HookEventCommon,
    pub model: Option<String>,
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
    pub effort: Option<HookEffort>,
}

impl ClaudeCommon {
    pub(super) fn decode(payload: &Value) -> Self {
        Self {
            common: HookEventCommon {
                session_id: str_field(payload, "session_id"),
            },
            model: str_field(payload, "model"),
            agent_id: str_field(payload, "agent_id"),
            agent_type: str_field(payload, "agent_type"),
            effort: payload
                .get("effort")
                .filter(|value| value.is_object())
                .map(|effort| HookEffort {
                    level: str_field(effort, "level"),
                }),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ClaudeSessionStart {
    pub common: ClaudeCommon,
    pub source: SessionSource,
}

impl ClaudeSessionStart {
    pub(super) fn decode(payload: &Value) -> Self {
        let source = match payload.get("source") {
            None | Some(Value::Null) => SessionSource::Startup,
            Some(value @ Value::String(_)) => {
                SessionSource::deserialize(value).unwrap_or(SessionSource::Unknown)
            }
            Some(_) => SessionSource::Unknown,
        };
        Self {
            common: ClaudeCommon::decode(payload),
            source,
        }
    }
}

/// The one typed payload a Claude hook carries, parsed once per event.
pub(super) enum ClaudeHook {
    SessionStart(ClaudeSessionStart),
    UserPromptSubmit {
        prompt: Option<String>,
    },
    SubagentStart(ClaudeCommon),
    SubagentStop {
        common: ClaudeCommon,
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
    PostCompact(ClaudePostCompact),
    SessionEnd {
        reason: Option<crate::agents::SessionEndReason>,
    },
    Other,
}

pub(super) fn decode_end_reason(raw: &str) -> Option<crate::agents::SessionEndReason> {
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
            "SessionStart" => Self::SessionStart(ClaudeSessionStart::decode(payload)),
            "UserPromptSubmit" => Self::UserPromptSubmit {
                prompt: str_field(payload, "prompt"),
            },
            "SubagentStart" => Self::SubagentStart(ClaudeCommon::decode(payload)),
            "SubagentStop" => Self::SubagentStop {
                common: ClaudeCommon::decode(payload),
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
            "PostCompact" => Self::PostCompact(ClaudePostCompact::decode(payload)),
            "SessionEnd" => Self::SessionEnd {
                reason: str_field(payload, "reason")
                    .as_deref()
                    .and_then(decode_end_reason),
            },
            _ => Self::Other,
        }
    }

    pub(super) fn subagent_common(&self) -> Option<&ClaudeCommon> {
        match self {
            Self::SubagentStart(common) | Self::SubagentStop { common, .. } => Some(common),
            _ => None,
        }
    }
}

/// Silent lifecycle event. `tool_response` holds what [`read_tool_response`]
/// keeps of the tool's output.
#[derive(Debug, Clone, Default)]
pub struct ClaudePostToolUse {
    pub tool_name: Option<String>,
    pub tool_input: Option<Value>,
    pub tool_response: Option<Value>,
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

#[derive(Debug, Clone, Default)]
pub struct ClaudeStop {
    pub common: ClaudeCommon,
    /// In-flight background tasks (Claude Code v2.1.145+). Any pending task
    /// means the main thread parked and will reawaken; `None` when absent on
    /// older builds, which report no task list at all and end the turn.
    pub background_tasks: Option<Vec<BackgroundTask>>,
    /// Whether `session_crons` (Claude Code v2.1.145+) carries any scheduled
    /// wakeup entry, making this `Stop` a park until Claude submits its prompt.
    pub has_session_crons: bool,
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
            common: ClaudeCommon::decode(payload),
            background_tasks,
            has_session_crons,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ClaudePostCompact {
    pub trigger: CompactTrigger,
}

impl ClaudePostCompact {
    pub(super) fn decode(payload: &Value) -> Self {
        Self {
            trigger: payload
                .get("trigger")
                .and_then(|value| CompactTrigger::deserialize(value).ok())
                .unwrap_or(CompactTrigger::Unknown),
        }
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::agents::hook_types::{CompactTrigger, SessionSource};

    /// The parse layer's job beyond serde field-mapping: flatten nested common
    /// fields to depth, fall back on unknown enum variants, tolerate future keys
    /// and sparse payloads, and carry typed vecs / trigger enums.
    #[test]
    fn parse_helpers_flatten_default_and_tolerate_drift() {
        let session = ClaudeSessionStart::decode(&json!({
            "session_id": "sess-1",
            "model": "claude-opus-4-8",
            "source": "startup",
            "future_field_from_anthropic": {"nested": 1},
        }));
        assert_eq!(session.common.common.session_id.as_deref(), Some("sess-1"));
        assert_eq!(session.common.model.as_deref(), Some("claude-opus-4-8"));
        assert_eq!(session.source, SessionSource::Startup);
        // An unknown source variant falls back rather than failing the parse.
        assert_eq!(
            ClaudeSessionStart::decode(&json!({"source": "brand_new_source"})).source,
            SessionSource::Unknown
        );

        let sparse = ClaudeStop::decode(&json!({}));
        assert!(sparse.background_tasks.is_none());
        assert!(!sparse.has_session_crons);
        assert_eq!(sparse.common.common.session_id, None);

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
        assert_eq!(
            stop.common.effort.and_then(|e| e.level).as_deref(),
            Some("high")
        );

        assert_eq!(
            ClaudePostCompact::decode(&json!({"trigger": "manual"})).trigger,
            CompactTrigger::Manual
        );
    }
}
