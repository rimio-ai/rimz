//! Runtime projection for durable store records.
//!
//! Expel is read-time filtering: default live views keep only records whose
//! recorded owner process is still the same live process. Audit views bypass
//! this filter and read durable history as written.

use jiff::Timestamp;

use crate::agents::state::LaunchHolders;
use crate::agents::{AgentState, AgentStatus};
use crate::ids::{AgentKind, AgentSessionId};
use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
use crate::proc::ProcessLiveness;
use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use super::session_death;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeScope {
    Runtime,
    Audit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RuntimeDropReason {
    Replaced,
    Superseded,
    GhostTtl,
}

/// Shared durable rows, including ended sessions, without derived replaced marks.
/// Role decisions require the replaced marks of [`RuntimeProjection`] in [`RuntimeScope::Audit`],
/// not these raw rows.
#[derive(Clone, Debug, Default)]
pub struct AuditRows {
    agents: super::snapshot::AgentRollup,
    replaced: Arc<OnceLock<HashSet<(AgentKind, AgentSessionId)>>>,
}

impl AuditRows {
    pub(super) fn new(agents: super::snapshot::AgentRollup) -> Self {
        Self {
            agents,
            replaced: Arc::default(),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &AgentState> + Clone {
        self.agents.iter()
    }

    pub fn find(&self, kind: &str, agent_id: &AgentSessionId) -> Option<&AgentState> {
        self.agents.find(kind, agent_id)
    }

    /// The snapshot exclusions the durable rows can explain for a missing open card.
    pub(crate) fn runtime_drop_reason(
        &self,
        row: &AgentState,
        now: Timestamp,
    ) -> Option<RuntimeDropReason> {
        if row_replaced(row, self.iter()) {
            Some(RuntimeDropReason::Replaced)
        } else if session_death::runtime_superseded(row, self.iter()) {
            Some(RuntimeDropReason::Superseded)
        } else if session_death::runtime_ghost(now, row) {
            Some(RuntimeDropReason::GhostTtl)
        } else {
            None
        }
    }

    /// Copy one row with the same replaced mark as the full Audit projection.
    pub(crate) fn marked_copy(&self, agent: &AgentState) -> AgentState {
        let replaced = self.replaced.get_or_init(|| {
            let holders = LaunchHolders::new(self.iter());
            self.iter()
                .filter(|row| holders.replaced(row))
                .map(|row| (row.kind.clone(), row.agent_id.clone()))
                .collect()
        });
        let mut projected = agent.clone();
        projected.replaced = replaced.contains(&(agent.kind.clone(), agent.agent_id.clone()));
        super::snapshot::count_rows_materialized(1);
        projected
    }
}

/// Read shared durable rows without a writer-capable [`crate::Store`].
pub(crate) fn audit_rows(paths: &crate::StatePaths) -> crate::store::snapshot::Result<AuditRows> {
    let (_, agents, _) = super::snapshot::catch_up_rollup(paths)?;
    Ok(AuditRows::new(agents))
}

/// Process liveness for an agent session record relative to the observer's PID
/// namespace.
///
/// - [`AgentLiveness::Live`]: the recorded non-daemon owner is verified live in the observer's PID
///   namespace (same PID and compatible start token).
/// - [`AgentLiveness::Dead`]: the recorded owner is proven dead in the observer's PID namespace.
/// - [`AgentLiveness::Unknown`]: no owner is recorded, or the owner is a shared
///   [`RuntimeOwnerKind::Daemon`] whose process is not proven dead.
/// - [`AgentLiveness::ForeignNamespace`]: the recorded non-daemon owner carries a PID-namespace tag
///   from a different Linux PID namespace, so this observer cannot prove whether the process is
///   still running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentLiveness {
    Live { pid: u32 },
    Dead,
    Unknown,
    ForeignNamespace,
}

/// Whether an ended, unreplaced agent session still has a live (or unverifiable
/// foreign-namespace) process that no unended session has superseded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StragglerLiveness {
    /// Not a straggler (unended, replaced, non-agent owner, dead/unknown owner, or
    /// superseded by an unended row sharing the same OS process).
    None,
    /// Ended, unreplaced `RuntimeOwnerKind::Agent` row whose process is verified live
    /// in the observer's PID namespace and not held by any unended row.
    Live { pid: u32 },
    /// Ended, unreplaced `RuntimeOwnerKind::Agent` row whose process lives in another
    /// PID namespace and is not held by any unended row; resume paths fail closed.
    ForeignNamespace,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuntimeProjection {
    pub ended: BTreeSet<(AgentKind, AgentSessionId)>,
    pub expelled: BTreeSet<(AgentKind, AgentSessionId)>,
    pub agents: Vec<AgentState>,
    /// Every terminal [`super::snapshot::ResumeOutcome`] within retention.
    ///
    /// Independent of liveness scope, for durable retry/demotion decisions.
    pub resume_outcomes: Vec<super::snapshot::ResumeOutcome>,
}

/// Read the durable agent rollup without opening a writer-capable [`crate::Store`].
pub(crate) fn audit_projection(
    paths: &crate::StatePaths,
) -> crate::store::snapshot::Result<RuntimeProjection> {
    let (_, agents, resume_outcomes) = super::snapshot::catch_up_rollup(paths)?;
    Ok(RuntimeProjection::from_parts(
        &agents,
        RuntimeScope::Audit,
        resume_outcomes,
    ))
}

impl RuntimeProjection {
    /// Audit keeps every row, so it owns a copy of each; runtime owns only
    /// the rows it keeps.
    pub(super) fn from_parts(
        agents: &super::snapshot::AgentRollup,
        scope: RuntimeScope,
        resume_outcomes: Vec<super::snapshot::ResumeOutcome>,
    ) -> Self {
        match scope {
            RuntimeScope::Audit => {
                let holders = LaunchHolders::new(agents.iter());
                let mut projected = agents.to_vec();
                for agent in &mut projected {
                    agent.replaced = holders.replaced(agent);
                }
                Self {
                    ended: ended_keys(agents.iter()),
                    expelled: BTreeSet::new(),
                    agents: projected,
                    resume_outcomes,
                }
            }
            RuntimeScope::Runtime => Self::runtime_from_refs(agents.iter(), resume_outcomes),
        }
    }

    /// Audit-scoped projection over borrowed rows that keeps every durable row
    /// (with `replaced` marks intact) while computing the exact same `ended` and
    /// runtime-`expelled` key sets as [`Self::runtime_from_refs`] in a single
    /// pass. Used by single-pass Audit snapshot assembly so hosting reads get
    /// both complete Audit rows and identical `fenced_sessions` without folding
    /// the event log twice.
    pub(super) fn audit_with_fenced<'a>(
        agents: impl IntoIterator<Item = &'a AgentState>,
        resume_outcomes: Vec<super::snapshot::ResumeOutcome>,
    ) -> Self {
        let agents = agents.into_iter().collect::<Vec<_>>();
        let classified = classify_runtime_rows(&agents);
        let mut ended = BTreeSet::new();
        let mut expelled = BTreeSet::new();
        let mut projected = Vec::with_capacity(classified.len());
        for row in classified {
            if row.agent.ended_at.is_some() {
                ended.insert((row.agent.kind.clone(), row.agent.agent_id.clone()));
            } else if !row.visible {
                expelled.insert((row.agent.kind.clone(), row.agent.agent_id.clone()));
            }
            let mut copy = row.agent.clone();
            copy.replaced = row.replaced;
            projected.push(copy);
        }
        super::snapshot::count_rows_materialized(projected.len() as u64);
        Self {
            ended,
            expelled,
            agents: projected,
            resume_outcomes,
        }
    }

    /// The runtime-scoped projection over borrowed rows, cloning only the
    /// rows it keeps — a long-lived reader's rollup stays shared. A launched
    /// child that is not visible on its own stays while its parent is visible
    /// and has no parent of its own; an ended grandchild drops out. A row a
    /// swap replaced drops out whatever its liveness, and a live one is
    /// expelled so provider rediscovery cannot graft it back. A bound
    /// replacement that failed stays under the handle when its owner is dead.
    pub(crate) fn runtime_from_refs<'a>(
        agents: impl IntoIterator<Item = &'a AgentState>,
        resume_outcomes: Vec<super::snapshot::ResumeOutcome>,
    ) -> Self {
        let agents = agents.into_iter().collect::<Vec<_>>();
        let classified = classify_runtime_rows(&agents);
        let mut ended = BTreeSet::new();
        let mut expelled = BTreeSet::new();
        let mut kept = Vec::new();
        for row in classified {
            if row.agent.ended_at.is_some() {
                ended.insert((row.agent.kind.clone(), row.agent.agent_id.clone()));
            } else if !row.visible {
                expelled.insert((row.agent.kind.clone(), row.agent.agent_id.clone()));
            }
            if row.visible {
                kept.push(project_visible_row(row.agent, row.runtime_visible));
            }
        }
        super::snapshot::count_rows_materialized(kept.len() as u64);
        Self {
            ended,
            expelled,
            agents: kept,
            resume_outcomes,
        }
    }
}

