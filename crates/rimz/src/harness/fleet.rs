//! Shared settlement rules for a launcher's fleet runs.

use std::collections::{HashMap, HashSet};

use crate::agents::AgentState;
use crate::ids::{AgentKind, AgentSessionId};
use crate::store::run::{ReportTo, RunRecord};

/// Newest run of one launched child.
pub(super) fn newest_run<'a>(child: &AgentState, runs: &'a [RunRecord]) -> Option<&'a RunRecord> {
    runs.iter()
        .filter(|run| run.matches_agent(child))
        .max_by_key(|run| run.started_at)
}

/// Who `agent`'s settled work reports to: its launcher, else, for a launch a loop fire
/// started, the booker (the booking chain's first link). A booking stamps no launcher, so the
/// fire's work keeps its own lifecycle and reaches the booker through this rule alone; the
/// booking's `on` narrows which outcomes do ([`reports_outcome`]).
pub fn report_recipient(agent: &AgentState) -> Option<(&AgentKind, &AgentSessionId)> {
    agent.launcher().or_else(|| {
        agent.loop_fire.as_ref()?;
        let booker = agent.loop_booked_by.first()?;
        Some((&booker.kind, &booker.agent_id))
    })
}

/// Whether `agent`'s settled work ending `status` reaches [`report_recipient`]: every end of a
/// launcher's child, and of a fire's work the ends its booking's `on` keeps, a delivered report
/// (`Completed`) being a success and any other end a failure.
pub fn reports_outcome(agent: &AgentState, status: crate::store::run::RunStatus) -> bool {
    if agent.launcher().is_some() {
        return true;
    }
    let delivered = status == crate::store::run::RunStatus::Completed;
    match agent.loop_on {
        Some(crate::config::CheckOn::Fail) => !delivered,
        Some(crate::config::CheckOn::Success) => delivered,
        Some(crate::config::CheckOn::Any) | None => true,
    }
}

/// [`AgentState::launcher_is`] on [`report_recipient`].
pub fn reports_to(agent: &AgentState, candidate: &AgentState) -> bool {
    report_recipient(agent).is_some_and(|(kind, id)| {
        candidate.launch_id.as_ref() == Some(id)
            || (kind == &candidate.kind && candidate.answers_to(id))
    })
}

/// Whether `run`'s settled report is guaranteed to reach `caller` however `row` ends: the run
/// reports to its launcher (`ReportTo::Launcher`), `row` reports to `caller`, and every outcome
/// reaches that recipient.
pub(crate) fn run_reports_to_caller(
    run: &RunRecord,
    row: &AgentState,
    caller: &AgentState,
) -> bool {
    FleetRuns::reports_to_launcher(run)
        && reports_to(row, caller)
        && reports_outcome(row, crate::store::run::RunStatus::Completed)
        && reports_outcome(row, crate::store::run::RunStatus::Failed)
}

/// Non-team-seat agents reporting to `launcher` or its launch members (what `launcher` launched
/// plus what its bookings' fires launched), in registration order.
pub fn reporting_fleet<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    launcher: &AgentState,
) -> Vec<&'a AgentState> {
    let members =
        crate::agents::state::launch_members(agents.clone(), &launcher.kind, launcher.launch_key());
    let mut fleet: Vec<_> = agents
        .into_iter()
        .filter(|agent| !agent.is_team_seat())
        .filter(|agent| {
            reports_to(agent, launcher) || members.iter().any(|member| reports_to(agent, member))
        })
        .collect();
    fleet.sort_by_key(|agent| (agent.registered_at, agent.agent_id.clone()));
    fleet
}

/// Newest non-peer run and all open or unclaimed peer turns per member, deduplicated by run id and
/// ordered as [`reporting_fleet`] orders its members. A member whose selected run reports to nobody
/// has no row.
pub struct FleetRuns<'a>(Vec<(&'a AgentState, &'a RunRecord)>);

fn push_unique(bucket: &mut Vec<usize>, index: usize) {
    if bucket.last() != Some(&index) {
        bucket.push(index);
    }
}

