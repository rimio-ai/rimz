//! Typed input structs for the Codex hook protocol.
//!
//! Structs contain only fields RimZ consumes. All use `#[serde(default)]` so
//! sparse payloads deserialize cleanly; the adapter reads each hook through
//! `CodexHook::parse`.

use serde::Deserialize;
use serde_json::{Value, json};

use super::ask::{REQUEST_USER_INPUT_ASYNC_TOOL, REQUEST_USER_INPUT_TOOL};
use crate::agents::hook_types::{CompactTrigger, HookEventCommon, SessionSource};
use crate::agents::payload::{decode_or_default, keep_read_tool_response};

// ── Common ─────────────────────────────────────────────────────────────────

/// Codex-specific wrapper around universal hook identity fields.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct CodexCommon {
    #[serde(flatten)]
    pub(super) common: HookEventCommon,
    pub(super) transcript_path: Option<String>,
    pub(super) model: Option<String>,
    pub(super) turn_id: Option<String>,
}

/// Optional identity stamped on hooks that fire inside a Codex child thread.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct CodexChildIdentity {
    pub(super) agent_id: Option<String>,
    pub(super) agent_type: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct CodexThread {
    #[serde(flatten)]
    pub(super) common: CodexCommon,
    #[serde(flatten)]
    pub(super) identity: CodexChildIdentity,
}

impl CodexThread {
    pub(super) fn is_distinct(&self) -> bool {
        let child = self
            .identity
            .agent_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let parent = self
            .common
            .common
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        matches!((child, parent), (Some(child), Some(parent)) if child != parent)
    }
}

// ── Per-event input structs ────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct CodexSessionStart {
    #[serde(flatten)]
    pub(super) common: CodexCommon,
    pub(super) source: SessionSource,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct CodexUserPromptSubmit {
    #[serde(flatten)]
    pub(super) thread: CodexThread,
    pub(super) prompt: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct CodexToolCall {
    #[serde(flatten)]
    pub(super) thread: CodexThread,
    pub(super) tool_name: Option<String>,
    pub(super) tool_input: Option<Value>,
}

/// Silent lifecycle event. `tool_response` holds what [`read_tool_response`]
/// keeps of the tool's output.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct CodexPostToolUse {
    #[serde(flatten)]
    pub(super) thread: CodexThread,
    pub(super) tool_name: Option<String>,
    pub(super) tool_use_id: Option<String>,
    pub(super) tool_input: Option<Value>,
    pub(super) tool_response: Option<Value>,
}

impl CodexPostToolUse {
    pub(super) fn decode(payload: &Value) -> Self {
        let mut hook: Self = decode_or_default(payload);
        keep_read_tool_response(
            hook.tool_name.as_deref(),
            &mut hook.tool_response,
            read_tool_response,
        );
        hook
    }
}

