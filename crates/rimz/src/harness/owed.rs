//! Wakes and prompts still owed to a supervised agent session.

use crate::Store;
use crate::agents::AgentState;
use crate::ids::{AgentKind, AgentSessionId};
use crate::message::turn_wait::TurnWaitView;
use crate::store::StoreErr;
use crate::store::run::{ParkCause, RunRecord};
use crate::store::runtime::RuntimeDropReason;
use crate::store::snapshot::find_agent;

use super::fleet::FleetRuns;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum OwedReading<T> {
    Owed(OwedWake),
    None(T),
    Unread(T),
}

/// Whether this session is still owed a harness wake, or a prompt a person or
/// an agent sent it. Each term is read before the writes that would hide it.
/// An unread session reads as no wake here; only strand settlement needs
/// to distinguish it from nothing owed.
///
/// The fleet term goes first: the digest reporter stamps `report_message_id`
/// on the child rows and only then queues the digest, so a reader that finds
/// the rows unstamped is owed, and one that finds them stamped reads the queue
/// afterwards, where the digest by then is. Reading the queue first would
/// widen that window by this reader's own projection and runs-directory time.
///
/// The team reporter queues before stamping the run: an open run is owed
/// (unless its board already reads Done), and a settled run's report is in
/// the later queue read. That read must therefore count `TeamReport` too.
///
/// The workflow term reads every run of the room that the agent started
/// without `--detach`: its report is owed until the report is struck, and the
/// run queues the report before it strikes it, so a reader that finds it struck
/// finds the report in the later queue read.
///
/// The answer term reads the agent's call record: a `stay: false` agent whose call has a
/// schema and no answer owes it until it hands one in or its deadline stops it.
///
/// A continue a compaction command owes counts from the queue read alone, from
/// its queuing until it is terminal; a smart-compaction reminder owes nothing.
///
/// The wait terms keep `TurnWaitView`'s order, catalog → queue → rollup: a
/// wake publishes its message record before it consumes its catalog row, and a
/// provider's turn start lands before the delivery ack settles that record, so
/// every wake in flight shows in at least one of the three reads. The prompt
/// term comes last, from the same queue read.
///
/// Accepted gap, now bounded by the reporter's own two lock holds: it stamps
/// and queues under separate locks, so a parent Stop landing between them can
/// complete with a digest about to be queued. Keep that tested durability
/// sequence; the stranded-park settle closes its half with a second look.
pub fn owed_wake(
    store: &Store,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> Result<Option<OwedWake>, StoreErr> {
    Ok(match read_owed_wake(store, kind, agent_id, |_, _, _| ())? {
        OwedReading::Owed(wake) => Some(wake),
        OwedReading::None(()) | OwedReading::Unread(()) => None,
    })
}

/// Read a wake, or capture evidence from the same rows when none was found.
/// A missing card with an open audit row is unread unless the rows name a
/// reason for its exclusion from the snapshot.
pub(super) fn read_owed_wake<T>(
    store: &Store,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    evidence: impl FnOnce(Option<&AgentState>, Option<&AgentState>, Option<RuntimeDropReason>) -> T,
) -> Result<OwedReading<T>, StoreErr> {
    let rows = store.audit_rows()?;
    let row = rows.find(kind, agent_id);
    if let Some(launcher) = row {
        let has_members = super::fleet::has_members(rows.iter(), launcher);
        let launched_team = rows
            .iter()
            .any(|agent| agent.is_team_seat() && agent.launcher_is(launcher));
        if has_members || launched_team {
            let runs = super::run::listing(store.paths())?;
            if has_members && !owing_members(rows.iter(), &runs, launcher).is_empty() {
                return Ok(OwedReading::Owed(OwedWake::Subagents));
            }
            if launched_team
                && super::fleet::owed_team_runs(rows.iter(), &runs, launcher)
                    .into_iter()
                    .any(team_owes)
            {
                return Ok(OwedReading::Owed(OwedWake::Team));
            }
        }
        if crate::store::workflow_run::list(store.paths())?
            .iter()
            .any(|run| owes_report_to(run, launcher))
        {
            return Ok(OwedReading::Owed(OwedWake::Workflow));
        }
    }
    let view = TurnWaitView::load(store)?;
    let Some(agent) = find_agent(&view.snapshot.agents, kind, agent_id) else {
        let open = row.filter(|row| row.ended_at.is_none());
        let dropped_by = open.and_then(|row| rows.runtime_drop_reason(row, view.snapshot.now));
        let evidence = evidence(row, None, dropped_by);
        return Ok(if open.is_some() && dropped_by.is_none() {
            OwedReading::Unread(evidence)
        } else {
            OwedReading::None(evidence)
        });
    };
    if view.soft_compact_in_flight(agent) {
        return Ok(OwedReading::Owed(OwedWake::SoftCompact));
    }
    if !agent.pending_waits.is_empty() {
        return Ok(OwedReading::Owed(OwedWake::Wait));
    }
    if view.wake_in_flight(agent, true) {
        return Ok(OwedReading::Owed(OwedWake::WakeInFlight));
    }
    if let Some(launch_id) = agent.launch_id.as_ref()
        && crate::store::call::owes_answer(store.paths(), launch_id)?
    {
        return Ok(OwedReading::Owed(OwedWake::Answer));
    }
    if view.message_in_flight(agent) {
        return Ok(OwedReading::Owed(OwedWake::Message));
    }
    Ok(OwedReading::None(evidence(row, Some(agent), None)))
}

/// Whether `run` is a run `agent` started without `--detach` that has not yet sent it its
/// report: a run still going, or one ended with its report owed. The workflow term's debt.
fn owes_report_to(run: &crate::store::workflow_run::Record, agent: &AgentState) -> bool {
    run.report && run.starter.is_agent(agent)
}

/// The launched members whose run is open or owes its report: the fleet term's debt.
pub(super) fn owing_members<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    runs: &'a [RunRecord],
    launcher: &AgentState,
) -> Vec<(&'a AgentState, &'a RunRecord)> {
    FleetRuns::of(agents, runs, launcher).unsettled()
}