struct ClassifiedRow<'a> {
    agent: &'a AgentState,
    replaced: bool,
    visible: bool,
    runtime_visible: bool,
}

fn row_independently_visible(agent: &AgentState, replaced: bool, runtime_visible: bool) -> bool {
    !replaced && (runtime_visible || failed_swap_holder(agent))
}

fn parent_can_keep_launched_child(parent: &AgentState, independently_visible: bool) -> bool {
    parent.parent_agent_id.is_none() && independently_visible
}

fn project_visible_row(agent: &AgentState, runtime_visible: bool) -> AgentState {
    let mut copy = AgentState {
        replaced: false,
        ..agent.clone()
    };
    if !runtime_visible {
        drop_owner_ancestry(&mut copy);
    }
    copy
}

fn row_replaced<'a>(agent: &AgentState, agents: impl IntoIterator<Item = &'a AgentState>) -> bool {
    let key = agent.launch_key();
    LaunchHolders::new(agents.into_iter().filter(|other| other.launch_key() == key)).replaced(agent)
}

fn classify_single_runtime_row(
    agent: &AgentState,
    agents: &super::snapshot::AgentRollup,
) -> (bool, bool) {
    let replaced = row_replaced(agent, agents.iter());
    let runtime_visible = agent_is_runtime_visible(agent);
    if row_independently_visible(agent, replaced, runtime_visible) {
        return (true, runtime_visible);
    }
    let child_kept_by_parent = !replaced
        && agent.is_launched_child()
        && agents.iter().any(|candidate| {
            candidate.parent_agent_id.is_none()
                && agent.parent_is(candidate)
                && parent_can_keep_launched_child(
                    candidate,
                    row_independently_visible(
                        candidate,
                        row_replaced(candidate, agents.iter()),
                        agent_is_runtime_visible(candidate),
                    ),
                )
        });
    (child_kept_by_parent, runtime_visible)
}

