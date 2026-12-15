//! Agent hook-payload fixtures.

use rimz::EventEnvelope;
use rimz::agents::lifecycle::LifecycleSignal;
use rimz::agents::{AgentLifecycleObservation, LaunchParams};
use rimz::ids::AgentSessionId;
use serde_json::json;

use super::harness::Harness;

/// One `agent.lifecycle` event envelope, registered-signal shaped — the
/// fixture every store suite seeds agents with. One builder so the wire
/// shape lives in one place; a shape change lands here, not per suite.
pub fn lifecycle_event(
    h: &Harness,
    session: &str,
    event_name: &str,
    agent_id: &str,
) -> EventEnvelope {
    EventEnvelope::agent_lifecycle(
        h.workspace_id.clone(),
        session,
        "claude",
        event_name,
        &registered_observation(agent_id),
    )
}

fn registered_observation(agent_id: &str) -> AgentLifecycleObservation {
    AgentLifecycleObservation {
        launch_id: None,
        on_screen: None,
        state_snapshot: None,
        ask_queue: None,
        agent_id: Some(AgentSessionId::from(agent_id)),
        agent_name: None,
        launch: LaunchParams::default(),
        signal: LifecycleSignal::Registered,
        end_reason: None,
        subagent_outcome: None,
        agent_pid: None,
        account_key: None,
        agent_process_start: None,
        runtime_owner: None,
        worktree_path: None,
        worktree_branch: None,
        task: None,
        prompt: None,
        description: None,
        transcript_path: None,
        origin: None,
        compacted_from: None,
        retired_context_tokens: None,
        compaction_evidence: None,
        usage: rimz::agents::AgentUsageSummary::default(),
        pane_id: None,
        pane_stamp: None,
        parent_agent_id: None,
        background_shells: None,
        background_scripts: None,
        script_ask: false,
    }
}

/// Claude-shaped `PermissionRequest` hook payload for `tool_name`.
pub fn permission_payload(tool_name: &str) -> String {
    serde_json::to_string(&json!({
        "hook_event_name": "PermissionRequest",
        "session_id": "sess-claude-permission",
        "tool_name": tool_name,
        "tool_input": { "command": "echo hi" },
    }))
    .expect("payload")
}

/// Codex-shaped `PermissionRequest` payload (shell command vector, no
/// Claude-only fields).
pub fn codex_permission_payload() -> String {
    serde_json::to_string(&json!({
        "hook_event_name": "PermissionRequest",
        "session_id": "sess-codex-permission",
        "tool_name": "shell",
        "command": ["echo", "hi"],
    }))
    .expect("payload")
}

/// Claude `PreToolUse` blocking-hook payload (`ExitPlanMode`,
/// `AskUserQuestion`).
pub fn claude_pre_tool_use_payload(tool_name: &str) -> String {
    serde_json::to_string(&json!({
        "hook_event_name": "PreToolUse",
        "tool_name": tool_name,
        "tool_input": { "plan": "ship it" },
        "session_id": "sess-claude-pretool",
    }))
    .expect("payload")
}

/// Codex `PreToolUse` blocking question payload (`request_user_input`).
pub fn codex_pre_tool_use_payload() -> String {
    serde_json::to_string(&json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "request_user_input",
        "tool_input": {
            "questions": [{ "question": "which fix shape?" }]
        },
        "session_id": "sess-codex-pretool",
    }))
    .expect("payload")
}

/// Pi-shaped blocking `tool_call` payload. RimZ authors pi's wire (the
/// extension is RimZ code), so this mirrors `extension.ts`'s envelope —
/// lowercase pi tool names (`bash`, `read`, `edit`, …).
pub fn pi_tool_call_payload(tool_name: &str) -> String {
    serde_json::to_string(&json!({
        "hook_event_name": "tool_call",
        "session_id": "sess-pi-tool",
        "tool_name": tool_name,
        "tool_input": { "command": "echo hi" },
    }))
    .expect("payload")
}