fn join_fleet_runs<'a, I>(
    fleet: Vec<&'a AgentState>,
    mut runs_for: impl FnMut(&'a AgentState) -> I,
) -> FleetRuns<'a>
where
    I: IntoIterator<Item = &'a RunRecord>,
{
    let mut seen = HashSet::new();
    let mut joined = Vec::new();
    for child in fleet {
        let mut newest: Option<&'a RunRecord> = None;
        let mut peers = Vec::new();
        for run in runs_for(child) {
            if !run.matches_agent(child) {
                continue;
            }
            if run.peer.is_some() {
                if !run.status.is_terminal() || run.owes_report() {
                    peers.push(run);
                }
            } else if newest.is_none_or(|previous| previous.started_at <= run.started_at) {
                newest = Some(run);
            }
        }
        for run in newest.into_iter().chain(peers) {
            if FleetRuns::reports_to_launcher(run) && seen.insert(&run.run_id) {
                joined.push((child, run));
            }
        }
    }
    FleetRuns(joined)
}

pub(super) struct LaunchRows<'a> {
    agents: Vec<&'a AgentState>,
    by_id: HashMap<&'a AgentSessionId, Vec<usize>>,
}

impl<'a> LaunchRows<'a> {
    pub(super) fn new(agents: impl IntoIterator<Item = &'a AgentState>) -> Self {
        let agents: Vec<_> = agents.into_iter().collect();
        let mut by_id = HashMap::new();
        for (index, agent) in agents.iter().enumerate() {
            for id in agent.identity_ids() {
                push_unique(by_id.entry(id).or_default(), index);
            }
        }
        Self { agents, by_id }
    }

    pub(super) fn near(&self, id: &AgentSessionId) -> Vec<&'a AgentState> {
        self.near_indices(id)
            .into_iter()
            .map(|index| self.agents[index])
            .collect()
    }

    fn near_indices(&self, id: &AgentSessionId) -> Vec<usize> {
        let Some(direct) = self.by_id.get(id) else {
            return Vec::new();
        };
        let mut indices = direct.clone();
        for &index in direct {
            if let Some(launch) = self.agents[index].launch_id.as_ref()
                && launch != id
                && let Some(siblings) = self.by_id.get(launch)
            {
                indices.extend_from_slice(siblings);
            }
        }
        indices.sort_unstable();
        indices.dedup();
        indices
    }
}

/// One projection's keyed fleet joins; member and run order match [`FleetRuns::of`].
pub(super) struct FleetRunIndex<'a> {
    agents: &'a [AgentState],
    runs: &'a [RunRecord],
    launch_rows: LaunchRows<'a>,
    children: HashMap<&'a AgentSessionId, Vec<usize>>,
    runs_by_id: HashMap<&'a AgentSessionId, Vec<usize>>,
    runs_by_name: HashMap<&'a str, Vec<usize>>,
    owed_teams: HashMap<&'a AgentSessionId, Vec<(usize, &'a AgentState, &'a RunRecord)>>,
}

impl<'a> FleetRunIndex<'a> {
    pub(super) fn new(agents: &'a [AgentState], runs: &'a [RunRecord]) -> Self {
        let launch_rows = LaunchRows::new(agents);
        let mut children: HashMap<_, Vec<_>> = HashMap::new();
        for (index, agent) in agents.iter().enumerate() {
            if !agent.is_team_seat()
                && let Some((_, id)) = report_recipient(agent)
            {
                children.entry(id).or_default().push(index);
            }
        }
        let mut runs_by_id = HashMap::new();
        let mut runs_by_name: HashMap<_, Vec<_>> = HashMap::new();
        let mut owed_teams: HashMap<_, Vec<_>> = HashMap::new();
        let mut team_leaders = HashMap::new();
        for (run_index, run) in runs.iter().enumerate() {
            for id in [
                run.peer.as_ref().map(|peer| &peer.launch_id),
                run.team.as_ref().map(|team| &team.launch_id),
                run.launch_id.as_ref(),
                run.agent_id.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                push_unique(runs_by_id.entry(id).or_default(), run_index);
            }
            if run.agent_launch_id().is_none()
                && let Some(name) = run.agent_name.as_deref()
            {
                runs_by_name.entry(name).or_default().push(run_index);
            }
            if !run.status.is_terminal()
                && FleetRuns::reports_to_launcher(run)
                && let Some(team) = &run.team
            {
                let leader = *team_leaders
                    .entry((&run.kind, &team.launch_id))
                    .or_insert_with(|| {
                        crate::address::launch_row(
                            launch_rows.near(&team.launch_id),
                            &run.kind,
                            &team.launch_id,
                        )
                    });
                if let Some(leader) = leader
                    && let Some((_, launcher_id)) = leader.launcher()
                {
                    owed_teams
                        .entry(launcher_id)
                        .or_default()
                        .push((run_index, leader, run));
                }
            }
        }
        Self {
            agents,
            runs,
            launch_rows,
            children,
            runs_by_id,
            runs_by_name,
            owed_teams,
        }
    }