pub(super) fn project_runtime_row(
    agents: &super::snapshot::AgentRollup,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    now: Timestamp,
) -> Option<AgentState> {
    let agent = agents.find(kind.as_str(), agent_id)?;
    let (visible, runtime_visible) = classify_single_runtime_row(agent, agents);
    if !visible || session_death::runtime_ghost(now, agent) {
        return None;
    }
    if session_death::runtime_superseded_where(agent, agents.iter(), |newer| {
        classify_single_runtime_row(newer, agents).0
    }) {
        return None;
    }
    Some(project_visible_row(agent, runtime_visible))
}

fn classify_runtime_rows<'a>(agents: &[&'a AgentState]) -> Vec<ClassifiedRow<'a>> {
    let holders = LaunchHolders::new(agents.iter().copied());
    let rows = agents
        .iter()
        .map(|&agent| {
            let replaced = holders.replaced(agent);
            let runtime_visible = agent_is_runtime_visible(agent);
            (
                agent,
                replaced,
                row_independently_visible(agent, replaced, runtime_visible),
                runtime_visible,
            )
        })
        .collect::<Vec<_>>();
    let visible_parents = rows
        .iter()
        .filter(|(agent, _, visible, _)| parent_can_keep_launched_child(agent, *visible))
        .flat_map(|(agent, ..)| agent.identity_ids().map(move |id| (&agent.kind, id)))
        .collect::<HashSet<_>>();
    let visible_parent_launches = rows
        .iter()
        .filter(|(agent, _, visible, _)| parent_can_keep_launched_child(agent, *visible))
        .filter_map(|(agent, ..)| agent.launch_id.as_ref())
        .collect::<HashSet<_>>();
    rows.into_iter()
        .map(
            |(agent, replaced, independently_visible, runtime_visible)| {
                let visible = independently_visible
                    || (!replaced
                        && agent.is_launched_child()
                        && agent.parent_agent_id.as_ref().is_some_and(|id| {
                            visible_parent_launches.contains(id)
                                || visible_parents.contains(&(
                                    agent.parent_agent_kind.as_ref().unwrap_or(&agent.kind),
                                    id,
                                ))
                        }));
                ClassifiedRow {
                    agent,
                    replaced,
                    visible,
                    runtime_visible,
                }
            },
        )
        .collect()
}

