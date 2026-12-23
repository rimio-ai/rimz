//! Shared resume-preflight checks (history-pool compatibility and saved
//! conversation presence) used by both `harness::resume` and
//! `harness::hibernate::execute`, kept outside `harness::resume` so the
//! sidebar's read-only import graph stays free of store-write modules.

use std::path::{Path, PathBuf};

use crate::agents::{AgentState, find_definition};
use crate::config::AccountsConfig;
use crate::ids::{AgentKind, LoginName};

/// A session that cannot be reopened on an explicitly requested account because
/// that account's history pool does not hold the session's conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginMismatch {
    /// `@name`, or the session id of an unnamed session.
    pub agent: String,
    pub kind: AgentKind,
    pub session_login: LoginName,
    pub requested_login: LoginName,
}

impl std::fmt::Display for LoginMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}'s session belongs to {} account `{}`, and `{}` keeps its history apart, so the \
             session cannot resume there; pass an account that shares `{}`'s history, or `{}` \
             itself",
            self.agent,
            self.kind,
            self.session_login,
            self.requested_login,
            self.session_login,
            self.session_login,
        )
    }
}

impl std::error::Error for LoginMismatch {}

/// A session's account could not resolve, or an explicit `--account` is in another history pool.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RelaunchLoginErr {
    #[error("{message}")]
    Account { message: String },
    #[error(transparent)]
    Mismatch(#[from] LoginMismatch),
}

/// The account a reopen or restart of `agent` runs on.
///
/// Without `explicit`, the session stays on its own recorded account (`default` when unstamped);
/// an undeclared recorded account refuses with instructions to re-declare it or launch fresh.
/// With `explicit`, the launch runs on that account when it is configured for `agent.kind` and,
/// when `resumes` is true, shares the recorded account's history pool.
pub fn relaunch_login(
    agent: &AgentState,
    explicit: Option<&LoginName>,
    resumes: bool,
    accounts: &AccountsConfig,
) -> Result<crate::agents::ProviderLogin, RelaunchLoginErr> {
    let label = || {
        agent
            .name
            .as_ref()
            .map_or_else(|| agent.agent_id.to_string(), |name| format!("@{name}"))
    };
    let session = agent.login.clone().unwrap_or_default();
    let resolve_recorded = || {
        crate::agents::session_login(&agent.kind, agent.login.as_ref(), accounts).map_err(|error| {
            let message = match error {
                crate::agents::RoomLoginErr::Login(crate::agents::login::LoginErr::Unknown {
                    kind,
                    name,
                    configured,
                }) => {
                    let configured = configured
                        .iter()
                        .map(LoginName::as_str)
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!(
                        "{}'s session belongs to {kind} account `{name}`, which is not \
                         configured (configured: {configured}); re-declare it with `rimz accounts \
                         add {kind} {name}`, or start a fresh session without it",
                        label(),
                    )
                }
                crate::agents::RoomLoginErr::Login(
                    crate::agents::login::LoginErr::Unsupported { kind },
                ) => format!(
                    "{}'s session belongs to {kind} account `{session}`, but {kind} has no named \
                     accounts; start a fresh session without it",
                    label(),
                ),
                other => other.to_string(),
            };
            RelaunchLoginErr::Account { message }
        })
    };
    let Some(account) = explicit else {
        return resolve_recorded();
    };
    let requested =
        crate::agents::session_login(&agent.kind, Some(account), accounts).map_err(|error| {
            RelaunchLoginErr::Account {
                message: error.to_string(),
            }
        })?;
    if !resumes || session == *account {
        return Ok(requested);
    }
    let recorded = resolve_recorded()?;
    if recorded.pool() != requested.pool() {
        return Err(LoginMismatch {
            agent: label(),
            kind: agent.kind.clone(),
            session_login: session,
            requested_login: account.clone(),
        }
        .into());
    }
    Ok(requested)
}

/// A resumed agent must have a conversation the provider can still reopen.
///
/// Claude and Codex stamp a `transcript_path` on their first `SessionStart`
/// hook, before any prompt, so a never-answered session carries an id and a
/// path to a file that was never written. When the record names a transcript,
/// that file is the provider's own answer: a missing or empty one is no
/// conversation, and one that cannot be read still counts as one.
///
/// A record can also reach resume planning with no stamped path — an id adopted
/// from a command line or from local-session discovery, or a rollup that lost
/// the hook that carried it. Ask the adapter, which resolves the same location
/// its own resume resolves
/// (`crate::agents::capabilities::SessionCapability::local_conversation_present`), so a
/// stored id the provider can no longer redeem plans fresh instead of launching
/// into a resume that exits. Adapters that keep no inspectable store, as Pi and
/// OpenCode do, abstain and the session stays resumable.
pub fn resume_session_present(agent: &AgentState) -> bool {
    if let Some(path) = agent
        .transcript_path
        .as_deref()
        .filter(|path| !path.is_empty())
    {
        return !crate::utils::path::missing_or_empty(Path::new(path));
    }
    // An undeclared account has no home to probe, so presence abstains.
    let Ok(login_env) = crate::agents::session_login_env(&agent.kind, agent.login.as_ref()) else {
        return true;
    };
    agent_worktree(agent)
        .and_then(|cwd| {
            find_definition(&agent.kind).and_then(|adapter| {
                adapter.local_conversation_present(&agent.agent_id, &cwd, &login_env)
            })
        })
        .unwrap_or(true)
}

pub(in crate::harness) fn agent_worktree(agent: &AgentState) -> Option<PathBuf> {
    agent
        .worktree_path
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}
