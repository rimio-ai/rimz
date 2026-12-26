use crate::ids::{AgentKind, AgentSessionId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchFocus {
    Take,
    Keep,
}

impl LaunchFocus {
    pub fn resolve(background: bool, caller: Option<&CallerIdentity>) -> Self {
        if background
            || caller.is_some()
            || crate::sandbox::is_forwarded()
            || crate::harness::loop_task::read_fire_env().is_some()
            || workflow_run_env().is_some()
        {
            Self::Keep
        } else {
            Self::Take
        }
    }

    pub fn takes_focus(self) -> bool {
        self == Self::Take
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchAncestry {
    Peer {
        launch_generation: u8,
        launched_by: Option<crate::agents::LaunchedBy>,
    },
    Subagent {
        parent_agent_id: AgentSessionId,
        parent_agent_kind: AgentKind,
        launch_generation: u8,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallerIdentity {
    pub kind: AgentKind,
    pub launch_id: Option<AgentSessionId>,
    pub pane_id: Option<crate::ids::PaneId>,
    pub name: Option<String>,
    pub profile: Option<String>,
    pub role: Option<String>,
}

impl CallerIdentity {
    pub fn from_env() -> Option<Self> {
        let kind =
            env_string(crate::harness::launch::ENV_AGENT_KIND).map(AgentKind::new_unchecked)?;
        let launch_id = env_string(crate::harness::launch::ENV_AGENT_ID).map(AgentSessionId::from);
        let pane_id = launch_id
            .is_none()
            .then(crate::mux::ambient_pane_id)
            .flatten();
        Some(Self {
            kind,
            launch_id,
            pane_id,
            name: env_string(crate::harness::launch::ENV_AGENT_NAME),
            profile: env_string(crate::harness::launch::ENV_AGENT_PROFILE),
            role: env_string(crate::harness::launch::ENV_AGENT_ROLE),
        })
    }

    fn from_agent(
        agent: &crate::agents::AgentState,
        ambient_pane: Option<&crate::ids::PaneId>,
    ) -> Self {
        Self {
            kind: agent.kind.clone(),
            launch_id: Some(agent.launch_key().clone()),
            pane_id: agent
                .launch_id
                .is_none()
                .then(|| ambient_pane.cloned())
                .flatten(),
            name: agent.name.clone(),
            profile: agent.profile.clone(),
            role: agent.role.clone(),
        }
    }

    pub fn from_process_ancestry(agents: &[crate::agents::AgentState]) -> Option<Self> {
        let ambient_pane = crate::mux::ambient_pane_id();
        from_ancestors(
            agents,
            &crate::proc::ancestor_pids(),
            ambient_pane.as_ref(),
            crate::proc::process_start_token,
        )
    }
}

fn env_string(key: &str) -> Option<String> {
    crate::utils::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
}

fn from_ancestors(
    agents: &[crate::agents::AgentState],
    ancestors: &[u32],
    ambient_pane: Option<&crate::ids::PaneId>,
    start_token: impl Fn(u32) -> Option<String>,
) -> Option<CallerIdentity> {
    for &pid in ancestors {
        let actual_start = start_token(pid);
        let matches = agents
            .iter()
            .filter(|agent| agent.ended_at.is_none() && !agent.is_provider_subagent())
            .filter(|agent| {
                agent.runtime_owner.as_ref().is_some_and(|owner| {
                    owner.kind == crate::pane::RuntimeOwnerKind::Agent
                        && owner.pid == pid
                        && owner.process_start.as_ref().is_none_or(|expected| {
                            actual_start.as_deref().is_some_and(|actual| {
                                crate::proc::start_tokens_compatible(actual, expected)
                            })
                        })
                })
            })
            .collect::<Vec<_>>();
        let agent = matches
            .iter()
            .copied()
            .find(|agent| {
                ambient_pane.is_some_and(|pane_id| {
                    agent
                        .pane
                        .as_ref()
                        .is_some_and(|pane| &pane.pane_id == pane_id)
                })
            })
            .or_else(|| matches.first().copied());
        if let Some(agent) = agent {
            return Some(CallerIdentity::from_agent(agent, ambient_pane));
        }
    }
    None
}

pub fn workflow_run_env() -> Option<String> {
    if env_string(crate::harness::launch::ENV_AGENT_KIND).is_some() {
        return None;
    }
    env_string("RIMZ_WORKFLOW_RUN")
}

pub fn resolve_caller(agents: &[crate::agents::AgentState]) -> Option<CallerIdentity> {
    if let Some(caller) = CallerIdentity::from_env() {
        return Some(caller);
    }
    if workflow_run_env().is_some() {
        return None;
    }
    CallerIdentity::from_process_ancestry(agents)
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LaunchAncestryError {
    #[error(
        "launch refused: `--root {root}` resolves to room `{target}`, but the caller `@{caller}` lives in room `{pinned}`; a child launches in its parent's room. Drop `--root`, and pass `--cwd {root}` to run it there."
    )]
    RoomMismatch {
        root: std::path::PathBuf,
        target: crate::ids::WorkspaceDirName,
        pinned: crate::ids::WorkspaceDirName,
        caller: String,
    },
    #[error(
        "launch refused: RimZ could not resolve the calling agent's durable launch identity, so it cannot safely verify the configured chain limit. Launching another agent from here is not permitted; do not retry this command."
    )]
    UnresolvedCaller,
    #[error(
        "launch refused: this agent is {current} launches deep in an agent chain, and another launch would exceed this workspace's maximum chain length of {max}. Launching another agent from here is not permitted; do not retry this command."
    )]
    ChainExceeded { current: u8, max: u8 },
    #[error(
        "launch refused: subagents cannot launch agents or subagents. Do the work yourself and report the result to your caller; do not retry this command."
    )]
    SubagentCaller,
}

