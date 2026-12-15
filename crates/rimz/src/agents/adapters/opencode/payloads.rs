//! Typed OpenCode plugin wire structs.
//!
//! RimZ owns the OpenCode wire: [`index.ts`](./index.ts) and [`tui.ts`](./tui.ts)
//! flatten the in-process OpenCode hook and bus payloads into this snake_case envelope
//! before spawning `rimz hooks feed --source opencode`. Upstream drift is
//! contained inside the plugin; Rust receives the stable adapter-local shape.

use serde::Deserialize;

/// The flattened payload the RimZ OpenCode plugin posts for every event.
#[derive(Debug, Default, Deserialize)]
pub(super) struct OpencodeHookPayload {
    pub session_id: Option<String>,
    pub reason: Option<String>,
    pub request_id: Option<String>,
    pub on_screen: Option<bool>,
    /// Set by `index.ts` on the `tool_after` whose reply it reads; `tui.ts` never sets it.
    pub reads_reply: Option<bool>,
    pub parent_session_id: Option<String>,
    pub prompt: Option<String>,
    pub title: Option<String>,
    pub tool_name: Option<String>,
    pub patterns: Option<Vec<String>>,
    pub reply: Option<String>,
    pub answers: Option<Vec<Vec<String>>>,
    pub plan_proposed: Option<bool>,
    pub is_error: Option<bool>,
    pub interrupted: Option<bool>,
    pub error_message: Option<String>,
    pub error_class: Option<String>,
    pub retry_attempt: Option<u32>,
    pub retry_wait_ms: Option<u64>,
    pub session_name: Option<String>,
    pub model: Option<String>,
    pub model_display_name: Option<String>,
    pub agent_version: Option<String>,
    pub effort: Option<String>,
    pub context_window: Option<u64>,
    pub context_capacity: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_write_input_tokens: Option<u64>,
}

pub(super) fn decode_end_reason(raw: &str) -> Option<crate::agents::SessionEndReason> {
    use crate::agents::SessionEndReason;
    match raw.trim() {
        "dispose" => Some(SessionEndReason::Shutdown),
        "deleted" => Some(SessionEndReason::Deleted),
        _ => None,
    }
}

pub(super) fn errored(parsed: &OpencodeHookPayload) -> bool {
    parsed.is_error.unwrap_or(false)
        || parsed
            .error_message
            .as_deref()
            .is_some_and(|message| !message.is_empty())
        || parsed
            .error_class
            .as_deref()
            .is_some_and(|class| !class.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::payload::decode_or_default;
    use serde_json::json;

    #[test]
    fn errored_reads_boolean_message_and_class_markers() {
        assert!(errored(&decode_or_default::<OpencodeHookPayload>(
            &json!({ "is_error": true })
        )));
        assert!(errored(&decode_or_default::<OpencodeHookPayload>(
            &json!({ "error_message": "provider failed" })
        )));
        assert!(errored(&decode_or_default::<OpencodeHookPayload>(
            &json!({ "error_class": "ApiError" })
        )));
        assert!(!errored(&decode_or_default::<OpencodeHookPayload>(
            &json!({ "is_error": false })
        )));
        assert!(!errored(&decode_or_default::<OpencodeHookPayload>(&json!(
            {}
        ))));
    }

    #[test]
    fn tolerant_parse_degrades_to_empty_default() {
        let parsed = decode_or_default::<OpencodeHookPayload>(&json!("not an object"));
        assert!(parsed.session_id.is_none());
        let typed = decode_or_default::<OpencodeHookPayload>(
            &json!({ "input_tokens": "bad", "session_id": "ses_1" }),
        );
        assert!(typed.session_id.is_none());
        assert!(typed.input_tokens.is_none());
    }
}
