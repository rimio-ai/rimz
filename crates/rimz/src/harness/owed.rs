//! Wakes and prompts still owed to a supervised agent session.

use std::borrow::Cow;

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
}

/// Whether this session is still owed a harness wake, or a prompt a person or
/// an agent sent it. Each term is read before the writes that would hide it.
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
/// The ask term reads `records/raised.json` lock-free before `TurnWaitView::load`,
/// matching `cli::answer::answer_raised`'s write order (dispatch the human answer
/// message first, then withdraw the ask): a reader that misses the withdrawn ask
/// sees the dispatched message in the later queue read. A live (`ended_at.is_none()`)
/// session with a raised ask that is `Open`, or `Armed` at or before the hook ingress
/// instant and unanswered by a strictly later human turn, holds the run open before
/// both `Message` and `Answer` so a `stay: false` agent with a schema can ask the
/// user before any submit reminder is queued.
///
/// The prompt term (`Message`) precedes `Answer`, so an in-flight human or peer
/// prompt (including a `rimz answer` reply after the ask closes) wakes the agent
/// before any submit reminder queues.
///
/// The answer term reads the agent's call record: a `stay: false` agent whose call has a
/// schema and no answer owes it until it hands one in or its deadline stops it.
///
/// A continue a compaction command owes counts while its non-terminal record is
/// on the queue and the live row's mark (`continue_owed`) has not been settled
/// or cleared; a smart-compaction reminder owes nothing.
///
/// The wait terms keep `TurnWaitView`'s order, catalog → queue → rollup: a
/// wake publishes its message record before it consumes its catalog row, and a
/// provider's turn start lands before the delivery ack settles that record, so
/// every wake in flight shows in at least one of the three reads. The prompt
/// term reads from the same queue snapshot, ahead of `Answer`.
///
/// The row-gated terms read the runtime snapshot's row, else the retained
/// Audit row with its context sidecar (read after the catalog and queue) when
/// the durable row is open and not deliberately excluded from the snapshot
/// (`Replaced`, `Superseded`, or `GhostTtl`). The debt lives in the queue,
/// the catalog, and the call record, so a published runtime copy that omits
/// or expels an open row must not read as nothing owed. A session that is
/// ended, deliberately excluded, or absent from both sources owes nothing
/// from those terms.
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
        OwedReading::None(()) => None,
    })
}

/// Read a wake, or capture evidence from the same rows when none was found.
/// When the runtime snapshot lacks the card for an open durable row without a
/// deliberate exclusion reason, the row-gated terms fall back to the retained
/// Audit row with its context sidecar and attach unattached waits onto it.
pub(super) fn read_owed_wake<T>(
    store: &Store,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    evidence: impl FnOnce(Option<&AgentState>, Option<&AgentState>, Option<RuntimeDropReason>) -> T,
) -> Result<OwedReading<T>, StoreErr> {
    let rows = store.audit_rows()?;
    let row = rows.find(kind, agent_id);
    if let Some(launcher) = row {
        let has_members = !super::fleet::reporting_fleet(rows.iter(), launcher).is_empty();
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
        if crate::store::workflow_run::listing(store.paths())?
            .iter()
            .any(|run| owes_report_to(run, launcher))
        {
            return Ok(OwedReading::Owed(OwedWake::Workflow));
        }
    }
    // Read `raised.json` before `TurnWaitView::load` so the read order follows
    // `answer_raised`'s write order (dispatch the human message, then withdraw the ask).
    let raised = crate::store::raised::read(store.paths());
    let mut view = TurnWaitView::load(store)?;
    let (agent, card_in_snapshot) =
        if let Some(card) = find_agent(&view.snapshot.agents, kind, agent_id) {
            (Cow::Borrowed(card), true)
        } else {
            let open = row.filter(|row| row.ended_at.is_none());
            let dropped_by = open.and_then(|row| rows.runtime_drop_reason(row, view.snapshot.now));
            if open.is_none() || dropped_by.is_some() {
                return Ok(OwedReading::None(evidence(row, None, dropped_by)));
            }
            let Some(mut fallback) =
                store.agent_with_context(kind, agent_id, crate::RuntimeScope::Audit)?
            else {
                return Ok(OwedReading::None(evidence(row, None, None)));
            };
            if fallback.ended_at.is_some() {
                return Ok(OwedReading::None(evidence(Some(&fallback), None, None)));
            }
            view.unattached_waits.attach_row(&mut fallback);
            (Cow::Owned(fallback), false)
        };
    if view.soft_compact_in_flight(&agent) {
        return Ok(OwedReading::Owed(OwedWake::SoftCompact));
    }
    if !agent.pending_waits.is_empty() {
        return Ok(OwedReading::Owed(OwedWake::Wait));
    }
    if view.wake_in_flight(&agent, true) {
        return Ok(OwedReading::Owed(OwedWake::WakeInFlight));
    }
    if agent.ended_at.is_none()
        && raised
            .awaiting_ask(&agent.kind, &agent.agent_id, store.hook_ingress_at())
            .is_some()
    {
        return Ok(OwedReading::Owed(OwedWake::Ask));
    }
    if view.message_in_flight(&agent) {
        return Ok(OwedReading::Owed(OwedWake::Message));
    }
    if let Some(launch_id) = agent.launch_id.as_ref()
        && crate::store::call::load(store.paths(), launch_id)?
            .is_some_and(|record| record.owes_answer())
    {
        return Ok(OwedReading::Owed(OwedWake::Answer));
    }
    let card = card_in_snapshot.then_some(agent.as_ref());
    Ok(OwedReading::None(evidence(row, card, None)))
}

/// Resolve `(kind, agent_id)` from the runtime snapshot's `agents`, falling
/// back to its retained Audit row with its context sidecar when omitted.
pub(super) fn resolve_agent<'a>(
    store: &Store,
    agents: &'a [AgentState],
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> Result<Option<Cow<'a, AgentState>>, StoreErr> {
    if let Some(agent) = find_agent(agents, kind, agent_id) {
        return Ok(Some(Cow::Borrowed(agent)));
    }
    Ok(store
        .agent_with_context(kind, agent_id, crate::RuntimeScope::Audit)?
        .map(Cow::Owned))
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
    /// An open or armed raised ask awaiting the user.
    Ask,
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
            Self::Ask => "raised ask",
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
            Self::Message | Self::Ask => ParkCause::Message,
            Self::Workflow | Self::Answer => ParkCause::Wait,
        }
    }
}

#[cfg(test)]
mod tests;
