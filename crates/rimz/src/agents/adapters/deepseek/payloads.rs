use serde::Deserialize;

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
    pub auto: Option<bool>,
    pub failed: Option<bool>,
    pub stop_reason: Option<String>,
    pub last_assistant_message: Option<String>,
}
