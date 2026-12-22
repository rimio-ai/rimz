//! Whether an ended agent's session resumes or it launches fresh, and the login it runs on:
//! `rimz agents restart`, `explain`, and the resume of an ended subagent decide it here alike.
//! [`build_relaunch`] builds the whole launch from the agent's row for a hibernation wake.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::agents::AgentState;
use crate::harness::launch::ExecAction;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelaunchOptions {}

pub struct BuiltRelaunch {
    pub request: crate::harness::launch::ExecRequest,
    pub cwd: PathBuf,
    pub warning: Option<String>,
}

pub fn build_relaunch(
    project_root: &Path,
    agent: &AgentState,
    peers: &[AgentState],
    machine_config: &crate::config::MachineConfig,
    _options: &RelaunchOptions,
) -> Result<BuiltRelaunch> {
    let cwd = agent
        .worktree_path
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .context("the session has no recorded working directory")?;
    if !cwd.is_dir() {
        bail!("saved working directory {} does not exist", cwd.display());
    }
    let (posture, warning) =
        super::swap::restart_posture(agent, peers, project_root, machine_config)
            .context("replaying agent launch posture for relaunch")?;
    let (action, fresh_reason) = relaunch_plan(agent, &cwd)?;
    if let Some(reason) = fresh_reason {
        bail!("cannot resume {} session: {reason}", agent.kind);
    }
    let login =
        crate::harness::resume::relaunch_login(agent, None, true, &machine_config.accounts)?;
    let login = login.stamp();
    let mut request = super::swap::relaunch_request(agent, &posture, action, login, None);
    request.continue_session = false;
    request.no_continue = true;
    Ok(BuiltRelaunch {
        request,
        cwd,
        warning,
    })
}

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

    #[test]
    fn build_relaunch_resumes_the_row_and_refuses_a_missing_directory_or_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("sess.jsonl");
        std::fs::write(&transcript, "{\"type\":\"assistant\",\"text\":\"ok\"}\n").unwrap();
        let mut agent =
            crate::testkit::agent_state("claude", "sess-1", jiff::Timestamp::UNIX_EPOCH);
        agent.transcript_path = Some(transcript.display().to_string());
        agent.worktree_path = Some(dir.path().display().to_string());
        let build = |agent: &AgentState| {
            build_relaunch(
                dir.path(),
                agent,
                &[],
                &crate::config::MachineConfig::default(),
                &RelaunchOptions::default(),
            )
        };

        let built = build(&agent).unwrap();
        assert_eq!(built.cwd, dir.path());
        assert!(built.request.no_continue);
        assert!(matches!(
            built.request.action,
            ExecAction::Resume { session_id, .. } if session_id == "sess-1"
        ));

        std::fs::remove_file(&transcript).unwrap();
        let refusal = |agent: &AgentState| format!("{:#}", build(agent).err().unwrap());
        assert!(refusal(&agent).contains("no recorded conversation"));
        agent.worktree_path = Some(dir.path().join("gone").display().to_string());
        assert!(refusal(&agent).contains("does not exist"));
    }
}