    pub(super) fn of(&self, launcher: usize) -> FleetRuns<'a> {
        let launcher = &self.agents[launcher];
        let near = self.launch_rows.near_indices(launcher.launch_key());
        let mut pool: Vec<_> = near
            .iter()
            .flat_map(|&index| self.agents[index].identity_ids())
            .filter_map(|id| self.children.get(id))
            .flatten()
            .copied()
            .collect();
        if pool.is_empty() {
            return FleetRuns(Vec::new());
        }
        pool.extend_from_slice(&near);
        pool.sort_unstable();
        pool.dedup();
        let fleet = reporting_fleet(pool.iter().map(|&index| &self.agents[index]), launcher);
        join_fleet_runs(fleet, |child| {
            let mut indices: Vec<_> = [
                self.runs_by_id.get(&child.agent_id),
                child
                    .launch_id
                    .as_ref()
                    .and_then(|id| self.runs_by_id.get(id)),
                child
                    .name
                    .as_deref()
                    .and_then(|name| self.runs_by_name.get(name)),
            ]
            .into_iter()
            .flatten()
            .flatten()
            .copied()
            .collect();
            indices.sort_unstable();
            indices.dedup();
            indices.into_iter().map(|index| &self.runs[index])
        })
    }

    pub(super) fn owed_team_runs(&self, launcher: usize) -> Vec<&'a RunRecord> {
        let launcher = &self.agents[launcher];
        let mut owed: Vec<_> = launcher
            .identity_ids()
            .filter_map(|id| self.owed_teams.get(id))
            .flatten()
            .filter(|(_, leader, _)| leader.launcher_is(launcher))
            .map(|&(run_index, _, run)| (run_index, run))
            .collect();
        owed.sort_unstable_by_key(|(index, _)| *index);
        owed.dedup_by_key(|(index, _)| *index);
        owed.into_iter().map(|(_, run)| run).collect()
    }
}

/// Open team runs report once at Done, separately from the per-member fleet digest.
fn open_team_runs<'a, 'agents>(
    agents: impl IntoIterator<Item = &'agents AgentState> + Clone,
    runs: &'a [RunRecord],
    launcher: &AgentState,
    owes: fn(&AgentState, &AgentState) -> bool,
) -> Vec<&'a RunRecord> {
    runs.iter()
        .filter(|run| {
            !run.status.is_terminal()
                && run.team.as_ref().is_some_and(|team| {
                    crate::address::launch_row(agents.clone(), &run.kind, &team.launch_id)
                        .is_some_and(|leader| owes(leader, launcher))
                })
        })
        .collect()
}

/// Open team runs whose Done the launcher is still owed; a `ReportTo::Nobody` team owes none.
pub(super) fn owed_team_runs<'a, 'agents>(
    agents: impl IntoIterator<Item = &'agents AgentState> + Clone,
    runs: &'a [RunRecord],
    launcher: &AgentState,
) -> Vec<&'a RunRecord> {
    let mut owed = open_team_runs(agents, runs, launcher, AgentState::launcher_is);
    owed.retain(|run| run.report_to == ReportTo::Launcher);
    owed
}