/// The launched teams' open runs whose board does not read Done: the team term's debt.
pub(super) fn owing_teams<'a, 'agents>(
    agents: impl IntoIterator<Item = &'agents AgentState> + Clone,
    runs: &'a [RunRecord],
    launcher: &AgentState,
) -> Vec<&'a RunRecord> {
    super::fleet::owed_team_runs(agents, runs, launcher)
        .into_iter()
        .filter(|run| team_owes(run))
        .collect()
}

/// A launched team's open run owes while its board does not read Done.
fn team_owes(run: &RunRecord) -> bool {
    let stage = super::scratch::board_stage(&run.worktree_path);
    super::fleet::team_stage_pending(stage.as_ref().map(|stage| stage.name.as_str()))
}

/// What still owes an agent session a wake or a prompt, as the run fold sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwedWake {
    Wait,
    WakeInFlight,
    Subagents,
    Team,
    SoftCompact,
    Message,
    Workflow,
    /// A `stay: false` agent's answer to its call's schema.
    Answer,
}

impl OwedWake {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Wait => "wait",
            Self::WakeInFlight => "wake in flight",
            Self::Subagents => "subagents",
            Self::Team => "team",
            Self::SoftCompact => "soft compaction",
            Self::Message => "message",
            Self::Workflow => "workflow run",
            Self::Answer => "answer",
        }
    }

    /// The park cause a run record stores for this term.
    pub(super) const fn park_cause(self) -> ParkCause {
        match self {
            Self::Wait => ParkCause::Wait,
            Self::WakeInFlight => ParkCause::WakeInFlight,
            Self::Subagents => ParkCause::Subagents,
            Self::Team => ParkCause::Team,
            Self::SoftCompact => ParkCause::SoftCompact,
            Self::Message => ParkCause::Message,
            Self::Workflow | Self::Answer => ParkCause::Wait,
        }
    }
}

#[cfg(test)]
mod tests;
