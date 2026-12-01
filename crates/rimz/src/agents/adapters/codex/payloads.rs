//! Typed input structs for the Codex hook protocol.
//!
//! Structs contain only fields RimZ consumes. All use `#[serde(default)]` so
//! sparse payloads deserialize cleanly; the adapter reads each hook through
//! the one generic [`parse`].

use serde::Deserialize;
use serde_json::{Value, json};

use super::ask::{REQUEST_USER_INPUT_ASYNC_TOOL, REQUEST_USER_INPUT_TOOL};
use crate::agents::hook_types::{CompactTrigger, HookEventCommon, SessionSource};
use crate::agents::payload::{decode_or_default, keep_read_tool_response};

// ── Common ─────────────────────────────────────────────────────────────────

/// Codex-specific wrapper around universal hook identity fields.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CodexCommon {
    #[serde(flatten)]
    pub common: HookEventCommon,
    pub transcript_path: Option<String>,
    pub model: Option<String>,
    pub turn_id: Option<String>,
}

/// Optional identity stamped on hooks that fire inside a Codex child thread.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CodexChildIdentity {
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
}

// ── Per-event input structs ────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CodexSessionStart {
    #[serde(flatten)]
    pub common: CodexCommon,
    pub source: SessionSource,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CodexUserPromptSubmit {
    #[serde(flatten)]
    pub common: CodexCommon,
    #[serde(flatten)]
    pub child: CodexChildIdentity,
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CodexSubagentStart {
    #[serde(flatten)]
    pub common: CodexCommon,
    #[serde(flatten)]
    pub child: CodexChildIdentity,
}

/// Silent lifecycle event carrying `tool_name` and `tool_input` for audit enrichment.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CodexPreToolUse {
    #[serde(flatten)]
    pub common: CodexCommon,
    #[serde(flatten)]
    pub child: CodexChildIdentity,
    pub tool_name: Option<String>,
    pub tool_input: Option<Value>,
}

/// Blocking ask event. `tool_name` and `tool_input` are available in
/// `classify_hook` for naming the waiting kind.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CodexPermissionRequest {
    #[serde(flatten)]
    pub common: CodexCommon,
    #[serde(flatten)]
    pub child: CodexChildIdentity,
    pub tool_name: Option<String>,
    /// Full tool input object; `tool_input.description` (if present) is reached
    /// as `tool_input.get("description")`.
    pub tool_input: Option<Value>,
}

/// Silent lifecycle event. `tool_response` holds what [`read_tool_response`]
/// keeps of the tool's output.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CodexPostToolUse {
    #[serde(flatten)]
    pub common: CodexCommon,
    #[serde(flatten)]
    pub child: CodexChildIdentity,
    pub tool_name: Option<String>,
    pub tool_use_id: Option<String>,
    pub tool_input: Option<Value>,
    pub tool_response: Option<Value>,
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
pub struct CodexSubagentStop {
    #[serde(flatten)]
    pub common: CodexCommon,
    #[serde(flatten)]
    pub child: CodexChildIdentity,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CodexStop {
    pub stop_hook_active: Option<bool>,
    /// Final assistant message text from the completed turn.
    pub last_assistant_message: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CodexPreCompact {
    #[serde(flatten)]
    pub common: CodexCommon,
    #[serde(flatten)]
    pub child: CodexChildIdentity,
    pub trigger: CompactTrigger,
}

/// Fires after conversation compaction completes.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CodexPostCompact {
    #[serde(flatten)]
    pub common: CodexCommon,
    #[serde(flatten)]
    pub child: CodexChildIdentity,
    pub trigger: CompactTrigger,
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

        let subagent: CodexSubagentStop = decode_or_default(&json!({
            "agent_id": "child-1",
            "agent_type": "code-reviewer",
        }));
        assert_eq!(subagent.child.agent_id.as_deref(), Some("child-1"));
        assert_eq!(subagent.child.agent_type.as_deref(), Some("code-reviewer"));
        assert!(
            decode_or_default::<CodexPermissionRequest>(&json!({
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
        assert_eq!(prompt.child.agent_id.as_deref(), Some("child-1"));
        assert_eq!(
            decode_or_default::<CodexPostCompact>(&json!({"trigger": "manual"})).trigger,
            CompactTrigger::Manual
        );
    }

    #[test]
    fn mistyped_unused_hook_keys_preserve_valid_fields() {
        let pre: CodexPreToolUse = decode_or_default(&json!({
            "session_id": "s1",
            "model": "gpt-5.4",
            "tool_name": "Bash",
            "cwd": 123,
            "hook_event_name": 456,
            "permission_mode": true,
            "tool_use_id": 789,
        }));
        assert_eq!(pre.common.common.session_id.as_deref(), Some("s1"));
        assert_eq!(pre.common.model.as_deref(), Some("gpt-5.4"));
        assert_eq!(pre.tool_name.as_deref(), Some("Bash"));

        let stop: CodexSubagentStop = decode_or_default(&json!({
            "session_id": "s1",
            "agent_id": "c1",
            "agent_transcript_path": 1,
            "stop_hook_active": "yes",
            "last_assistant_message": 2,
        }));
        assert_eq!(stop.common.common.session_id.as_deref(), Some("s1"));
        assert_eq!(stop.child.agent_id.as_deref(), Some("c1"));
    }
}
