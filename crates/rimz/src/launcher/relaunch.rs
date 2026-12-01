//! Whether an ended agent's session resumes or it launches fresh, and the login it runs on:
//! `rimz agents restart`, `explain`, and the resume of an ended subagent decide it here alike.

use std::path::Path;

use anyhow::Result;

use crate::agents::AgentState;
use crate::harness::launch::ExecAction;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FreshReason {
    SessionNotRecorded,
    NoResumeSupport,
    NoRecordedConversation,
}

impl FreshReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::SessionNotRecorded => "no session recorded yet",
            Self::NoResumeSupport => "no resume support",
            Self::NoRecordedConversation => "no recorded conversation",
        }
    }
}

pub fn relaunch_action(
    agent: &AgentState,
    explicit: Option<&crate::ids::LoginName>,
    accounts: &crate::config::AccountsConfig,
    cwd: &Path,
) -> Result<(
    crate::harness::launch::ExecAction,
    crate::agents::ProviderLogin,
    Option<&'static str>,
)> {
    let (action, fresh_reason) = relaunch_plan(agent, cwd)?;
    let login =
        crate::harness::resume::relaunch_login(agent, explicit, fresh_reason.is_none(), accounts)?;
    Ok((action, login, fresh_reason))
}

/// Whether the agent's session resumes, and the reason it launches fresh when it cannot.
pub fn relaunch_plan(
    agent: &AgentState,
    cwd: &Path,
) -> Result<(crate::harness::launch::ExecAction, Option<&'static str>)> {
    let adapter = crate::agents::find_definition(agent.kind.as_str())
        .ok_or_else(|| anyhow::anyhow!("unknown agent kind `{}`", agent.kind))?;
    let resume_support = agent.resumable()
        && crate::harness::launch::compile_provider_argv(
            adapter,
            agent.kind.as_str(),
            &ExecAction::Resume {
                session_id: agent.agent_id.to_string(),
                extra_args: Vec::new(),
            },
            cwd,
        )
        .is_ok();
    let session_present = crate::harness::resume::resume_session_present(agent);
    let fresh_reason = fresh_reason(
        crate::agents::registry::session_not_recorded(agent.kind.as_str(), &agent.agent_id),
        resume_support,
        session_present,
    );
    let action = if fresh_reason.is_some() {
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        }
    } else {
        ExecAction::Resume {
            session_id: agent.agent_id.to_string(),
            extra_args: Vec::new(),
        }
    };
    Ok((action, fresh_reason.map(FreshReason::as_str)))
}

/// A session not recorded yet comes first: a provisional id also fails the resume check,
/// though its kind resumes.
fn fresh_reason(
    session_not_recorded: bool,
    resume_support: bool,
    session_present: bool,
) -> Option<FreshReason> {
    if session_not_recorded {
        Some(FreshReason::SessionNotRecorded)
    } else if !resume_support {
        Some(FreshReason::NoResumeSupport)
    } else if !session_present {
        Some(FreshReason::NoRecordedConversation)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_classification_names_each_fresh_reason() {
        assert_eq!(
            fresh_reason(true, false, false),
            Some(FreshReason::SessionNotRecorded)
        );
        assert_eq!(
            fresh_reason(false, false, true),
            Some(FreshReason::NoResumeSupport)
        );
        assert_eq!(
            fresh_reason(false, true, false),
            Some(FreshReason::NoRecordedConversation)
        );
        assert_eq!(fresh_reason(false, true, true), None);
    }
}