fn ended_keys<'a>(
    agents: impl IntoIterator<Item = &'a AgentState>,
) -> BTreeSet<(AgentKind, AgentSessionId)> {
    agents
        .into_iter()
        .filter_map(|agent| {
            agent
                .ended_at
                .map(|_| (agent.kind.clone(), agent.agent_id.clone()))
        })
        .collect()
}

/// Runtime visibility for an agent. Liveness suppresses; it never gates an
/// agent in. An unknown pid abstains (foreground/pane corroboration carries
/// liveness — see `docs/internals/agents/model.md`); a known owner that is known-dead
/// suppresses the stale overlay. A launched child's liveness follows its visible
/// parent, matching a native child whose runtime owner is the parent's process.
/// The runtime projection adds two terms to this rule: it drops a row a swap replaced and keeps a
/// failed swap holder whose owner is dead. The point-of-use lookup (`sidebar::produce::hosting`)
/// applies this rule alone, so a replaced session still answers its own pane and a dead owner
/// never takes one.
pub(crate) fn agent_is_runtime_visible(agent: &AgentState) -> bool {
    agent.ended_at.is_none()
        && agent
            .runtime_owner
            .as_ref()
            .is_none_or(|owner| owner_liveness(owner) != ProcessLiveness::Dead)
}

/// A row kept for display though it fails [`agent_is_runtime_visible`] (an
/// ended or dead launched child, a failed swap holder) hands the pane binder
/// no parent chain, so a process that has left the pane never proves it.
fn drop_owner_ancestry(agent: &mut AgentState) {
    if let Some(owner) = agent.runtime_owner.as_mut() {
        owner.ancestors.clear();
    }
}

/// A swap's bound replacement that failed while it held its agent: its card
/// stays under the handle after the wrapper that owned it exits, since no
/// other session of the agent remains to show. The caller has ruled the row
/// is not replaced.
fn failed_swap_holder(agent: &AgentState) -> bool {
    agent.epoch > 0
        && agent.agent_id.is_provisional()
        && agent.launch_bound
        && agent.status == AgentStatus::Failed
}

pub fn current_process_owner(
    kind: RuntimeOwnerKind,
    subject_id: impl Into<String>,
) -> RuntimeOwner {
    process_owner(kind, subject_id, std::process::id())
}

/// The owner record for `pid`, with its parent chain when the walk was whole
/// and the process's start token held across it, so a pid that changed hands
/// mid-walk records no chain.
pub fn process_owner(
    kind: RuntimeOwnerKind,
    subject_id: impl Into<String>,
    pid: u32,
) -> RuntimeOwner {
    let process_start = crate::proc::process_start_token(pid);
    let ancestors = crate::proc::whole_ancestor_pids(pid);
    let held = match (
        process_start.as_deref(),
        crate::proc::process_start_token(pid).as_deref(),
    ) {
        (Some(before), Some(after)) => crate::proc::start_tokens_compatible(before, after),
        (None, None) => true,
        _ => false,
    };
    RuntimeOwner {
        ancestors: if held { ancestors } else { Vec::new() },
        ..RuntimeOwner::new(kind, subject_id, pid, process_start)
    }
}

/// Tri-state liveness of `owner`'s process relative to the observer's PID
/// namespace.
pub(crate) fn owner_liveness(owner: &RuntimeOwner) -> ProcessLiveness {
    crate::proc::process_liveness(owner.pid, owner.process_start.as_deref())
}

pub fn agent_liveness(agent: &AgentState) -> AgentLiveness {
    if let Some(owner) = &agent.runtime_owner {
        return match (owner.kind, owner_liveness(owner)) {
            (
                RuntimeOwnerKind::Daemon,
                ProcessLiveness::Live | ProcessLiveness::ForeignNamespace,
            ) => AgentLiveness::Unknown,
            (RuntimeOwnerKind::Daemon, ProcessLiveness::Dead) => AgentLiveness::Dead,
            (_, ProcessLiveness::Live) => AgentLiveness::Live { pid: owner.pid },
            (_, ProcessLiveness::ForeignNamespace) => AgentLiveness::ForeignNamespace,
            (_, ProcessLiveness::Dead) => AgentLiveness::Dead,
        };
    }
    AgentLiveness::Unknown
}

