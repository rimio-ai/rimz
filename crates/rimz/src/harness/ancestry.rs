//! Durable caller identity and launch-chain policy.
//!
//! RimZ-launched providers identify themselves through their launch
//! environment. A provider running without that environment is identified by
//! matching its process ancestry against a live durable runtime owner.

use crate::ids::{AgentKind, AgentSessionId};

/// Whether a launch may move the user's focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchFocus {
    Take,
    Keep,
}

impl LaunchFocus {
    /// A background launch, one an agent makes, one forwarded from an agent's
    /// mount view, and one a loop fire makes keep the user's focus: automation
    /// never moves it.
    pub fn resolve(background: bool, caller: Option<&CallerIdentity>) -> Self {
        if background
            || caller.is_some()
            || crate::sandbox::is_forwarded()
            || crate::harness::loop_task::read_fire_env().is_some()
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

/// Durable launch stamp for an agent started by another agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchAncestry {
    /// A top-level peer that participates in an agent-launch chain.
    Peer {
        launch_generation: u8,
        launched_by: Option<crate::agents::LaunchedBy>,
    },
    /// A pane-backed child created through `rimz subagents`.
    Subagent {
        parent_agent_id: AgentSessionId,
        parent_agent_kind: AgentKind,
        launch_generation: u8,
    },
}

impl crate::store::writer::LaunchLogin {
    /// Resolve a launch selection against the room defaults and machine accounts.
    pub fn resolve(
        &self,
        kind: &AgentKind,
        defaults: &crate::agents::RoomAccounts,
        accounts: &crate::config::AccountsConfig,
    ) -> Result<crate::agents::ProviderLogin, crate::agents::RoomLoginErr> {
        match self {
            Self::RoomDefault => defaults.login(kind, accounts),
            Self::Pinned(name) => crate::agents::session_login(kind, Some(name), accounts),
        }
    }
}

/// Stable identity for the agent calling a RimZ command.
///
/// A launch id is authoritative when present; process ancestry may supply a
/// legacy session-id alias. Older launch environments without either retain
/// the unambiguous-pane fallback.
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
            launch_id: Some(
                agent
                    .launch_id
                    .clone()
                    .unwrap_or_else(|| agent.agent_id.clone()),
            ),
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
    std::env::var(key).ok().filter(|value| !value.is_empty())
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
                            actual_start.as_deref() == Some(expected.as_str())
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

pub fn resolve_caller(agents: &[crate::agents::AgentState]) -> Option<CallerIdentity> {
    CallerIdentity::from_env().or_else(|| CallerIdentity::from_process_ancestry(agents))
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

/// Check an explicit launch root against the caller's verified room pin.
pub fn check_launch_room(
    caller: Option<&CallerIdentity>,
    pinned: Option<(&crate::ids::WorkspaceId, &crate::ids::WorkspaceDirName)>,
    target: (&crate::ids::WorkspaceId, &crate::ids::WorkspaceDirName),
    root: &std::path::Path,
) -> Result<(), LaunchAncestryError> {
    let (Some(caller), Some((pinned_id, pinned_name))) = (caller, pinned) else {
        return Ok(());
    };
    if pinned_id == target.0 {
        return Ok(());
    }
    Err(LaunchAncestryError::RoomMismatch {
        root: root.to_path_buf(),
        target: target.1.clone(),
        pinned: pinned_name.clone(),
        caller: caller
            .name
            .as_deref()
            .unwrap_or(caller.kind.as_str())
            .to_owned(),
    })
}

/// Resolve the launch generation and optional direct subagent parent.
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
    let caller_id = caller
        .launch_id
        .clone()
        .unwrap_or_else(|| caller.agent_id.clone());
    if subagent {
        return Ok(Some(LaunchAncestry::Subagent {
            parent_agent_id: caller_id,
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
        launched_by: Some(crate::agents::LaunchedBy {
            kind: caller.kind.clone(),
            agent_id: caller_id,
        }),
    }))
}

/// Resolve the launching process to its launch's current row. Kind
/// corroborates the match so stale cross-provider environment cannot attach a
/// child to the wrong durable row. An agent process already running across an
/// upgrade has no launch id; only that missing-id case may use an unambiguous
/// live pane stamp as legacy identity.
pub fn resolve_launch_ancestry_here(
    agents: &[crate::agents::AgentState],
    subagent: bool,
    max_chain_length: u8,
) -> Result<Option<LaunchAncestry>, LaunchAncestryError> {
    let Some(caller) = resolve_caller(agents) else {
        return Ok(None);
    };
    let caller = resolve_launch_caller(agents, &caller)?;
    resolve_launch_ancestry(Some(caller), subagent, max_chain_length)
}

/// Resolve the pane-backed agent that owns the current process environment.
///
/// Command doorways that operate on the caller's descendants use the same
/// current launch-row rules as ancestry stamping, so a stale pane environment
/// cannot select another agent's children.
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
        // A launch's members span kinds once it molts across providers, but
        // a calling process is its holder only in its own kind.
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

/// The agents behind a loop booking, nearest first: `booker`, then each agent that started
/// the one before it, through its peer launcher or its subagent parent. A row that a loop
/// fire started takes the firing booking's chain, which the fire stamped on it
/// (`AgentState::loop_booked_by`), in place of walking further. A link whose row is
/// unreadable is recorded and ends the walk, as do a repeated id and the bound.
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

/// The most agents a booking chain records.
const BOOKING_CHAIN_BOUND: usize = 16;

/// Append `link` unless the chain is full or already holds it; whether it was appended.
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
        agent_id: agent
            .launch_id
            .clone()
            .unwrap_or_else(|| agent.agent_id.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentStatus;

    #[test]
    fn launch_focus_preserves_agent_and_background_callers() {
        let caller = CallerIdentity {
            kind: AgentKind::new_unchecked("claude"),
            launch_id: None,
            pane_id: None,
            name: None,
            profile: None,
            role: None,
        };
        for (background, caller, expected) in [
            (false, None, LaunchFocus::Take),
            (true, None, LaunchFocus::Keep),
            (false, Some(&caller), LaunchFocus::Keep),
            (true, Some(&caller), LaunchFocus::Keep),
        ] {
            assert_eq!(LaunchFocus::resolve(background, caller), expected);
        }
    }

    #[test]
    fn launch_room_requires_matching_verified_pin_only_for_agents() {
        use crate::ids::{WorkspaceDirName, WorkspaceId};
        let root = std::path::Path::new("/tmp/x");
        let pinned_id = WorkspaceId::from_project_root(std::path::Path::new("/agents"));
        let target_id = WorkspaceId::from_project_root(root);
        let pinned_name = WorkspaceDirName::mint("agents", &pinned_id, 4);
        let target_name = WorkspaceDirName::mint("x", &target_id, 4);
        let pinned = (&pinned_id, &pinned_name);
        let target = (&target_id, &target_name);
        let mut caller = CallerIdentity {
            kind: AgentKind::new_unchecked("claude"),
            launch_id: None,
            pane_id: None,
            name: Some("prompter".to_owned()),
            profile: None,
            role: None,
        };
        for handle in ["prompter", "claude"] {
            let error = check_launch_room(Some(&caller), Some(pinned), target, root)
                .expect_err("different room must refuse");
            assert_eq!(
                error.to_string(),
                format!(
                    "launch refused: `--root /tmp/x` resolves to room `{target_name}`, but the caller `@{handle}` lives in room `{pinned_name}`; a child launches in its parent's room. Drop `--root`, and pass `--cwd /tmp/x` to run it there."
                )
            );
            caller.name = None;
        }
        assert!(check_launch_room(Some(&caller), Some(pinned), pinned, root).is_ok());
        assert!(check_launch_room(Some(&caller), None, target, root).is_ok());
        assert!(check_launch_room(None, Some(pinned), target, root).is_ok());
    }

    #[test]
    fn distinguishes_peers_subagents_and_chain_limits() {
        assert_eq!(resolve_launch_ancestry(None, false, 3).unwrap(), None);

        let root = crate::agents::AgentState::stub("claude", "root", AgentStatus::Running);
        assert_eq!(
            resolve_launch_ancestry(Some(&root), false, 3).unwrap(),
            Some(LaunchAncestry::Peer {
                launch_generation: 1,
                launched_by: Some(crate::agents::LaunchedBy {
                    kind: AgentKind::new_unchecked("claude"),
                    agent_id: AgentSessionId::from("root"),
                }),
            })
        );
        assert_eq!(
            resolve_launch_ancestry(Some(&root), true, 0).unwrap(),
            Some(LaunchAncestry::Subagent {
                parent_agent_id: AgentSessionId::from("root"),
                parent_agent_kind: AgentKind::new_unchecked("claude"),
                launch_generation: 1,
            })
        );

        let mut peer = crate::agents::AgentState::stub("codex", "peer", AgentStatus::Running);
        peer.launch_depth = Some(3);
        let error = resolve_launch_ancestry(Some(&peer), false, 3).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("3 launches deep"));
        assert!(message.contains("maximum chain length of 3"));
        assert!(message.contains("do not retry"));

        assert_eq!(
            resolve_launch_ancestry(Some(&peer), true, 3).unwrap(),
            Some(LaunchAncestry::Subagent {
                parent_agent_id: AgentSessionId::from("peer"),
                parent_agent_kind: AgentKind::new_unchecked("codex"),
                launch_generation: 4,
            })
        );

        let mut child = crate::agents::AgentState::stub("codex", "child", AgentStatus::Running);
        child.parent_agent_id = Some(AgentSessionId::from("root"));
        child.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
        child.launch_depth = Some(1);
        for subagent in [false, true] {
            assert_eq!(
                resolve_launch_ancestry(Some(&child), subagent, 3).unwrap_err(),
                LaunchAncestryError::SubagentCaller
            );
        }
    }

    #[test]
    fn caller_uses_durable_identity_and_only_legacy_missing_ids_use_the_pane() {
        let pane_id = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%7");
        let mut caller =
            crate::agents::AgentState::stub("claude", "provider-session", AgentStatus::Running);
        caller.launch_id = Some(AgentSessionId::from("launch-stable"));
        caller.pane = Some(crate::pane::PaneRef::from_id(pane_id.clone()));
        let agents = vec![caller];
        let durable = CallerIdentity {
            kind: AgentKind::new_unchecked("claude"),
            launch_id: Some(AgentSessionId::from("launch-stable")),
            pane_id: None,
            name: None,
            profile: None,
            role: None,
        };
        let legacy = CallerIdentity {
            kind: AgentKind::new_unchecked("claude"),
            launch_id: None,
            pane_id: Some(pane_id.clone()),
            name: None,
            profile: None,
            role: None,
        };

        assert_eq!(
            resolve_launch_caller(&agents, &durable).unwrap().agent_id,
            "provider-session"
        );
        assert_eq!(
            resolve_launch_caller(&agents, &legacy).unwrap().agent_id,
            "provider-session"
        );
        let stale = CallerIdentity {
            launch_id: Some(AgentSessionId::from("stale-launch")),
            pane_id: Some(pane_id.clone()),
            ..legacy.clone()
        };
        assert!(resolve_launch_caller(&agents, &stale).is_err());

        let mut duplicate = agents[0].clone();
        duplicate.agent_id = AgentSessionId::from("duplicate");
        assert!(resolve_launch_caller(&[agents[0].clone(), duplicate], &legacy).is_err());
    }

    #[test]
    fn caller_identity_matches_live_agent_owner_and_start_token() {
        let mut agent = owned_agent("claude", "provider-session", 42, Some("start-42"));
        agent.launch_id = Some(AgentSessionId::from("launch-stable"));
        agent.name = Some("architect".to_owned());
        agent.profile = Some("planner".to_owned());
        agent.role = Some("lead".to_owned());

        let identity = from_ancestors(&[agent], &[42], None, |pid| Some(format!("start-{pid}")))
            .expect("matching owner");

        assert_eq!(identity.kind, AgentKind::new_unchecked("claude"));
        assert_eq!(
            identity.launch_id,
            Some(AgentSessionId::from("launch-stable"))
        );
        assert_eq!(identity.name.as_deref(), Some("architect"));
        assert_eq!(identity.profile.as_deref(), Some("planner"));
        assert_eq!(identity.role.as_deref(), Some("lead"));
    }

    #[test]
    fn launch_id_resolves_to_the_live_row_and_stamps_the_launch() {
        let mut old = crate::agents::AgentState::stub("codex", "a-old", AgentStatus::Idle);
        old.launch_id = Some(AgentSessionId::from("launch-parent"));
        old.ended_at = Some(jiff::Timestamp::from_second(100).unwrap());
        let mut new = old.clone();
        new.agent_id = AgentSessionId::from("z-new");
        new.ended_at = None;
        let identity = CallerIdentity {
            kind: old.kind.clone(),
            launch_id: old.launch_id.clone(),
            pane_id: None,
            name: None,
            profile: None,
            role: None,
        };
        let agents = [old, new];
        for id in ["launch-parent", "a-old"] {
            let caller = resolve_launch_caller(
                &agents,
                &CallerIdentity {
                    launch_id: Some(AgentSessionId::from(id)),
                    ..identity.clone()
                },
            )
            .unwrap();
            assert_eq!(caller.agent_id, "z-new");
            assert_eq!(
                resolve_launch_ancestry(Some(caller), true, 3).unwrap(),
                Some(LaunchAncestry::Subagent {
                    parent_agent_id: AgentSessionId::from("launch-parent"),
                    parent_agent_kind: identity.kind.clone(),
                    launch_generation: 1,
                })
            );
        }
    }

    #[test]
    fn caller_identity_rejects_non_agent_and_stale_owners() {
        let mut ended = owned_agent("claude", "ended", 10, None);
        ended.ended_at = Some(jiff::Timestamp::now());

        let mut provider_subagent = owned_agent("claude", "child", 11, None);
        provider_subagent.parent_agent_id = Some(AgentSessionId::from("parent"));

        let mut daemon = owned_agent("codex", "daemon", 12, None);
        daemon.runtime_owner.as_mut().unwrap().kind = crate::pane::RuntimeOwnerKind::Daemon;

        let mismatched = owned_agent("claude", "reused", 13, Some("old-start"));
        let agents = [ended, provider_subagent, daemon, mismatched];

        assert!(from_ancestors(&agents, &[99], None, |_| None).is_none());
        assert!(
            from_ancestors(&agents, &[10, 11, 12, 13], None, |pid| {
                (pid == 13).then(|| "new-start".to_owned())
            })
            .is_none()
        );
    }

    #[test]
    fn caller_identity_prefers_the_nearest_matching_ancestor() {
        let farther = owned_agent("claude", "farther", 20, None);
        let nearest = owned_agent("codex", "nearest", 10, None);

        let identity = from_ancestors(&[farther, nearest], &[10, 20], None, |_| None)
            .expect("matching ancestor");

        assert_eq!(identity.kind, AgentKind::new_unchecked("codex"));
    }

    #[test]
    fn caller_identity_prefers_the_ambient_pane_for_a_shared_owner() {
        let first_pane = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%1");
        let ambient_pane = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%2");
        let mut first = owned_agent("claude", "first", 42, None);
        first.name = Some("first".to_owned());
        first.pane = Some(crate::pane::PaneRef::from_id(first_pane));
        let mut ambient = owned_agent("claude", "ambient", 42, None);
        ambient.name = Some("ambient".to_owned());
        ambient.pane = Some(crate::pane::PaneRef::from_id(ambient_pane.clone()));

        let identity = from_ancestors(&[first, ambient], &[42], Some(&ambient_pane), |_| None)
            .expect("shared owner");

        assert_eq!(identity.name.as_deref(), Some("ambient"));
        assert_eq!(identity.pane_id.as_ref(), Some(&ambient_pane));
    }

    fn link(id: &str) -> crate::agents::LaunchedBy {
        crate::agents::LaunchedBy {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from(id),
        }
    }

    fn launched(id: &str, by: &str) -> crate::agents::AgentState {
        let mut agent = crate::agents::AgentState::stub("claude", id, AgentStatus::Idle);
        agent.launched_by = Some(link(by));
        agent
    }

    #[test]
    fn booking_chain_walks_launchers_and_parents_into_a_booked_chain() {
        let booker = launched("booker", "lead");
        let mut lead = crate::agents::AgentState::stub("claude", "lead", AgentStatus::Idle);
        lead.parent_agent_id = Some(AgentSessionId::from("leader"));
        lead.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
        lead.launch_depth = Some(1);
        lead.ended_at = Some(jiff::Timestamp::now());
        let mut leader = launched("leader", "unbooked-launcher");
        leader.loop_task = Some("booked".to_owned());
        leader.loop_booked_by = vec![link("first-booker"), link("its-launcher")];
        let mut unbooked = launched("unbooked-launcher", "never-read");
        unbooked.loop_task = Some("unbooked".to_owned());
        // A team member the fire launched: no `loop_task`, no `launched_by`, only the chain.
        let mut member = crate::agents::AgentState::stub("claude", "member", AgentStatus::Idle);
        member.loop_booked_by = vec![link("first-booker")];
        let ids = |chain: Vec<crate::agents::LaunchedBy>| {
            chain
                .into_iter()
                .map(|link| link.agent_id.to_string())
                .collect::<Vec<_>>()
        };
        let agents = [booker.clone(), lead, leader.clone(), unbooked.clone()];

        assert_eq!(
            ids(booking_chain(&agents, &booker)),
            ["booker", "lead", "leader", "first-booker", "its-launcher"],
            "an ended parent is read, and a fired row's stamped chain ends the walk"
        );
        assert_eq!(
            ids(booking_chain(&agents, &unbooked)),
            ["unbooked-launcher", "never-read"],
            "a row with no stamped chain walks on, and an unreadable row ends the walk"
        );
        assert_eq!(
            ids(booking_chain(&agents, &member)),
            ["member", "first-booker"]
        );
        let cycle = [launched("a", "b"), launched("b", "a")];
        assert_eq!(ids(booking_chain(&cycle, &cycle[0])), ["a", "b"]);
        let long = (0..40)
            .map(|n| launched(&n.to_string(), &(n + 1).to_string()))
            .collect::<Vec<_>>();
        assert_eq!(
            ids(booking_chain(&long, &long[0])),
            (0..16).map(|n| n.to_string()).collect::<Vec<_>>()
        );
    }

    fn owned_agent(
        kind: &str,
        id: &str,
        pid: u32,
        process_start: Option<&str>,
    ) -> crate::agents::AgentState {
        let mut agent = crate::agents::AgentState::stub(kind, id, AgentStatus::Running);
        agent.runtime_owner = Some(crate::pane::RuntimeOwner::new(
            crate::pane::RuntimeOwnerKind::Agent,
            id,
            pid,
            process_start.map(ToOwned::to_owned),
        ));
        agent
    }
}
