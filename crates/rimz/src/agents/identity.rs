use serde_json::Value;
use tracing::{debug, error};

use crate::ids::AgentSessionId;

pub(super) enum SubagentIdentity {
    Resolved {
        agent_id: AgentSessionId,
        parent_agent_id: AgentSessionId,
    },
    Quarantined,
}

pub(super) fn resolve_subagent_identity(
    kind: &str,
    event_name: &str,
    child_id: Option<&str>,
    parent_id: Option<&str>,
    payload: &Value,
) -> SubagentIdentity {
    let child = child_id.map(str::trim).filter(|value| !value.is_empty());
    let parent = parent_id.map(str::trim).filter(|value| !value.is_empty());
    if let (Some(child), Some(parent)) = (child, parent)
        && child != parent
    {
        return SubagentIdentity::Resolved {
            agent_id: AgentSessionId::from(child),
            parent_agent_id: AgentSessionId::from(parent),
        };
    }
    error!(
        target: "rimz::agent::lifecycle",
        kind,
        event = event_name,
        child_id = child.unwrap_or(""),
        parent_id = parent.unwrap_or(""),
        payload = %payload,
        "subagent identity unusable — quarantined (need a distinct child and parent id)",
    );
    SubagentIdentity::Quarantined
}

pub(super) enum RootIdentity {
    Root { agent_id: Option<AgentSessionId> },
    ForeignChild,
}

pub(super) fn resolve_root_identity(
    kind: &str,
    event_name: &str,
    agent_id: Option<&str>,
    session_id: Option<&str>,
) -> RootIdentity {
    let agent = agent_id.map(str::trim).filter(|value| !value.is_empty());
    let session = session_id.map(str::trim).filter(|value| !value.is_empty());
    match (agent, session) {
        (Some(agent), session) if session != Some(agent) => {
            debug!(
                target: "rimz::agent::lifecycle",
                kind,
                event = event_name,
                agent_id = agent,
                session_id = session.unwrap_or(""),
                "foreign-child lifecycle event dropped (rides the child-keyed heartbeat)",
            );
            RootIdentity::ForeignChild
        }
        _ => RootIdentity::Root {
            agent_id: session.map(AgentSessionId::from),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn subagent_identity_needs_a_distinct_child_and_parent() {
        for (child, parent) in [("child", "root"), ("  child  ", "  root  ")] {
            match resolve_subagent_identity(
                "claude",
                "SubagentStart",
                Some(child),
                Some(parent),
                &json!({}),
            ) {
                SubagentIdentity::Resolved {
                    agent_id,
                    parent_agent_id,
                } => {
                    assert_eq!(agent_id, "child");
                    assert_eq!(parent_agent_id, "root");
                }
                SubagentIdentity::Quarantined => {
                    panic!("expected resolved for child={child:?} parent={parent:?}")
                }
            }
        }
        for (child, parent) in [
            (None, Some("root")),
            (Some("child"), None),
            (Some("same"), Some("same")),
            (Some("  "), Some("root")),
            (Some(""), Some("root")),
            (Some("child"), Some("")),
            (Some("child"), Some("  ")),
            (Some(" same "), Some("same")),
            (Some("same"), Some(" same ")),
        ] {
            assert!(
                matches!(
                    resolve_subagent_identity("claude", "SubagentStart", child, parent, &json!({})),
                    SubagentIdentity::Quarantined
                ),
                "child={child:?} parent={parent:?}",
            );
        }
    }

    #[test]
    fn resolve_root_identity_drops_foreign_child_and_keeps_missing_session_root() {
        for (agent_id, session_id) in [
            (None, Some("root")),
            (Some(""), Some("root")),
            (Some("  "), Some("  root  ")),
            (Some("root"), Some("root")),
            (Some(" root "), Some("root")),
        ] {
            assert!(
                matches!(
                    resolve_root_identity("qoder", "PostToolUse", agent_id, session_id),
                    RootIdentity::Root { agent_id: Some(ref id) } if id == "root"
                ),
                "agent_id={agent_id:?} session_id={session_id:?}",
            );
        }
        for (agent_id, session_id) in [(None, None), (Some(""), Some("  "))] {
            assert!(
                matches!(
                    resolve_root_identity("qoder", "PostToolUse", agent_id, session_id),
                    RootIdentity::Root { agent_id: None }
                ),
                "agent_id={agent_id:?} session_id={session_id:?}",
            );
        }
        for (agent_id, session_id) in [
            (Some("child"), Some("root")),
            (Some(" child "), Some("root")),
            (Some("child"), None),
            (Some("child"), Some("  ")),
        ] {
            assert!(
                matches!(
                    resolve_root_identity("qoder", "PostToolUse", agent_id, session_id),
                    RootIdentity::ForeignChild
                ),
                "agent_id={agent_id:?} session_id={session_id:?}",
            );
        }
    }
}
