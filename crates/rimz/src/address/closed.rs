use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};

use super::AddressContext;
use super::selector::{self, AgentRow};
use crate::agents::{AgentState, ParkDemotion, model_display, single_line_description};
use crate::config::public_profile_name;
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::ids::{AgentKind, AgentSessionId, TeamInstanceId};
use crate::store::snapshot::SidebarSnapshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosedClock {
    Ended(Timestamp),
    Activity(Timestamp),
}

impl ClosedClock {
    pub const fn timestamp(self) -> Timestamp {
        match self {
            Self::Ended(timestamp) | Self::Activity(timestamp) => timestamp,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reopen {
    Session {
        reference: String,
    },
    TeamSeat {
        team: String,
        role: String,
        worktree: String,
    },
}

impl Reopen {
    pub fn for_row(
        reference: &str,
        team_role: Option<(&str, &str)>,
        worktree: Option<&str>,
    ) -> Self {
        match team_role.zip(worktree) {
            Some(((team, role), worktree)) => Self::TeamSeat {
                team: team.to_owned(),
                role: role.to_owned(),
                worktree: worktree.to_owned(),
            },
            None => Self::Session {
                reference: reference.to_owned(),
            },
        }
    }

    pub fn argv(&self) -> Vec<String> {
        match self {
            Self::Session { reference } => {
                vec!["agents".to_owned(), "resume".to_owned(), reference.clone()]
            }
            Self::TeamSeat {
                team,
                role,
                worktree,
            } => vec![
                "agents".to_owned(),
                format!("{team}.{role}"),
                "--continue".to_owned(),
                "-w".to_owned(),
                worktree.clone(),
            ],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClosedBlock {
    WorktreeGone,
    ParentEnded,
    ParentGone,
    ParentNoLivePane,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedRosterError {
    message: String,
}

impl ClosedRosterError {
    fn from_display(err: impl fmt::Display) -> Self {
        let message = err
            .to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        Self { message }
    }
}

impl fmt::Display for ClosedRosterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ClosedRosterError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedAgent {
    pub session: AgentSessionId,
    pub kind: AgentKind,
    pub handle: String,
    pub profile: Option<String>,
    pub description: Option<String>,
    pub worktree: Option<String>,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub team: Option<String>,
    pub role: Option<String>,
    pub parent: Option<String>,
    pub closed: ClosedClock,
    pub end_reason: Option<crate::agents::SessionEndReason>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub reopen: Reopen,
    pub blocked: Option<ClosedBlock>,
}

pub fn closed_snapshot(
    runtime: &RuntimePaths,
    audit: Vec<AgentState>,
    now: Timestamp,
) -> SidebarSnapshot {
    SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), audit, now)
        .with_agent_context(crate::store::agent_context::read_all(runtime))
}

pub fn closed_roster(
    state: &StatePaths,
    runtime: &RuntimePaths,
    live: &SidebarSnapshot,
    reader: &AddressContext,
    now: Timestamp,
    window: Duration,
    worktree_name: impl FnMut(&Path) -> Option<String>,
) -> Result<(Vec<ClosedAgent>, Arc<Vec<AgentState>>), ClosedRosterError> {
    let projection =
        crate::store::runtime::audit_projection(state).map_err(ClosedRosterError::from_display)?;
    let audit = closed_snapshot(runtime, projection.agents, now);
    let rows = filter(
        &audit,
        live,
        reader,
        now,
        window,
        worktree_name,
        Path::is_dir,
    );
    Ok((rows, audit.agents))
}

pub fn filter(
    audit: &SidebarSnapshot,
    live: &SidebarSnapshot,
    reader: &AddressContext,
    now: Timestamp,
    window: Duration,
    mut worktree_name: impl FnMut(&Path) -> Option<String>,
    mut dir_exists: impl FnMut(&Path) -> bool,
) -> Vec<ClosedAgent> {
    let demotion = ParkDemotion::default();
    let listed = selector::live_rows(live, &demotion, reader, now);
    let closed = selector::closed_rows(audit, live, &listed, &demotion, reader, now);
    let live_seats = live_team_seats(&listed);
    let max_age = SignedDuration::try_from(window).unwrap_or(SignedDuration::MAX);

    let mut rows = Vec::new();
    for row in listed
        .iter()
        .filter(|row| !row.live() && !row.agent().replaced && row.agent().ended_at.is_some())
        .chain(closed.iter())
    {
        let agent = row.agent();
        if !agent.resumable() {
            continue;
        }
        let clock = closed_clock(agent);
        if now.duration_since(clock.timestamp()) > max_age {
            continue;
        }
        if !agent.is_launched_child()
            && let (Some(instance), Some(role)) = (agent.team_instance(), agent.role.as_deref())
            && live_seats.contains(&(instance, role))
        {
            continue;
        }
        rows.push(build_closed_agent(
            row,
            clock,
            audit,
            live,
            &listed,
            &mut worktree_name,
            &mut dir_exists,
        ));
    }

    rows.sort_by(|left, right| {
        right
            .closed
            .timestamp()
            .cmp(&left.closed.timestamp())
            .then_with(|| left.session.cmp(&right.session))
    });
    rows
}

fn live_team_seats<'a>(listed: &'a [AgentRow<'a>]) -> BTreeSet<(TeamInstanceId, &'a str)> {
    listed
        .iter()
        .filter(|row| row.live() && !row.agent().is_launched_child() && !row.agent().replaced)
        .filter_map(|row| {
            let agent = row.agent();
            Some((agent.team_instance()?, agent.role.as_deref()?))
        })
        .collect()
}

fn closed_clock(agent: &AgentState) -> ClosedClock {
    match agent.ended_at {
        Some(ended_at) => ClosedClock::Ended(ended_at),
        None => ClosedClock::Activity(agent.last_activity),
    }
}

fn child_parent_block(
    agent: &AgentState,
    audit: &SidebarSnapshot,
    live: &SidebarSnapshot,
    listed: &[AgentRow<'_>],
) -> Option<ClosedBlock> {
    if !agent.is_launched_child() {
        return None;
    }
    let audit_parent = crate::address::launched_parent(audit.agents.as_slice(), agent);
    let live_parent = crate::address::launched_parent(live.agents.as_slice(), agent);
    let Some(parent) = live_parent.or(audit_parent) else {
        return Some(ClosedBlock::ParentGone);
    };
    if audit_parent.is_some_and(|p| p.ended_at.is_some()) || parent.ended_at.is_some() {
        return Some(ClosedBlock::ParentEnded);
    }
    let has_live_pane = listed.iter().any(|row| {
        row.live()
            && row.agent().kind == parent.kind
            && row.agent().agent_id == parent.agent_id
            && row.agent().pane.is_some()
    });
    if !has_live_pane {
        return Some(ClosedBlock::ParentNoLivePane);
    }
    None
}

fn build_closed_agent(
    row: &AgentRow<'_>,
    closed: ClosedClock,
    audit: &SidebarSnapshot,
    live: &SidebarSnapshot,
    listed: &[AgentRow<'_>],
    worktree_name: &mut impl FnMut(&Path) -> Option<String>,
    dir_exists: &mut impl FnMut(&Path) -> bool,
) -> ClosedAgent {
    let agent = row.agent();
    let worktree = agent
        .lane_path()
        .and_then(|path| worktree_name(Path::new(path)));
    let reopen = Reopen::Session {
        reference: format!("@{}", agent.agent_id),
    };
    let blocked = (agent.checkout.is_none()
        && agent
            .worktree_path
            .as_deref()
            .is_some_and(|path| !dir_exists(Path::new(path))))
    .then_some(ClosedBlock::WorktreeGone)
    .or_else(|| child_parent_block(agent, audit, live, listed));
    let context = agent.context.as_ref();
    let description = agent
        .subagent_description
        .as_deref()
        .and_then(single_line_description)
        .or_else(|| agent.activity_line());
    let model = model_display::model_label_source(
        context.and_then(|ctx| ctx.model_display_name.as_deref()),
        context.and_then(|ctx| ctx.model_id.as_deref()),
        agent.model.as_deref(),
    )
    .map(ToOwned::to_owned);
    let effort = context
        .and_then(|ctx| ctx.effort.clone())
        .or_else(|| agent.effort.clone());

    ClosedAgent {
        session: agent.agent_id.clone(),
        kind: agent.kind.clone(),
        handle: row.handle().to_owned(),
        profile: agent
            .profile
            .as_deref()
            .map(|profile| public_profile_name(profile).to_owned()),
        description,
        worktree,
        worktree_path: agent.worktree_path.clone(),
        branch: agent.worktree_branch.clone(),
        team: agent.team.clone(),
        role: agent.role.clone(),
        parent: row.parent().map(ToOwned::to_owned),
        closed,
        end_reason: agent.end_reason,
        model,
        effort,
        reopen,
        blocked,
    }
}

#[cfg(test)]
mod tests;