fn team_cohort_gone<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    instance: &crate::ids::TeamInstanceId,
) -> bool {
    crate::address::team_cohorts(agents)
        .into_iter()
        .find(|cohort| &cohort.instance == instance)
        .is_none_or(|cohort| {
            cohort.members.iter().all(|member| {
                crate::store::runtime::agent_liveness(member)
                    == crate::store::runtime::AgentLiveness::Dead
            })
        })
}

/// A hand-edited Done board leaves its run open with no report coming.
pub(super) fn team_stage_pending(stage: Option<&str>) -> bool {
    stage != Some(crate::config::DONE_STAGE)
}

/// Open runs reporting to this launcher whose whole cohort has ended, a booked fire's team
/// included.
pub fn ended_team_runs<'a, 'agents>(
    agents: impl IntoIterator<Item = &'agents AgentState> + Clone,
    runs: &'a [RunRecord],
    launcher: &AgentState,
) -> Vec<&'a RunRecord> {
    open_team_runs(agents.clone(), runs, launcher, reports_to)
        .into_iter()
        .filter(|run| {
            run.team
                .as_ref()
                .is_some_and(|team| team_cohort_gone(agents.clone(), &team.instance))
        })
        .collect()
}

impl<'a> FleetRuns<'a> {
    /// A run held open for its provider's refill: `run::claim_limit_hold` stores the
    /// hold, and the child's next turn, a newer pausing stop (a limit or an overload)
    /// or a reopen clears it; a terminal run keeps it.
    pub fn is_held(run: &RunRecord) -> bool {
        !run.status.is_terminal() && run.limit_hold.is_some()
    }

    /// A run whose answers its launcher's report carries; a `ReportTo::Nobody` run reports to
    /// nobody.
    pub(super) fn reports_to_launcher(run: &RunRecord) -> bool {
        run.report_to == ReportTo::Launcher
    }

    pub fn of(
        agents: impl IntoIterator<Item = &'a AgentState> + Clone,
        runs: &'a [RunRecord],
        launcher: &AgentState,
    ) -> Self {
        join_fleet_runs(reporting_fleet(agents, launcher), |_| runs.iter())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn any_running(&self) -> bool {
        self.0.iter().any(|(_, run)| !run.status.is_terminal())
    }

    /// Whether an open run is still working, not held for its provider's refill. A fire's
    /// work holds back no digest of its booker's own launches.
    pub fn any_working(&self) -> bool {
        self.0.iter().any(|(child, run)| {
            Self::holds(child) && !run.status.is_terminal() && !Self::is_held(run)
        })
    }

    /// Whether `child`'s run can hold its recipient: a fire's work reports to its booker
    /// and never holds it, since the booking stamped no launcher.
    fn holds(child: &AgentState) -> bool {
        child.launcher().is_some()
    }

    /// Open rows held for a provider's refill, in member order.
    pub fn held(&self) -> Vec<(&'a AgentState, &'a RunRecord)> {
        self.0
            .iter()
            .copied()
            .filter(|(_, run)| Self::is_held(run))
            .collect()
    }

    pub(super) fn unsettled(&self) -> Vec<(&'a AgentState, &'a RunRecord)> {
        self.0
            .iter()
            .copied()
            .filter(|(child, run)| {
                Self::holds(child) && (!run.status.is_terminal() || run.owes_report())
            })
            .collect()
    }

    /// Terminal rows in member order; claimed peer turns have left the fleet.
    pub fn settled(&self) -> Vec<(&'a AgentState, &'a RunRecord)> {
        self.0
            .iter()
            .copied()
            .filter(|(_, run)| run.status.is_terminal())
            .collect()
    }

    /// Settled rows no digest carried and no caller joined, in member order.
    pub fn unreported(&self) -> Vec<(&'a AgentState, &'a RunRecord)> {
        self.0
            .iter()
            .copied()
            .filter(|(_, run)| run.owes_report())
            .collect()
    }
}

#[cfg(test)]
mod tests;