/// Whether two owners refer to the same OS process: equal PIDs and compatible start
/// tokens (matching bare `<ticks>` against `ns:<ino>:<ticks>` across a reload, or
/// either side omitting `process_start`).
pub fn same_owner_process(left: &RuntimeOwner, right: &RuntimeOwner) -> bool {
    if left.pid != right.pid {
        return false;
    }
    match (
        left.process_start.as_deref(),
        right.process_start.as_deref(),
    ) {
        (Some(a), Some(b)) => crate::proc::start_tokens_compatible(a, b),
        _ => true,
    }
}

/// Classify whether `agent` is an ended-but-still-live straggler in `audit_rows`,
/// probing process liveness through `liveness`.
///
/// Provider-native subagents never classify as stragglers and never suppress
/// their parent's straggler status, even while unended (a `SubagentStopped`
/// subagent keeps `ended_at: None` while sharing its parent's `RuntimeOwner`).
/// Replaced unended rows never suppress a straggler, and owners lacking
/// `process_start` never classify as stragglers so bare PID reuse cannot prove
/// an ended process is still alive.
pub(crate) fn straggler_liveness_with(
    audit_rows: &[AgentState],
    holders: &LaunchHolders<'_>,
    agent: &AgentState,
    liveness: impl FnOnce(&AgentState) -> AgentLiveness,
) -> StragglerLiveness {
    if agent.ended_at.is_none() || agent.is_provider_subagent() || holders.replaced(agent) {
        return StragglerLiveness::None;
    }
    let Some(owner) = agent
        .runtime_owner
        .as_ref()
        .filter(|owner| owner.kind == RuntimeOwnerKind::Agent && owner.process_start.is_some())
    else {
        return StragglerLiveness::None;
    };
    if audit_rows.iter().any(|other| {
        other.ended_at.is_none()
            && !other.is_provider_subagent()
            && !holders.replaced(other)
            && other
                .runtime_owner
                .as_ref()
                .is_some_and(|other_owner| same_owner_process(owner, other_owner))
    }) {
        return StragglerLiveness::None;
    }
    match liveness(agent) {
        AgentLiveness::Live { pid } => StragglerLiveness::Live { pid },
        AgentLiveness::ForeignNamespace => StragglerLiveness::ForeignNamespace,
        AgentLiveness::Dead | AgentLiveness::Unknown => StragglerLiveness::None,
    }
}

/// Classify whether `agent` is an ended-but-still-live straggler in `audit_rows`.
pub fn straggler_liveness(
    audit_rows: &[AgentState],
    holders: &LaunchHolders<'_>,
    agent: &AgentState,
) -> StragglerLiveness {
    straggler_liveness_with(audit_rows, holders, agent, agent_liveness)
}

/// Whether `agent` is a proven live straggler in the observer's PID namespace.
pub fn is_live_straggler(
    audit_rows: &[AgentState],
    holders: &LaunchHolders<'_>,
    agent: &AgentState,
) -> bool {
    matches!(
        straggler_liveness(audit_rows, holders, agent),
        StragglerLiveness::Live { .. }
    )
}

/// How long stops and boundary inspections wait for departing agent processes:
/// an exec wrapper holds its provider through two signal graces after the
/// pane's hangup, and the margin covers a loaded host.
pub const OWNER_EXIT_BOUND: Duration = Duration::from_secs(3);
const OWNER_EXIT_POLL: Duration = Duration::from_millis(25);

/// Wait until no supplied agent has a live owner, or `deadline` passes.
///
/// Reports whether it slept, so callers can refresh records written during the
/// wait. Never signals owners; their wrappers own termination.
pub fn await_owner_exits(agents: &[&AgentState], deadline: Instant) -> bool {
    let mut slept = false;
    while agents
        .iter()
        .any(|agent| matches!(agent_liveness(agent), AgentLiveness::Live { .. }))
        && Instant::now() < deadline
    {
        std::thread::sleep(OWNER_EXIT_POLL);
        slept = true;
    }
    slept
}

#[cfg(test)]
mod tests;
