use serde::{Deserialize, Serialize};

use crate::ids::{AgentKind, AgentSessionId, PaneId};

pub(super) const SCHEMA_VERSION: &str = "rimz.notify_trace.v1";
pub(super) const LOG_NAME: &str = "notify.log.jsonl";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum NotifyTraceEvent {
    NotificationEmitted {
        notification_kind: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        agents: Vec<TraceAgent>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        panes: Vec<PaneId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unread_count: Option<usize>,
    },
    BellRing {
        notification_kind: String,
        fired: bool,
        recheck_unread: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        panes: Vec<PaneId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suppressed: Option<String>,
    },
    UnreadMarked {
        row_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_kind: Option<AgentKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<AgentSessionId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane_id: Option<PaneId>,
        status: String,
        episode_ms: i64,
    },
    UnreadCleared {
        row_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_kind: Option<AgentKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<AgentSessionId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane_id: Option<PaneId>,
        cause: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cleared_at_ms: Option<i64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TraceAgent {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<PaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_status: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::MuxName;

    #[test]
    fn trace_events_keep_wire_shape() {
        let rows = [
            (
                NotifyTraceEvent::NotificationEmitted {
                    notification_kind: "waiting".to_owned(),
                    agents: vec![TraceAgent {
                        kind: AgentKind::new_unchecked("claude"),
                        agent_id: AgentSessionId::from("claude-1"),
                        label: "api".to_owned(),
                        pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_1")),
                        new_status: Some("waiting".to_owned()),
                    }],
                    panes: vec![PaneId::from_parts(MuxName::Tmux, "%1")],
                    unread_count: Some(1),
                },
                r#"{"kind":"notification_emitted","notification_kind":"waiting","agents":[{"kind":"claude","agent_id":"claude-1","label":"api","pane_id":"zellij:terminal_1","new_status":"waiting"}],"panes":["tmux:%1"],"unread_count":1}"#,
            ),
            (
                NotifyTraceEvent::BellRing {
                    notification_kind: "success".to_owned(),
                    fired: true,
                    recheck_unread: true,
                    panes: Vec::new(),
                    suppressed: None,
                },
                r#"{"kind":"bell_ring","notification_kind":"success","fired":true,"recheck_unread":true}"#,
            ),
            (
                NotifyTraceEvent::UnreadMarked {
                    row_id: "claude-1".to_owned(),
                    label: None,
                    agent_kind: None,
                    agent_id: None,
                    worktree: None,
                    pane_id: None,
                    status: "waiting".to_owned(),
                    episode_ms: 7,
                },
                r#"{"kind":"unread_marked","row_id":"claude-1","status":"waiting","episode_ms":7}"#,
            ),
            (
                NotifyTraceEvent::UnreadCleared {
                    row_id: "claude-1".to_owned(),
                    label: Some("api".to_owned()),
                    agent_kind: Some(AgentKind::new_unchecked("claude")),
                    agent_id: Some(AgentSessionId::from("claude-1")),
                    worktree: Some("main".to_owned()),
                    pane_id: Some(PaneId::from_parts(MuxName::Tmux, "%1")),
                    cause: "tab_view".to_owned(),
                    cleared_at_ms: Some(42),
                },
                r#"{"kind":"unread_cleared","row_id":"claude-1","label":"api","agent_kind":"claude","agent_id":"claude-1","worktree":"main","pane_id":"tmux:%1","cause":"tab_view","cleared_at_ms":42}"#,
            ),
        ];

        for (event, expected) in rows {
            let json = serde_json::to_string(&event).unwrap();

            assert_eq!(json, expected);
            assert_eq!(
                serde_json::from_str::<NotifyTraceEvent>(&json).unwrap(),
                event
            );
        }
    }
}
