use serde::Deserialize;
use serde_json::Value;

use crate::agents::hook_types::SessionSource;
use crate::agents::lifecycle::AskKind;
use crate::agents::payload::decode_or_default;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct DroidSessionStart {
    pub(super) source: SessionSource,
    pub(super) previous_session_id: Option<String>,
}

impl DroidSessionStart {
    pub(super) fn compacted_session_id(&self) -> Option<&str> {
        if self.source != SessionSource::Compact {
            return None;
        }
        self.previous_session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct DroidNotification {
    pub(super) message: Option<String>,
    pub(super) notification_type: Option<DroidNotificationType>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DroidNotificationType {
    PermissionPrompt,
    ElicitationDialog,
    IdlePrompt,
    #[serde(other)]
    Other,
}

impl DroidNotification {
    pub(super) fn ask_kind(&self) -> Option<AskKind> {
        match self.notification_type? {
            DroidNotificationType::PermissionPrompt => Some(AskKind::Permission),
            DroidNotificationType::ElicitationDialog => Some(AskKind::Question),
            DroidNotificationType::IdlePrompt | DroidNotificationType::Other => None,
        }
    }
}

pub(super) fn parse_session_start(payload: &Value) -> DroidSessionStart {
    decode_or_default(payload)
}

pub(super) fn parse_notification(payload: &Value) -> DroidNotification {
    decode_or_default(payload)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parsers_keep_consumed_fields_and_tolerate_drift() {
        let start = parse_session_start(&json!({
            "source": "startup",
            "future_field": {"nested": true},
        }));
        assert_eq!(start.source, SessionSource::Startup);
        assert_eq!(
            parse_session_start(&json!([])).source,
            SessionSource::Startup
        );
        let submitted = crate::agents::capabilities::HookCapability::decode_hook(
            &super::super::DroidAdapter,
            "UserPromptSubmit",
            &json!({"prompt": "ship it"}),
            &std::collections::BTreeMap::new(),
        )
        .unwrap();
        let submitted = submitted.lifecycle().unwrap();
        assert_eq!(submitted.prompt.as_deref(), Some("ship it"));
        assert_eq!(submitted.task.as_deref(), Some("ship it"));

        let compact = parse_session_start(&json!({
            "source": "compact",
            "previous_session_id": " old ",
        }));
        assert_eq!(compact.compacted_session_id(), Some("old"));
        let resume = parse_session_start(&json!({
            "source": "resume",
            "previous_session_id": "parent",
        }));
        assert_eq!(resume.compacted_session_id(), None);

        for (kind, ask) in [
            ("permission_prompt", Some(AskKind::Permission)),
            ("elicitation_dialog", Some(AskKind::Question)),
            ("idle_prompt", None),
            ("auth_success", None),
        ] {
            assert_eq!(
                parse_notification(&json!({"notification_type": kind})).ask_kind(),
                ask,
                "{kind}"
            );
        }
        assert_eq!(
            parse_notification(&json!({"message": "hi"})).ask_kind(),
            None
        );
    }
}