pub fn check_launch_room(
    caller: &CallerIdentity,
    pinned: (&crate::ids::WorkspaceId, &crate::ids::WorkspaceDirName),
    target: (&crate::ids::WorkspaceId, &crate::ids::WorkspaceDirName),
    root: &std::path::Path,
) -> Result<(), LaunchAncestryError> {
    if pinned.0 == target.0 {
        return Ok(());
    }
    Err(LaunchAncestryError::RoomMismatch {
        root: root.to_path_buf(),
        target: target.1.clone(),
        pinned: pinned.1.clone(),
        caller: caller
            .name
            .as_deref()
            .unwrap_or(caller.kind.as_str())
            .to_owned(),
    })
}

pub fn resolve_launch_ancestry(
    caller: Option<&crate::agents::AgentState>,
    subagent: bool,
    max_chain_length: u8,
) -> Result<Option<LaunchAncestry>, LaunchAncestryError> {
    let Some(caller) = caller else {
        return Ok(None);
    };
    if caller.is_launched_child() {
        return Err(LaunchAncestryError::SubagentCaller);
    }
    let generation = caller.launch_depth.unwrap_or(0);
    if subagent {
        return Ok(Some(LaunchAncestry::Subagent {
            parent_agent_id: caller.launch_key().clone(),
            parent_agent_kind: caller.kind.clone(),
            launch_generation: generation.saturating_add(1),
        }));
    }
    if generation >= max_chain_length {
        return Err(LaunchAncestryError::ChainExceeded {
            current: generation,
            max: max_chain_length,
        });
    }
    Ok(Some(LaunchAncestry::Peer {
        launch_generation: generation.saturating_add(1),
        launched_by: Some(launch_link(caller)),
    }))
}

pub fn resolve_calling_agent(
    agents: &[crate::agents::AgentState],
) -> Result<&crate::agents::AgentState, LaunchAncestryError> {
    let caller = resolve_caller(agents).ok_or(LaunchAncestryError::UnresolvedCaller)?;
    resolve_launch_caller(agents, &caller)
}

pub fn resolve_launch_caller<'a>(
    agents: &'a [crate::agents::AgentState],
    caller: &CallerIdentity,
) -> Result<&'a crate::agents::AgentState, LaunchAncestryError> {
    let resolved = if let Some(launch_id) = caller.launch_id.as_ref() {
        crate::address::launch_row(agents, &caller.kind, launch_id)
            .filter(|row| row.kind == caller.kind)
    } else {
        let pane_id = caller
            .pane_id
            .as_ref()
            .ok_or(LaunchAncestryError::UnresolvedCaller)?;
        let mut matches = agents.iter().filter(|agent| {
            agent.kind == caller.kind
                && !agent.is_provider_subagent()
                && agent.ended_at.is_none()
                && agent
                    .pane
                    .as_ref()
                    .is_some_and(|pane| &pane.pane_id == pane_id)
        });
        let caller = matches.next();
        if matches.next().is_some() {
            return Err(LaunchAncestryError::UnresolvedCaller);
        }
        caller
    }
    .ok_or(LaunchAncestryError::UnresolvedCaller)?;
    Ok(resolved)
}

pub fn booking_chain(
    agents: &[crate::agents::AgentState],
    booker: &crate::agents::AgentState,
) -> Vec<crate::agents::LaunchedBy> {
    let mut chain = Vec::new();
    let mut row = Some(booker);
    let mut next = Some(launch_link(booker));
    while let Some(link) = next.take()
        && extend(&mut chain, link)
        && let Some(agent) = row
    {
        if !agent.loop_booked_by.is_empty() {
            agent
                .loop_booked_by
                .iter()
                .all(|link| extend(&mut chain, link.clone()));
            break;
        }
        next = agent.launched_by.clone().or_else(|| {
            Some(crate::agents::LaunchedBy {
                kind: agent.parent_agent_kind.clone()?,
                agent_id: agent.parent_agent_id.clone()?,
            })
        });
        row = next
            .as_ref()
            .and_then(|link| crate::address::launch_row(agents, &link.kind, &link.agent_id));
    }
    chain
}

const BOOKING_CHAIN_BOUND: usize = 16;

fn extend(chain: &mut Vec<crate::agents::LaunchedBy>, link: crate::agents::LaunchedBy) -> bool {
    let fits = chain.len() < BOOKING_CHAIN_BOUND && !chain.contains(&link);
    if fits {
        chain.push(link);
    }
    fits
}

fn launch_link(agent: &crate::agents::AgentState) -> crate::agents::LaunchedBy {
    crate::agents::LaunchedBy {
        kind: agent.kind.clone(),
        agent_id: agent.launch_key().clone(),
    }
}

#[cfg(test)]
mod tests;