/// What RimZ reads of a Codex `PostToolUse` response, the keep rule both the
/// feed and the decode apply: both question tools whole (each response stays
/// the JSON string its reader parses), and for every other tool only that a
/// response is present, which the empty object keeps.
pub(super) fn read_tool_response(tool_name: &str, _response: &Value) -> Option<Value> {
    match tool_name {
        REQUEST_USER_INPUT_TOOL | REQUEST_USER_INPUT_ASYNC_TOOL => None,
        _ => Some(json!({})),
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct CodexStop {
    pub(super) stop_hook_active: Option<bool>,
    /// Final assistant message text from the completed turn.
    pub(super) last_assistant_message: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct CodexCompaction {
    #[serde(flatten)]
    pub(super) thread: CodexThread,
    pub(super) trigger: CompactTrigger,
}

/// One Codex hook payload, parsed once by event name: exactly one typed
/// payload, or none for `Interrupt` and names this adapter does not type.
pub(super) enum CodexHook {
    SessionStart(CodexSessionStart),
    UserPromptSubmit(CodexUserPromptSubmit),
    SubagentStart(CodexThread),
    SubagentStop(CodexThread),
    PreToolUse(CodexToolCall),
    PermissionRequest(CodexToolCall),
    PostToolUse(CodexPostToolUse),
    PreCompact(CodexCompaction),
    PostCompact(CodexCompaction),
    Stop(CodexStop),
    Interrupt,
    Other,
}

impl CodexHook {
    pub(super) fn parse(event_name: &str, payload: &Value) -> Self {
        match event_name {
            "SessionStart" => Self::SessionStart(decode_or_default(payload)),
            "UserPromptSubmit" => Self::UserPromptSubmit(decode_or_default(payload)),
            "SubagentStart" => Self::SubagentStart(decode_or_default(payload)),
            "SubagentStop" => Self::SubagentStop(decode_or_default(payload)),
            "PreToolUse" => Self::PreToolUse(decode_or_default(payload)),
            "PermissionRequest" => Self::PermissionRequest(decode_or_default(payload)),
            "PostToolUse" => Self::PostToolUse(CodexPostToolUse::decode(payload)),
            "PreCompact" => Self::PreCompact(decode_or_default(payload)),
            "PostCompact" => Self::PostCompact(decode_or_default(payload)),
            "Stop" => Self::Stop(decode_or_default(payload)),
            "Interrupt" => Self::Interrupt,
            _ => Self::Other,
        }
    }

    pub(super) fn is_side_conversation_start(&self) -> bool {
        matches!(
            self,
            Self::SessionStart(start)
                if start.source == SessionSource::Fork
                    && start.common.transcript_path.as_deref().is_none_or(str::is_empty)
        )
    }

    pub(super) fn child(&self) -> Option<&CodexThread> {
        match self {
            Self::SubagentStart(thread) | Self::SubagentStop(thread) => Some(thread),
            Self::UserPromptSubmit(p) => Some(&p.thread),
            Self::PreToolUse(p) | Self::PermissionRequest(p) => Some(&p.thread),
            Self::PostToolUse(p) => Some(&p.thread),
            Self::PreCompact(p) | Self::PostCompact(p) => Some(&p.thread),
            Self::SessionStart(_) | Self::Stop(_) | Self::Interrupt | Self::Other => None,
        }
    }

    pub(super) fn distinct_child_id(&self) -> Option<&str> {
        let child = self.child()?;
        child
            .is_distinct()
            .then_some(child.identity.agent_id.as_deref())
            .flatten()
    }

    pub(super) fn hook_model(&self) -> Option<String> {
        match self {
            Self::SessionStart(session) => session.common.model.clone(),
            _ => self.child()?.common.model.clone(),
        }
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::agents::hook_types::{CompactTrigger, SessionSource};
    use crate::agents::payload::decode_or_default;

    #[test]
    fn wire_catalog_parses_flatten_depth_enums_and_tolerates_drift() {
        // The doubly-flattened common fields reach through `common.common`, an
        // unknown future field is ignored, and the session-source enum maps.
        let session: CodexSessionStart = decode_or_default(&json!({
            "session_id": "s1",
            "source": "startup",
            "future_openai_field": true,
        }));
        assert_eq!(session.source, SessionSource::Startup);
        assert_eq!(
            decode_or_default::<CodexSessionStart>(&json!({"source": "compact"})).source,
            SessionSource::Compact
        );

        // `#[serde(default)]` makes a sparse payload deserialize cleanly.
        let sparse: CodexStop = decode_or_default(&json!({}));
        assert_eq!(sparse.last_assistant_message, None);

        let subagent: CodexThread = decode_or_default(&json!({
            "agent_id": "child-1",
            "agent_type": "code-reviewer",
        }));
        assert_eq!(subagent.identity.agent_id.as_deref(), Some("child-1"));
        assert_eq!(
            subagent.identity.agent_type.as_deref(),
            Some("code-reviewer")
        );
        assert!(
            decode_or_default::<CodexToolCall>(&json!({
                "session_id": "root",
                "agent_id": "child-1",
                "agent_type": "reviewer",
                "tool_name": "Bash",
                "tool_input": {"command": "rm -rf /"}
            }))
            .tool_input
            .is_some()
        );
        let prompt: CodexUserPromptSubmit = decode_or_default(&json!({
            "session_id": "root",
            "agent_id": "child-1",
            "agent_type": "reviewer",
            "prompt": "continue"
        }));
        assert_eq!(prompt.thread.identity.agent_id.as_deref(), Some("child-1"));
        assert_eq!(
            decode_or_default::<CodexCompaction>(&json!({"trigger": "manual"})).trigger,
            CompactTrigger::Manual
        );
    }

    #[test]
    fn mistyped_unused_hook_keys_preserve_valid_fields() {
        let pre: CodexToolCall = decode_or_default(&json!({
            "session_id": "s1",
            "model": "gpt-5.4",
            "tool_name": "Bash",
            "cwd": 123,
            "hook_event_name": 456,
            "permission_mode": true,
            "tool_use_id": 789,
        }));
        assert_eq!(pre.thread.common.common.session_id.as_deref(), Some("s1"));
        assert_eq!(pre.thread.common.model.as_deref(), Some("gpt-5.4"));
        assert_eq!(pre.tool_name.as_deref(), Some("Bash"));

        let stop: CodexThread = decode_or_default(&json!({
            "session_id": "s1",
            "agent_id": "c1",
            "agent_transcript_path": 1,
            "stop_hook_active": "yes",
            "last_assistant_message": 2,
        }));
        assert_eq!(stop.common.common.session_id.as_deref(), Some("s1"));
        assert_eq!(stop.identity.agent_id.as_deref(), Some("c1"));
    }
}
