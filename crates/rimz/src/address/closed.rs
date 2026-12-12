use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};

use super::AddressContext;
use super::selector::{self, AgentRow};
use crate::agents::{AgentState, ParkDemotion, model_display, single_line_description};
use crate::config::public_profile_name;
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::ids::{AgentKind, AgentSessionId};
use crate::store::snapshot::SidebarSnapshot;
use crate::utils::path::normalize_path_lexical;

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
) -> Result<Vec<ClosedAgent>, ClosedRosterError> {
    let projection =
        crate::store::runtime::audit_projection(state).map_err(ClosedRosterError::from_display)?;
    let audit = closed_snapshot(runtime, projection.agents, now);
    Ok(filter(
        &audit,
        live,
        reader,
        now,
        window,
        worktree_name,
        Path::is_dir,
    ))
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

    let mut seen_sessions = BTreeSet::new();
    let mut rows = Vec::new();
    for row in listed
        .iter()
        .filter(|row| !row.live() && !row.agent().replaced)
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
            && let (Some(team), Some(role)) = (agent.team.as_deref(), agent.role.as_deref())
            && live_seats.contains(&(team, role, normalized_lane(agent)))
        {
            continue;
        }
        if !seen_sessions.insert(agent.agent_id.as_str()) {
            continue;
        }
        rows.push(build_closed_agent(
            row,
            clock,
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

fn live_team_seats<'a>(
    listed: &'a [AgentRow<'a>],
) -> BTreeSet<(&'a str, &'a str, Option<PathBuf>)> {
    listed
        .iter()
        .filter(|row| row.live() && !row.agent().is_launched_child())
        .filter_map(|row| {
            let agent = row.agent();
            let team = agent.team.as_deref()?;
            let role = agent.role.as_deref()?;
            Some((team, role, normalized_lane(agent)))
        })
        .collect()
}

fn normalized_lane(agent: &AgentState) -> Option<PathBuf> {
    agent
        .lane_path()
        .map(|path| normalize_path_lexical(Path::new(path)))
}

fn closed_clock(agent: &AgentState) -> ClosedClock {
    match agent.ended_at {
        Some(ended_at) => ClosedClock::Ended(ended_at),
        None => ClosedClock::Activity(agent.last_activity),
    }
}

fn build_closed_agent(
    row: &AgentRow<'_>,
    closed: ClosedClock,
    worktree_name: &mut impl FnMut(&Path) -> Option<String>,
    dir_exists: &mut impl FnMut(&Path) -> bool,
) -> ClosedAgent {
    let agent = row.agent();
    let worktree = agent
        .lane_path()
        .and_then(|path| worktree_name(Path::new(path)));
    let team_role = (!agent.is_launched_child())
        .then(|| agent.team.as_deref().zip(agent.role.as_deref()))
        .flatten();
    let reopen = Reopen::for_row(
        &format!("@{}", agent.agent_id),
        team_role,
        worktree.as_deref(),
    );
    let blocked = agent
        .worktree_path
        .as_deref()
        .is_some_and(|path| !dir_exists(Path::new(path)))
        .then_some(ClosedBlock::WorktreeGone);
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
        model,
        effort,
        reopen,
        blocked,
    }
}

#[cfg(test)]
mod tests;
